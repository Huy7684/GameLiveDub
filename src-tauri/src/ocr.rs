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
    let gh = 32usize;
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

struct OcrJob {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source_lang: String,
    contrast_boost: bool,
    reply: mpsc::Sender<Result<String, String>>,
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
                    let res = windows_ocr_rgba_on_mta(
                        &job.rgba,
                        job.width,
                        job.height,
                        &job.source_lang,
                        job.contrast_boost,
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
        "ja" => Some("ja-JP"),
        "zh-CN" => Some("zh-Hans-CN"),
        "zh-TW" => Some("zh-Hant-TW"),
        "ko" => Some("ko-KR"),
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
fn enhance_subtitle_bgra(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        let b = px[0] as u32;
        let g = px[1] as u32;
        let r = px[2] as u32;
        let luma = (r * 77 + g * 150 + b * 29) >> 8;
        if luma >= 150 {
            px[0] = (b + 48).min(255) as u8;
            px[1] = (g + 48).min(255) as u8;
            px[2] = (r + 48).min(255) as u8;
        } else if luma < 110 {
            px[0] = (b >> 1) as u8;
            px[1] = (g >> 1) as u8;
            px[2] = (r >> 1) as u8;
        }
    }
}

#[cfg(windows)]
fn extract_clean_lines(res: &windows::Media::Ocr::OcrResult) -> Result<String, String> {
    if let Ok(lines) = res.Lines() {
        let mut kept: Vec<String> = Vec::new();
        for line in &lines {
            let line_text = line
                .Text()
                .map_err(|e| format!("OcrLine::Text failed: {e}"))?
                .to_string_lossy();
            let trimmed = line_text.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Drop single-character non-alphanumeric HUD icons/artifacts
            if trimmed.chars().count() == 1
                && !trimmed.chars().all(|c| c.is_alphanumeric())
            {
                continue;
            }

            // Skip tiny watermark/HUD text (<11px tall) based on word bounding boxes
            let mut max_h: f32 = 0.0;
            let mut saw_box = false;
            if let Ok(words) = line.Words() {
                for word in &words {
                    if let Ok(rect) = word.BoundingRect() {
                        saw_box = true;
                        if rect.Height > max_h {
                            max_h = rect.Height;
                        }
                    }
                }
            }
            if saw_box && max_h < 11.0 {
                continue;
            }
            kept.push(trimmed.to_string());
        }
        return Ok(kept
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "));
    }

    let text = res
        .Text()
        .map_err(|e| format!("OcrResult::Text failed: {e}"))?
        .to_string_lossy();
    Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

#[cfg(windows)]
fn windows_ocr_rgba_on_mta(
    rgba: &[u8],
    width: u32,
    height: u32,
    source_lang: &str,
    contrast_boost: bool,
) -> Result<String, String> {
    // Convert RGBA8 -> BGRA8 for Windows Imaging
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(px[3]);
    }
    if contrast_boost {
        enhance_subtitle_bgra(&mut bgra);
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

    extract_clean_lines(&res)
}

#[cfg(windows)]
pub fn windows_ocr_rgba(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source_lang: String,
    contrast_boost: bool,
) -> Result<String, String> {
    let (reply_tx, reply_rx) = mpsc::channel();
    get_ocr_worker()
        .send(OcrJob {
            rgba,
            width,
            height,
            source_lang,
            contrast_boost,
            reply: reply_tx,
        })
        .map_err(|e| format!("OCR worker send error: {e}"))?;
    reply_rx
        .recv()
        .map_err(|e| format!("OCR worker recv error: {e}"))?
}

#[cfg(not(windows))]
pub fn windows_ocr_rgba(
    _rgba: Vec<u8>,
    _width: u32,
    _height: u32,
    _source_lang: String,
    _contrast_boost: bool,
) -> Result<String, String> {
    Err("Windows OCR is only supported on Windows".into())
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
) -> Result<String, String> {
    match cfg.ocr_engine.as_str() {
        "gemini_vision" => ocr_gemini_vision(client, &rgba, width, height, cfg).await,
        "openai_vision" => ocr_openai_vision(client, &rgba, width, height, cfg).await,
        _ => {
            let lang = cfg.source_lang.clone();
            let boost = cfg.subtitle_contrast_boost;
            tokio::task::spawn_blocking(move || windows_ocr_rgba(rgba, width, height, lang, boost))
                .await
                .map_err(|e| format!("OCR join error: {e}"))?
        }
    }
}

async fn ocr_gemini_vision(
    client: &Client,
    rgba: &[u8],
    width: u32,
    height: u32,
    cfg: &AppConfig,
) -> Result<String, String> {
    let api_key = cfg.ai_api_key.trim();
    if api_key.is_empty() {
        return Err("Thiếu Gemini API Key cho Vision OCR".into());
    }
    let model = if cfg.ai_model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        cfg.ai_model.trim()
    };
    let b64 = encode_png_b64(rgba, width, height)?;
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    );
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
    let resp = client
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("Gemini Vision request failed: {e}"))?;
    let status = resp.status();
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Gemini Vision parse failed: {e}"))?;
    if !status.is_success() {
        return Err(format!("Gemini Vision HTTP {status}: {val}"));
    }
    let text = val["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    Ok(text.trim().to_string())
}

async fn ocr_openai_vision(
    client: &Client,
    rgba: &[u8],
    width: u32,
    height: u32,
    cfg: &AppConfig,
) -> Result<String, String> {
    let api_key = cfg.ai_api_key.trim();
    if api_key.is_empty() {
        return Err("Thiếu OpenAI API Key cho Vision OCR".into());
    }
    let base_url = if cfg.ai_base_url.trim().is_empty() {
        "https://api.openai.com/v1"
    } else {
        cfg.ai_base_url.trim().trim_end_matches('/')
    };
    let model = if cfg.ai_model.trim().is_empty() {
        "gpt-4o-mini"
    } else {
        cfg.ai_model.trim()
    };
    let b64 = encode_png_b64(rgba, width, height)?;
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
    let resp = client
        .post(format!("{base_url}/chat/completions"))
        .bearer_auth(api_key)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("OpenAI Vision request failed: {e}"))?;
    let status = resp.status();
    let val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("OpenAI Vision parse failed: {e}"))?;
    if !status.is_success() {
        return Err(format!("OpenAI Vision HTTP {status}: {val}"));
    }
    Ok(val["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string())
}
