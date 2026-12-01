use crate::config::{AppConfig, OcrRegion};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use reqwest::Client;
use serde_json::json;
use std::sync::mpsc;
use std::sync::OnceLock;
use xcap::Monitor;

pub fn capture_region_rgba(region: &OcrRegion) -> Result<(u32, u32, Vec<u8>), String> {
    if !region.is_valid() {
        return Err("Invalid OCR region".into());
    }
    let monitors = Monitor::all().map_err(|e| format!("Monitor::all failed: {e}"))?;
    let mut chosen = None;
    for m in &monitors {
        let mx = m.x().unwrap_or(0);
        let my = m.y().unwrap_or(0);
        let mw = m.width().unwrap_or(0) as i32;
        let mh = m.height().unwrap_or(0) as i32;
        if region.left >= mx && region.left < mx + mw && region.top >= my && region.top < my + mh {
            chosen = Some(m);
            break;
        }
    }
    let monitor = chosen
        .or_else(|| monitors.first())
        .ok_or_else(|| "No monitor available".to_string())?;

    let mx = monitor.x().unwrap_or(0);
    let my = monitor.y().unwrap_or(0);

    let img = monitor
        .capture_image()
        .map_err(|e| format!("capture_image failed: {e}"))?;

    let img_w = img.width() as i32;
    let img_h = img.height() as i32;
    let local_x = (region.left - mx).clamp(0, (img_w - 1).max(0));
    let local_y = (region.top - my).clamp(0, (img_h - 1).max(0));
    let w = (region.width as i32).min(img_w - local_x).max(1) as u32;
    let h = (region.height as i32).min(img_h - local_y).max(1) as u32;

    let raw = img.as_raw();
    let stride = (img_w as usize) * 4;
    let row_bytes = (w as usize) * 4;
    let mut cropped = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for row in 0..(h as usize) {
        let start = ((local_y as usize) + row) * stride + (local_x as usize) * 4;
        cropped.extend_from_slice(&raw[start..start + row_bytes]);
    }
    Ok((w, h, cropped))
}

pub fn downsample_luma(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let gw = 96usize;
    let gh = 48usize;
    let mut out = Vec::with_capacity(gw * gh);
    if width == 0 || height == 0 || rgba.len() < (width * height * 4) as usize {
        return out;
    }
    for gy in 0..gh {
        let y = (gy * height as usize) / gh;
        for gx in 0..gw {
            let x = (gx * width as usize) / gw;
            let idx = (y * width as usize + x) * 4;
            let r = rgba[idx] as u32;
            let g = rgba[idx + 1] as u32;
            let b = rgba[idx + 2] as u32;
            let luma = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
            out.push(luma);
        }
    }
    out
}

pub fn mean_luma_diff(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 255.0;
    }
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y) as u64)
        .sum();
    sum as f32 / a.len() as f32
}

/// Detects localized single-line subtitle changes on any horizontal row of the 96x32 luma grid,
/// even when total whole-box mean diff is tiny (< 1.5).
pub fn peak_row_luma_diff(a: &[u8], b: &[u8]) -> f32 {
    const GW: usize = 96;
    if a.len() != b.len() || a.len() < GW {
        return 255.0;
    }
    let mut max_row = 0.0f32;
    for (ra, rb) in a.chunks_exact(GW).zip(b.chunks_exact(GW)) {
        let row_sum: u64 = ra
            .iter()
            .zip(rb.iter())
            .map(|(&x, &y)| x.abs_diff(y) as u64)
            .sum();
        let row_mean = row_sum as f32 / GW as f32;
        if row_mean > max_row {
            max_row = row_mean;
        }
    }
    max_row
}

#[derive(Debug, Clone)]
pub struct OcrLineBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

fn is_hud_noise_line(trimmed: &str) -> bool {
    let alpha_cnt = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_cnt == 0 {
        return true;
    }
    let digit_cnt = trimmed.chars().filter(|c| c.is_ascii_digit()).count();
    if digit_cnt > 0 && alpha_cnt <= 5 && trimmed.chars().count() <= 10 {
        return true;
    }
    false
}

pub fn select_subtitle_lines<'a>(
    lines: &'a [OcrLineBox],
    scan_region: &OcrRegion,
    spatial_filter: bool,
    exclude_rect: Option<&OcrRegion>,
) -> Vec<&'a OcrLineBox> {
    let img_w = scan_region.width as f32;
    let img_h = scan_region.height as f32;
    let mut candidates = Vec::new();
    for line in lines {
        let trimmed = line.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() == 1 && !trimmed.chars().all(|c| c.is_alphanumeric()) {
            continue;
        }
        if line.height > 0.0 && line.height < 12.0 {
            continue;
        }

        // Ignore any text inside GameLiveDub's own UI window if it overlaps the capture zone
        if let Some(ex) = exclude_rect {
            let abs_cx = scan_region.left as f32 + line.x + line.width * 0.5;
            let abs_cy = scan_region.top as f32 + line.y + line.height * 0.5;
            if abs_cx >= ex.left as f32 - 8.0
                && abs_cx <= (ex.left + ex.width as i32) as f32 + 8.0
                && abs_cy >= ex.top as f32 - 8.0
                && abs_cy <= (ex.top + ex.height as i32) as f32 + 8.0
            {
                continue;
            }
        }

        if spatial_filter {
            if is_hud_noise_line(trimmed) {
                continue;
            }
            if img_w >= 720.0 && img_h >= 120.0 && line.width > 0.0 {
                let left_norm = line.x / img_w;
                let right_norm = (line.x + line.width) / img_w;
                let cx = (line.x + line.width * 0.5) / img_w;
                let cy = (line.y + line.height * 0.5) / img_h;
                let is_narrow = line.width < img_w * 0.28;

                // Drop corner watermarks, top-left radar notifications, and seekbar edge tags
                if is_narrow
                    && ((cy > 0.76 && (left_norm > 0.70 || right_norm < 0.28))
                        || (cy < 0.18 && (right_norm < 0.30 || left_norm > 0.70)))
                {
                    continue;
                }
                // Drop side-margin HUD button hints outside center subtitle column
                if line.width < img_w * 0.28 && (cx < 0.20 || cx > 0.80) {
                    continue;
                }
                // Drop small in-world wall signs / prop labels floating in middle-upper 3D scenes
                if img_h >= 550.0 && cy >= 0.18 && cy <= 0.56 && line.width < img_w * 0.24 {
                    continue;
                }
            }
        }
        candidates.push(line);
    }

    if !spatial_filter || candidates.is_empty() || img_w < 720.0 {
        return candidates;
    }

    // Group nearby lines vertically into subtitle blocks and keep the highest-scoring dialogue block
    let mut sorted = candidates;
    sorted.sort_by(|a, b| a.y.total_cmp(&b.y));

    let mut clusters: Vec<Vec<&'a OcrLineBox>> = Vec::new();
    for line in sorted {
        if let Some(last) = clusters.last_mut() {
            let prev_bottom = last.last().map(|l| l.y + l.height).unwrap_or(0.0);
            if (line.y - prev_bottom).abs() <= 46.0 {
                last.push(line);
                continue;
            }
        }
        clusters.push(vec![line]);
    }

    clusters
        .into_iter()
        .max_by(|a, b| {
            let score = |cluster: &Vec<&'a OcrLineBox>| -> f32 {
                let alpha: usize = cluster
                    .iter()
                    .map(|l| l.text.chars().filter(|c| c.is_alphabetic()).count())
                    .sum();
                let avg_cx: f32 = cluster
                    .iter()
                    .map(|l| (l.x + l.width * 0.5) / img_w)
                    .sum::<f32>()
                    / cluster.len() as f32;
                let avg_cy: f32 = cluster
                    .iter()
                    .map(|l| (l.y + l.height * 0.5) / img_h)
                    .sum::<f32>()
                    / cluster.len() as f32;
                let max_w: f32 = cluster
                    .iter()
                    .map(|l| l.width)
                    .fold(0.0f32, f32::max);

                let lower_band_bonus = if avg_cy >= 0.55 { 2.6 } else { 1.0 };
                let width_bonus = if max_w >= img_w * 0.24 { 1.3 } else { 0.7 };
                let center_score = (1.0 - (avg_cx - 0.5).abs() * 2.2).max(0.05);
                (alpha.min(100) as f32) * lower_band_bonus * width_bonus * (0.25 + center_score)
            };
            score(a).total_cmp(&score(b))
        })
        .unwrap_or_default()
}

/// Fits a subtitle capture region tightly around detected subtitle lines inside `scan_region`.
#[allow(dead_code)]
pub fn auto_fit_subtitle_region(
    scan_region: &OcrRegion,
    lines: &[OcrLineBox],
    exclude_rect: Option<&OcrRegion>,
) -> Option<(OcrRegion, String)> {
    let kept = select_subtitle_lines(lines, scan_region, true, exclude_rect);
    if kept.is_empty() {
        return None;
    }

    let min_y = kept
        .iter()
        .map(|l| l.y)
        .fold(f32::INFINITY, f32::min)
        .max(0.0);
    let max_y = kept
        .iter()
        .map(|l| l.y + l.height)
        .fold(0.0f32, f32::max);
    let min_x = kept
        .iter()
        .map(|l| l.x)
        .fold(f32::INFINITY, f32::min)
        .max(0.0);
    let max_x = kept
        .iter()
        .map(|l| l.x + l.width)
        .fold(0.0f32, f32::max);

    let pad_top = 42.0f32;
    let pad_bottom = 56.0f32;
    let rel_top = (min_y - pad_top).max(0.0) as u32;
    let rel_bottom = (max_y + pad_bottom).min(scan_region.height as f32) as u32;
    let height = rel_bottom.saturating_sub(rel_top).max(110).min(scan_region.height);

    let detected_w = (max_x - min_x).max(200.0);
    let target_w = ((detected_w + 320.0).max(scan_region.width as f32 * 0.86))
        .min(scan_region.width as f32) as u32;
    let rel_left = ((scan_region.width.saturating_sub(target_w)) / 2)
        .min(scan_region.width.saturating_sub(target_w));

    let sample = kept
        .iter()
        .map(|l| l.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    Some((
        OcrRegion {
            left: scan_region.left + rel_left as i32,
            top: scan_region.top + rel_top as i32,
            width: target_w,
            height,
        },
        sample,
    ))
}

struct OcrJob {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source_lang: String,
    reply: mpsc::Sender<Result<Vec<OcrLineBox>, String>>,
}

#[cfg(windows)]
fn get_ocr_worker() -> &'static mpsc::Sender<OcrJob> {
    static WORKER: OnceLock<mpsc::Sender<OcrJob>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<OcrJob>();
        std::thread::Builder::new()
            .name("win-ocr-mta".into())
            .spawn(move || {
                use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let _ = RoInitialize(RO_INIT_MULTITHREADED);
                }
                while let Ok(job) = rx.recv() {
                    let res = windows_ocr_lines_on_mta(
                        &job.rgba,
                        job.width,
                        job.height,
                        &job.source_lang,
                    );
                    let _ = job.reply.send(res);
                }
            })
            .expect("spawn win-ocr-mta thread");
        tx
    })
}

#[cfg(windows)]
fn create_win_ocr_engine(source_lang: &str) -> Result<windows::Media::Ocr::OcrEngine, String> {
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Media::Ocr::OcrEngine;

    let tag = match source_lang {
        "en" => Some("en-US"),
        "vi" => Some("vi-VN"),
        "ja" => Some("ja-JP"),
        "zh-CN" => Some("zh-Hans-CN"),
        "zh-TW" => Some("zh-Hant-TW"),
        "ko" => Some("ko-KR"),
        "fr" => Some("fr-FR"),
        "de" => Some("de-DE"),
        "es" => Some("es-ES"),
        "pt" => Some("pt-BR"),
        "ru" => Some("ru-RU"),
        "it" => Some("it-IT"),
        "th" => Some("th-TH"),
        "id" => Some("id-ID"),
        "pl" => Some("pl-PL"),
        "tr" => Some("tr-TR"),
        "uk" => Some("uk-UA"),
        "ar" => Some("ar-SA"),
        "hi" => Some("hi-IN"),
        "nl" => Some("nl-NL"),
        _ => None,
    };

    if let Some(t) = tag {
        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(t)) {
            if OcrEngine::IsLanguageSupported(&lang).unwrap_or(false) {
                if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Ok(eng);
                }
            }
        }
    }

    if let Ok(eng) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(eng);
    }

    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
        for first in &langs {
            if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&first) {
                return Ok(eng);
            }
        }
    }

    Err("Không tìm thấy gói ngôn ngữ Windows OCR nào trên máy".into())
}

#[cfg(windows)]
fn bitmap_from_bgra_buffer(
    bgra: &[u8],
    width: u32,
    height: u32,
) -> Result<windows::Graphics::Imaging::SoftwareBitmap, String> {
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Storage::Streams::{DataWriter, IBuffer};

    let writer = DataWriter::new().map_err(|e| format!("DataWriter::new: {e}"))?;
    writer
        .WriteBytes(bgra)
        .map_err(|e| format!("WriteBytes: {e}"))?;
    let buffer: IBuffer = writer
        .DetachBuffer()
        .map_err(|e| format!("DetachBuffer: {e}"))?;

    SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )
    .map_err(|e| format!("CreateCopyFromBuffer: {e}"))
}

#[cfg(windows)]
fn bitmap_via_png_decoder(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<windows::Graphics::Imaging::SoftwareBitmap, String> {
    use windows::core::Interface;
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Storage::Streams::{
        DataWriter, IOutputStream, IRandomAccessStream, InMemoryRandomAccessStream,
    };

    let mut png_bytes = Vec::new();
    let encoder = PngEncoder::new(&mut png_bytes);
    encoder
        .write_image(rgba, width, height, ColorType::Rgba8.into())
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    let stream =
        InMemoryRandomAccessStream::new().map_err(|e| format!("InMemoryRandomAccessStream: {e}"))?;
    let out_stream: IOutputStream = stream
        .cast()
        .map_err(|e| format!("cast IOutputStream: {e}"))?;
    let writer = DataWriter::CreateDataWriter(&out_stream)
        .map_err(|e| format!("DataWriter::CreateDataWriter: {e}"))?;
    writer
        .WriteBytes(&png_bytes)
        .map_err(|e| format!("WriteBytes PNG: {e}"))?;
    writer
        .StoreAsync()
        .map_err(|e| format!("StoreAsync: {e}"))?
        .get()
        .map_err(|e| format!("StoreAsync.get: {e}"))?;
    let _ = writer.DetachStream();
    stream.Seek(0).map_err(|e| format!("Seek(0): {e}"))?;

    let ras: IRandomAccessStream = stream
        .cast()
        .map_err(|e| format!("cast IRandomAccessStream: {e}"))?;
    let decoder = BitmapDecoder::CreateAsync(&ras)
        .map_err(|e| format!("BitmapDecoder::CreateAsync: {e}"))?
        .get()
        .map_err(|e| format!("BitmapDecoder.get: {e}"))?;

    decoder
        .GetSoftwareBitmapAsync()
        .map_err(|e| format!("GetSoftwareBitmapAsync: {e}"))?
        .get()
        .map_err(|e| format!("GetSoftwareBitmapAsync.get: {e}"))
}

#[cfg(windows)]
fn windows_ocr_lines_on_mta(
    rgba: &[u8],
    width: u32,
    height: u32,
    source_lang: &str,
) -> Result<Vec<OcrLineBox>, String> {
    // Convert RGBA8 -> BGRA8 for Windows Imaging
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }

    let software_bitmap = match bitmap_from_bgra_buffer(&bgra, width, height) {
        Ok(bmp) => bmp,
        Err(_) => bitmap_via_png_decoder(rgba, width, height)?,
    };

    let engine = create_win_ocr_engine(source_lang)?;
    let op = engine
        .RecognizeAsync(&software_bitmap)
        .map_err(|e| format!("RecognizeAsync failed: {e}"))?;
    let res = op
        .get()
        .map_err(|e| format!("RecognizeAsync.get failed: {e}"))?;

    if let Ok(lines) = res.Lines() {
        let mut out = Vec::new();
        for line in &lines {
            let text = line
                .Text()
                .map_err(|e| format!("OcrLine::Text failed: {e}"))?
                .to_string_lossy();
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_r = 0.0f32;
            let mut max_b = 0.0f32;
            let mut saw_word = false;
            if let Ok(words) = line.Words() {
                for word in &words {
                    if let Ok(rect) = word.BoundingRect() {
                        saw_word = true;
                        min_x = min_x.min(rect.X);
                        min_y = min_y.min(rect.Y);
                        max_r = max_r.max(rect.X + rect.Width);
                        max_b = max_b.max(rect.Y + rect.Height);
                    }
                }
            }
            let (x, y, w, h) = if saw_word {
                (min_x, min_y, (max_r - min_x).max(0.0), (max_b - min_y).max(0.0))
            } else {
                (0.0, 0.0, width as f32, 24.0)
            };
            out.push(OcrLineBox {
                text,
                x,
                y,
                width: w,
                height: h,
            });
        }
        return Ok(out);
    }

    let text = res
        .Text()
        .map_err(|e| format!("OcrResult::Text failed: {e}"))?
        .to_string_lossy();
    if text.trim().is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec![OcrLineBox {
            text,
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: 24.0,
        }])
    }
}

#[cfg(windows)]
pub fn windows_ocr_lines(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source_lang: String,
) -> Result<Vec<OcrLineBox>, String> {
    let (reply_tx, reply_rx) = mpsc::channel();
    get_ocr_worker()
        .send(OcrJob {
            rgba,
            width,
            height,
            source_lang,
            reply: reply_tx,
        })
        .map_err(|e| format!("OCR worker send error: {e}"))?;
    reply_rx
        .recv()
        .map_err(|e| format!("OCR worker recv error: {e}"))?
}

#[cfg(not(windows))]
pub fn windows_ocr_lines(
    _rgba: Vec<u8>,
    _width: u32,
    _height: u32,
    _source_lang: String,
) -> Result<Vec<OcrLineBox>, String> {
    Err("Windows OCR is only supported on Windows".into())
}

pub fn windows_ocr_rgba(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source_lang: String,
    spatial_filter: bool,
    scan_region: &OcrRegion,
    exclude_rect: Option<&OcrRegion>,
) -> Result<String, String> {
    let lines = windows_ocr_lines(rgba, width, height, source_lang)?;
    let kept = select_subtitle_lines(&lines, scan_region, spatial_filter, exclude_rect);
    Ok(kept
        .into_iter()
        .map(|l| l.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

fn encode_png_b64(rgba: &[u8], width: u32, height: u32) -> Result<String, String> {
    let mut png_bytes = Vec::new();
    let encoder = PngEncoder::new(&mut png_bytes);
    encoder
        .write_image(rgba, width, height, ColorType::Rgba8.into())
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(B64.encode(&png_bytes))
}

pub async fn run_ocr(
    client: &Client,
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    cfg: &AppConfig,
    scan_region: OcrRegion,
    exclude_rect: Option<OcrRegion>,
) -> Result<String, String> {
    match cfg.ocr_engine.as_str() {
        "gemini_vision" => match ocr_gemini_vision(client, &rgba, width, height, cfg).await {
            Ok(txt) => Ok(txt),
            Err(VisionErr::Fatal(e)) => Err(e),
            Err(VisionErr::Fallback) => {
                run_windows_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rect).await
            }
        },
        "openai_vision" => match ocr_openai_vision(client, &rgba, width, height, cfg).await {
            Ok(txt) => Ok(txt),
            Err(VisionErr::Fatal(e)) => Err(e),
            Err(VisionErr::Fallback) => {
                run_windows_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rect).await
            }
        },
        _ => run_windows_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rect).await,
    }
}

enum VisionErr {
    Fatal(String),
    Fallback,
}

async fn run_windows_ocr_blocking(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    cfg: &AppConfig,
    scan_region: OcrRegion,
    exclude_rect: Option<OcrRegion>,
) -> Result<String, String> {
    let lang = cfg.source_lang.clone();
    let spatial = cfg.smart_subtitle_filter;
    tokio::task::spawn_blocking(move || {
        windows_ocr_rgba(
            rgba,
            width,
            height,
            lang,
            spatial,
            &scan_region,
            exclude_rect.as_ref(),
        )
    })
    .await
    .map_err(|e| format!("OCR join error: {e}"))?
}

async fn ocr_gemini_vision(
    client: &Client,
    rgba: &[u8],
    width: u32,
    height: u32,
    cfg: &AppConfig,
) -> Result<String, VisionErr> {
    let api_key = cfg.ai_api_key.trim();
    if api_key.is_empty() {
        return Err(VisionErr::Fatal("Thiếu Gemini API Key cho Vision OCR".into()));
    }
    let b64 = encode_png_b64(rgba, width, height).map_err(VisionErr::Fatal)?;
    let base_url = "https://generativelanguage.googleapis.com/v1beta";
    let (scope, candidates) = crate::ai_models::get_candidate_models(
        client,
        crate::ai_models::ProviderKind::Gemini,
        crate::ai_models::ModelCapability::Vision,
        base_url,
        api_key,
        &cfg.ai_model,
    )
    .await;
    if candidates.is_empty() {
        return Err(VisionErr::Fallback);
    }

    let payload = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": "Read ONLY the dialogue or subtitle text visible in this game screenshot crop. Preserve original language. If there is no dialogue text, return an empty string." },
                { "inline_data": { "mime_type": "image/png", "data": b64 } }
            ]
        }],
        "generationConfig": { "temperature": 0.0, "maxOutputTokens": 200 }
    });

    for model in candidates.into_iter().take(3) {
        let url = format!("{base_url}/models/{model}:generateContent?key={api_key}");
        let resp = match client.post(url).json(&payload).send().await {
            Ok(r) => r,
            Err(_) => {
                crate::ai_models::mark_model_cooldown(
                    &scope,
                    &model,
                    std::time::Duration::from_secs(30),
                );
                continue;
            }
        };
        let status = resp.status();
        let body = match resp.text().await {
            Ok(b) => b,
            Err(_) => continue,
        };
        if !status.is_success() {
            if !crate::ai_models::record_failure_and_should_retry(&scope, &model, status, &body) {
                return Err(VisionErr::Fatal(format!("Gemini Vision HTTP {status}: {body}")));
            }
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
            continue;
        };
        let text = val["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        return Ok(text.trim().to_string());
    }
    Err(VisionErr::Fallback)
}

async fn ocr_openai_vision(
    client: &Client,
    rgba: &[u8],
    width: u32,
    height: u32,
    cfg: &AppConfig,
) -> Result<String, VisionErr> {
    let api_key = cfg.ai_api_key.trim();
    if api_key.is_empty() {
        return Err(VisionErr::Fatal("Thiếu OpenAI API Key cho Vision OCR".into()));
    }
    let base_url = if cfg.ai_base_url.trim().is_empty() {
        "https://api.openai.com/v1"
    } else {
        cfg.ai_base_url.trim().trim_end_matches('/')
    };
    let provider = if base_url.contains("groq.com") {
        crate::ai_models::ProviderKind::Groq
    } else {
        crate::ai_models::ProviderKind::OpenAi
    };
    let b64 = encode_png_b64(rgba, width, height).map_err(VisionErr::Fatal)?;
    let (scope, candidates) = crate::ai_models::get_candidate_models(
        client,
        provider,
        crate::ai_models::ModelCapability::Vision,
        base_url,
        api_key,
        &cfg.ai_model,
    )
    .await;
    if candidates.is_empty() {
        return Err(VisionErr::Fallback);
    }

    for model in candidates.into_iter().take(3) {
        let payload = json!({
            "model": model,
            "temperature": 0.0,
            "max_tokens": 200,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "Read ONLY the subtitle or dialogue text in this game screenshot crop. Reply with the exact text only, or empty string if none." },
                    { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{b64}") } }
                ]
            }]
        });
        let resp = match client
            .post(format!("{base_url}/chat/completions"))
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                crate::ai_models::mark_model_cooldown(
                    &scope,
                    &model,
                    std::time::Duration::from_secs(30),
                );
                continue;
            }
        };
        let status = resp.status();
        let body = match resp.text().await {
            Ok(b) => b,
            Err(_) => continue,
        };
        if !status.is_success() {
            if !crate::ai_models::record_failure_and_should_retry(&scope, &model, status, &body) {
                return Err(VisionErr::Fatal(format!("OpenAI Vision HTTP {status}: {body}")));
            }
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
            continue;
        };
        return Ok(val["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string());
    }
    Err(VisionErr::Fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_filter_keeps_subtitles_and_drops_hud_watermarks() {
        let lines = vec![
            OcrLineBox {
                text: "Walk: L".into(),
                x: 24.0,
                y: 80.0,
                width: 110.0,
                height: 22.0,
            },
            OcrLineBox {
                text: "And people who get lost in the woods are called to the village...".into(),
                x: 260.0,
                y: 260.0,
                width: 900.0,
                height: 26.0,
            },
            OcrLineBox {
                text: "MKIceAndFire".into(),
                x: 1180.0,
                y: 340.0,
                width: 190.0,
                height: 22.0,
            },
        ];
        let scan = OcrRegion {
            left: 0,
            top: 0,
            width: 1440,
            height: 400,
        };
        let kept = select_subtitle_lines(&lines, &scan, true, None);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].text.contains("woods"));
    }

    #[test]
    fn spatial_filter_prefers_centered_dialogue_over_hud_counters() {
        let lines = vec![
            OcrLineBox {
                text: "The arms, the head,".into(),
                x: 420.0,
                y: 120.0,
                width: 580.0,
                height: 28.0,
            },
            OcrLineBox {
                text: "90Film".into(),
                x: 610.0,
                y: 280.0,
                width: 90.0,
                height: 18.0,
            },
            OcrLineBox {
                text: "36".into(),
                x: 720.0,
                y: 280.0,
                width: 35.0,
                height: 20.0,
            },
            OcrLineBox {
                text: "Hold: Stop".into(),
                x: 1180.0,
                y: 345.0,
                width: 140.0,
                height: 22.0,
            },
        ];
        let scan = OcrRegion {
            left: 250,
            top: 590,
            width: 1420,
            height: 410,
        };
        let kept = select_subtitle_lines(&lines, &scan, true, None);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "The arms, the head,");
    }

    #[test]
    fn row_peak_diff_catches_thin_subtitle_in_broad_zone() {
        let a = vec![20u8; 96 * 48];
        let mut b = a.clone();
        // Thin 1-line subtitle appears only on row 44 (columns 28..68)
        for x in 28..68 {
            b[44 * 96 + x] = 220;
        }
        assert!(mean_luma_diff(&a, &b) < 3.0);
        assert!(peak_row_luma_diff(&a, &b) > 50.0);
    }

    #[test]
    fn full_window_filter_handles_gta_and_top_rpg_dialogs() {
        let scan = OcrRegion {
            left: 192,
            top: 54,
            width: 1536,
            height: 1015,
        };
        let gta_lines = vec![
            OcrLineBox {
                text: "Locations are marked on the Radar.".into(),
                x: 10.0,
                y: 25.0,
                width: 310.0,
                height: 20.0,
            },
            OcrLineBox {
                text: "CAUTION ARMED GUARDS".into(),
                x: 920.0,
                y: 260.0,
                width: 210.0,
                height: 22.0,
            },
            OcrLineBox {
                text: "Slow and steady, T. Slow and steady.".into(),
                x: 520.0,
                y: 960.0,
                width: 490.0,
                height: 24.0,
            },
        ];
        let kept = select_subtitle_lines(&gta_lines, &scan, true, None);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].text.contains("Slow and steady"));

        let top_rpg = vec![OcrLineBox {
            text: "Welcome to Pelican Town! Have a look around.".into(),
            x: 420.0,
            y: 120.0,
            width: 700.0,
            height: 26.0,
        }];
        let kept_top = select_subtitle_lines(&top_rpg, &scan, true, None);
        assert_eq!(kept_top.len(), 1);
        assert!(kept_top[0].text.contains("Pelican Town"));
    }

    #[test]
    fn auto_fit_locks_tight_vertical_band() {
        let scan = OcrRegion {
            left: 100,
            top: 600,
            width: 1440,
            height: 400,
        };
        let lines = vec![OcrLineBox {
            text: "Wait, don't leave me behind!".into(),
            x: 420.0,
            y: 240.0,
            width: 600.0,
            height: 28.0,
        }];
        let (fitted, sample) = auto_fit_subtitle_region(&scan, &lines, None).unwrap();
        assert!(fitted.height < scan.height);
        assert!(fitted.top > scan.top);
        assert!(sample.contains("Wait"));
    }
}
