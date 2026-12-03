use crate::config::{AppConfig, OcrRegion};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use reqwest::Client;
use serde_json::json;
use std::sync::mpsc;
use std::sync::OnceLock;
use xcap::Monitor;

#[cfg(windows)]
fn capture_region_rgba_gdi(region: &OcrRegion) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return None;
        }

        let cap_x = region.left.clamp(vx, vx + vw - 1);
        let cap_y = region.top.clamp(vy, vy + vh - 1);
        let cap_w = (region.width as i32).min(vx + vw - cap_x).max(1);
        let cap_h = (region.height as i32).min(vy + vh - cap_y).max(1);

        let hdc_screen = GetDC(HWND::default());
        if hdc_screen.is_invalid() {
            return None;
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem.is_invalid() {
            let _ = ReleaseDC(HWND::default(), hdc_screen);
            return None;
        }
        let hbm = CreateCompatibleBitmap(hdc_screen, cap_w, cap_h);
        if hbm.is_invalid() {
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(HWND::default(), hdc_screen);
            return None;
        }

        let old_obj = SelectObject(hdc_mem, hbm);
        let blt_ok = BitBlt(hdc_mem, 0, 0, cap_w, cap_h, hdc_screen, cap_x, cap_y, SRCCOPY).is_ok();
        let mut pixels = if blt_ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cap_w,
                    biHeight: -cap_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (cap_w as usize) * (cap_h as usize) * 4];
            let copied = GetDIBits(
                hdc_mem,
                hbm,
                0,
                cap_h as u32,
                Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if copied > 0 {
                for px in buf.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    px[3] = 255;
                }
                Some(buf)
            } else {
                None
            }
        } else {
            None
        };

        SelectObject(hdc_mem, old_obj);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(HWND::default(), hdc_screen);

        pixels.take().map(|buf| (cap_w as u32, cap_h as u32, buf))
    }
}

pub fn capture_region_rgba(region: &OcrRegion) -> Result<(u32, u32, Vec<u8>), String> {
    if !region.is_valid() {
        return Err("Invalid OCR region".into());
    }
    #[cfg(windows)]
    if let Some(fast) = capture_region_rgba_gdi(region) {
        return Ok(fast);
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

/// Detects localized single-line subtitle changes on any horizontal row of the 96x48 luma grid,
/// measuring peak 10-column (~10% width) window diff so short 1–3 word subtitles still trigger OCR.
pub fn peak_row_luma_diff(a: &[u8], b: &[u8]) -> f32 {
    const GW: usize = 96;
    const WIN: usize = 10;
    if a.len() != b.len() || a.len() < GW {
        return 255.0;
    }
    let mut max_win = 0.0f32;
    for (ra, rb) in a.chunks_exact(GW).zip(b.chunks_exact(GW)) {
        for start in (0..=GW - WIN).step_by(4) {
            let win_sum: u64 = ra[start..start + WIN]
                .iter()
                .zip(rb[start..start + WIN].iter())
                .map(|(&x, &y)| x.abs_diff(y) as u64)
                .sum();
            let win_mean = win_sum as f32 / WIN as f32;
            if win_mean > max_win {
                max_win = win_mean;
            }
        }
    }
    max_win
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
    crate::text_filter::is_non_dialogue_plate_or_prop(trimmed)
}

/// Masks out any UI/overlay rectangles inside `rgba` before luma diffing and OCR so
/// GameLiveDub never detects its own overlay animations or reads its own subtitle capsule.
pub fn mask_excluded_rects(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    scan_region: &OcrRegion,
    exclude_rects: &[OcrRegion],
) {
    if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
        return;
    }
    let stride = (width as usize) * 4;
    for ex in exclude_rects {
        if !ex.is_valid() {
            continue;
        }
        let rx0 = (ex.left - 6 - scan_region.left).clamp(0, width as i32) as usize;
        let ry0 = (ex.top - 6 - scan_region.top).clamp(0, height as i32) as usize;
        let rx1 = (ex.left + ex.width as i32 + 6 - scan_region.left).clamp(0, width as i32) as usize;
        let ry1 = (ex.top + ex.height as i32 + 6 - scan_region.top).clamp(0, height as i32) as usize;
        if rx1 <= rx0 || ry1 <= ry0 {
            continue;
        }
        for y in ry0..ry1 {
            let row_start = y * stride;
            for x in rx0..rx1 {
                let d = row_start + x * 4;
                rgba[d] = 12;
                rgba[d + 1] = 14;
                rgba[d + 2] = 18;
                rgba[d + 3] = 255;
            }
        }
    }
}

/// Groups boxes that belong to the same visual text row (overlapping vertical centers)
/// and sorts rows top-to-bottom, with boxes inside each row sorted strictly left-to-right.
/// Prevents sub-pixel Y jitter from scrambling multi-box subtitles like "To consume plants medicinal".
fn sort_ocr_lines_reading_order<'a>(lines: &mut Vec<&'a OcrLineBox>) {
    if lines.len() <= 1 {
        return;
    }
    lines.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut rows: Vec<(f32, f32, Vec<&'a OcrLineBox>)> = Vec::new();
    for &line in lines.iter() {
        let cy = line.y + line.height * 0.5;
        let tol = (line.height * 0.58).max(8.0);
        if let Some((row_cy, row_h, row_items)) = rows
            .iter_mut()
            .find(|(rcy, rh, _)| (cy - *rcy).abs() <= tol.max(*rh * 0.58))
        {
            let n = row_items.len() as f32;
            *row_cy = (*row_cy * n + cy) / (n + 1.0);
            *row_h = (*row_h).max(line.height);
            row_items.push(line);
        } else {
            rows.push((cy, line.height, vec![line]));
        }
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    lines.clear();
    for (_, _, mut row_items) in rows {
        row_items.sort_by(|a, b| a.x.total_cmp(&b.x));
        lines.extend(row_items);
    }
}

pub fn select_subtitle_lines<'a>(
    lines: &'a [OcrLineBox],
    scan_region: &OcrRegion,
    spatial_filter: bool,
    exclude_rect: Option<&OcrRegion>,
) -> Vec<&'a OcrLineBox> {
    let slice = exclude_rect.map(std::slice::from_ref).unwrap_or(&[]);
    select_subtitle_lines_multi(lines, scan_region, spatial_filter, slice)
}

pub fn select_subtitle_lines_multi<'a>(
    lines: &'a [OcrLineBox],
    scan_region: &OcrRegion,
    spatial_filter: bool,
    exclude_rects: &[OcrRegion],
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
        if line.height > 0.0 && line.height < 9.0 {
            continue;
        }

        // Ignore any text inside GameLiveDub's own main/overlay windows if they overlap the capture zone
        let abs_cx = scan_region.left as f32 + line.x + line.width * 0.5;
        let abs_cy = scan_region.top as f32 + line.y + line.height * 0.5;
        let in_excluded = exclude_rects.iter().any(|ex| {
            abs_cx >= ex.left as f32 - 8.0
                && abs_cx <= (ex.left + ex.width as i32) as f32 + 8.0
                && abs_cy >= ex.top as f32 - 8.0
                && abs_cy <= (ex.top + ex.height as i32) as f32 + 8.0
        });
        if in_excluded {
            continue;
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
                let is_narrow = line.width < img_w * 0.34;

                // Drop corner watermarks, top-left radar/objective boxes, top-right HUD stats, and corner tags
                if is_narrow
                    && ((cy > 0.76 && (left_norm > 0.78 || right_norm < 0.22))
                        || (cy < 0.22
                            && ((left_norm < 0.10 && right_norm < 0.42)
                                || (left_norm > 0.62 && right_norm > 0.85)
                                || right_norm < 0.32
                                || left_norm > 0.70)))
                {
                    continue;
                }
                // Drop tiny side-margin HUD button hints outside main subtitle column (keep left-aligned wrapped words)
                if line.width < img_w * 0.16 && (cx < 0.12 || cx > 0.88) {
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
        sort_ocr_lines_reading_order(&mut candidates);
        return candidates;
    }

    // Group nearby lines vertically into subtitle blocks and keep the highest-scoring dialogue block
    let mut sorted = candidates;
    sort_ocr_lines_reading_order(&mut sorted);

    let max_line_gap = (img_h * 0.065).clamp(48.0, 96.0);
    let mut clusters: Vec<Vec<&'a OcrLineBox>> = Vec::new();
    for line in sorted {
        if let Some(last) = clusters.last_mut() {
            let prev_bottom = last.last().map(|l| l.y + l.height).unwrap_or(0.0);
            if (line.y - prev_bottom).abs() <= max_line_gap {
                last.push(line);
                continue;
            }
        }
        clusters.push(vec![line]);
    }

    // Strip narrow isolated ALL-CAPS vehicle badges / store signs / street plates even on locked bottom bands,
    // while keeping mixed-case lines, wide subtitles, and shouted ALL-CAPS lines with punctuation ("WATCH OUT!").
    if img_w >= 720.0 {
        clusters.retain(|cluster| {
            if cluster.len() > 1 {
                return true;
            }
            let line = cluster[0];
            if !line.text.is_ascii() {
                return true;
            }
            let alpha = line.text.chars().filter(|c| c.is_ascii_alphabetic()).count();
            let has_lower = line.text.chars().any(|c| c.is_ascii_lowercase());
            let has_punct = line
                .text
                .chars()
                .any(|c| matches!(c, '.' | ',' | '!' | '?' | ';' | ':'));
            if !has_lower && !has_punct && alpha <= 14 && line.width < img_w * 0.20 {
                return false;
            }
            true
        });
    }

    // On full-window scans, reject isolated mid/upper-screen 3D props, license plates, and signs
    // so driving scenes without bottom dialogue don't falsely translate street signs.
    if img_h >= 500.0 {
        clusters.retain(|cluster| {
            let avg_cy = cluster
                .iter()
                .map(|l| (l.y + l.height * 0.5) / img_h)
                .sum::<f32>()
                / cluster.len() as f32;
            if cluster.len() > 1 || avg_cy >= 0.70 {
                return true;
            }
            let line = cluster[0];
            if !line.text.is_ascii() {
                return true;
            }
            let alpha = line.text.chars().filter(|c| c.is_ascii_alphabetic()).count();
            let has_lower = line.text.chars().any(|c| c.is_ascii_lowercase());
            let has_punct = line.text.chars().any(|c| matches!(c, '.' | ',' | '!' | '?' | ';' | ':'));
            if alpha < 5 && !has_punct {
                return false;
            }
            if !has_lower && line.width < img_w * 0.32 && !has_punct {
                return false;
            }
            true
        });
    }

    let mut best = clusters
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
        .unwrap_or_default();

    // Strip in-world ALL-CAPS prop/shirt/wall labels (e.g. "SANTC PEF", "ANTOS PERRO")
    // when mixed-case sentence dialogue exists in the same vertical band.
    if best.len() > 1 {
        if let Some(main_line) = best
            .iter()
            .filter(|l| {
                l.text.chars().any(|c| c.is_ascii_lowercase())
                    && l.text.chars().filter(|c| c.is_alphabetic()).count() >= 5
            })
            .max_by_key(|l| l.text.chars().filter(|c| c.is_alphabetic()).count())
            .copied()
        {
            let main_cx = (main_line.x + main_line.width * 0.5) / img_w;
            best.retain(|l| {
                let is_ascii = l.text.is_ascii();
                let has_lower = l.text.chars().any(|c| c.is_ascii_lowercase());
                let alpha = l.text.chars().filter(|c| c.is_alphabetic()).count();
                let has_punct = l
                    .text
                    .chars()
                    .any(|c| matches!(c, '.' | ',' | '!' | '?' | ';' | ':'));
                if is_ascii && !has_lower && !has_punct && alpha <= 18 {
                    return false;
                }
                let cx = (l.x + l.width * 0.5) / img_w;
                if !has_lower && (cx - main_cx).abs() > 0.24 {
                    return false;
                }
                true
            });
        }
    }

    // Reject isolated 1-letter / tiny prop chips like "DEL" or "EXIT" near the bottom edge,
    // while keeping real short dialogue words like "Run", "No", "Wait", "Stop", "WATCH OUT".
    if !best.is_empty() && best.iter().all(|l| l.text.is_ascii()) {
        let total_alpha: usize = best
            .iter()
            .map(|l| l.text.chars().filter(|c| c.is_ascii_alphabetic()).count())
            .sum();
        let any_lower = best
            .iter()
            .any(|l| l.text.chars().any(|c| c.is_ascii_lowercase()));
        let any_punct = best.iter().any(|l| {
            l.text
                .chars()
                .any(|c| matches!(c, '.' | ',' | '!' | '?' | ';' | ':'))
        });
        if (total_alpha < 2 && !any_punct) || (!any_lower && total_alpha <= 4 && !any_punct) {
            return Vec::new();
        }
    }

    sort_ocr_lines_reading_order(&mut best);
    best
}

pub fn fit_region_around_kept_lines(scan_region: &OcrRegion, kept: &[&OcrLineBox]) -> OcrRegion {
    if kept.is_empty() {
        return scan_region.clone();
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
    let pad_top = 110.0f32;
    let pad_bottom = 72.0f32;
    let rel_top = (min_y - pad_top).max(0.0) as u32;
    let rel_bottom = (max_y + pad_bottom).min(scan_region.height as f32) as u32;
    let mut height = rel_bottom.saturating_sub(rel_top).max(260).min(scan_region.height);
    let adjusted_top = if rel_top + height > scan_region.height {
        scan_region.height.saturating_sub(height)
    } else {
        rel_top
    };
    // Bottom subtitles shift down between cutscenes and gameplay; anchor bottom all the way cleanly.
    if rel_bottom >= (scan_region.height * 60) / 100 {
        height = scan_region.height.saturating_sub(adjusted_top);
    }
    height = height.min(scan_region.height);
    OcrRegion {
        left: scan_region.left,
        top: scan_region.top + adjusted_top as i32,
        width: scan_region.width,
        height,
    }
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
        // Try any installed dialect sharing the same primary language prefix (e.g. en-GB for "en")
        let prefix = t.split('-').next().unwrap_or(t).to_ascii_lowercase();
        if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
            for avail in &langs {
                if let Ok(tag_hs) = avail.LanguageTag() {
                    let avail_tag = tag_hs.to_string_lossy().to_ascii_lowercase();
                    if avail_tag == prefix || avail_tag.starts_with(&format!("{prefix}-")) {
                        if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&avail) {
                            return Ok(eng);
                        }
                    }
                }
            }
        }
        return Err(format!(
            "Windows chưa cài gói OCR cho '{source_lang}' ({t}). Hãy cài Language Pack trong Windows Settings hoặc đổi OCR sang Gemini Vision."
        ));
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

/// Crops `(crop_x, crop_y, crop_w, crop_h)` from `rgba` and upscales it cleanly with
/// bilinear interpolation + mild contrast sharpen so Windows OCR reads small game fonts accurately.
pub fn crop_and_upscale_sharpen_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    scale: f32,
) -> Option<(u32, u32, Vec<u8>)> {
    if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
        return None;
    }
    let cx0 = crop_x.min(width - 1);
    let cy0 = crop_y.min(height - 1);
    let cw = crop_w.max(1).min(width - cx0);
    let ch = crop_h.max(1).min(height - cy0);

    let s = scale.clamp(1.0, 3.0);
    let out_w = ((cw as f32 * s).round() as u32).clamp(1, 2600);
    let out_h = ((ch as f32 * s).round() as u32).clamp(1, 900);

    let mut upscaled = vec![255u8; (out_w as usize) * (out_h as usize) * 4];
    let stride = (width as usize) * 4;
    let inv_scale_x = cw as f32 / out_w as f32;
    let inv_scale_y = ch as f32 / out_h as f32;

    for oy in 0..out_h {
        let sy = (cy0 as f32) + (oy as f32 + 0.5) * inv_scale_y - 0.5;
        let y0 = (sy.floor() as i32).clamp(0, (height - 1) as i32) as usize;
        let y1 = (y0 + 1).min((height - 1) as usize);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);
        let wy0 = 1.0 - fy;

        for ox in 0..out_w {
            let sx = (cx0 as f32) + (ox as f32 + 0.5) * inv_scale_x - 0.5;
            let x0 = (sx.floor() as i32).clamp(0, (width - 1) as i32) as usize;
            let x1 = (x0 + 1).min((width - 1) as usize);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);
            let wx0 = 1.0 - fx;

            let i00 = y0 * stride + x0 * 4;
            let i10 = y0 * stride + x1 * 4;
            let i01 = y1 * stride + x0 * 4;
            let i11 = y1 * stride + x1 * 4;

            let dst = ((oy as usize) * (out_w as usize) + (ox as usize)) * 4;
            for c in 0..3 {
                let top = rgba[i00 + c] as f32 * wx0 + rgba[i10 + c] as f32 * fx;
                let bot = rgba[i01 + c] as f32 * wx0 + rgba[i11 + c] as f32 * fx;
                upscaled[dst + c] = (top * wy0 + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            upscaled[dst + 3] = 255;
        }
    }

    // Mild 3x3 unsharp mask on interior pixels to crisp up thin subtitle strokes
    if out_w >= 4 && out_h >= 4 {
        let copy = upscaled.clone();
        let ostride = (out_w as usize) * 4;
        for y in 1..(out_h as usize - 1) {
            for x in 1..(out_w as usize - 1) {
                let idx = y * ostride + x * 4;
                for c in 0..3 {
                    let center = copy[idx + c] as i32;
                    let cross = (copy[idx - 4 + c] as i32
                        + copy[idx + 4 + c] as i32
                        + copy[idx - ostride + c] as i32
                        + copy[idx + ostride + c] as i32)
                        >> 2;
                    let sharp = center + ((center - cross) * 2) / 5;
                    upscaled[idx + c] = sharp.clamp(0, 255) as u8;
                }
            }
        }
    }

    Some((out_w, out_h, upscaled))
}

/// Converts noisy game subtitle strips into clean high-contrast dark-text-on-white
/// while preserving anti-aliased glyph edges (inspired by LunaTranslator preprocessing).
pub fn isolate_high_contrast_text_rgba(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let pixel_cnt = (width as usize).saturating_mul(height as usize);
    if pixel_cnt == 0 || rgba.len() < pixel_cnt * 4 {
        return rgba.to_vec();
    }

    let mut lumas = Vec::with_capacity(pixel_cnt);
    let mut hist = [0u32; 256];
    for px in rgba[..pixel_cnt * 4].chunks_exact(4) {
        let l = ((px[0] as u32 * 77 + px[1] as u32 * 150 + px[2] as u32 * 29) >> 8) as u8;
        lumas.push(l);
        hist[l as usize] += 1;
    }

    let pct = |q: f32| -> u8 {
        let target = ((pixel_cnt as f32) * q) as u32;
        let mut acc = 0u32;
        for (val, &cnt) in hist.iter().enumerate() {
            acc += cnt;
            if acc >= target {
                return val as u8;
            }
        }
        255
    };

    let p10 = pct(0.10) as f32;
    let p50 = pct(0.50) as f32;
    let p92 = pct(0.92) as f32;

    // Detect light-text-on-dark/mixed-bg vs dark-text-on-light-box
    let light_text = p92 >= 180.0 && (p92 - p50) >= 35.0;
    let mut out = vec![255u8; pixel_cnt * 4];

    if light_text {
        // Isolate bright glyph strokes cleanly as crisp black ink on white paper
        let low_cut = (p50 + (p92 - p50) * 0.35).clamp(115.0, 210.0);
        let high_cut = (p92 - 8.0).max(low_cut + 20.0);
        let span = (high_cut - low_cut).max(1.0);
        for (i, &l) in lumas.iter().enumerate() {
            let t = ((l as f32 - low_cut) / span).clamp(0.0, 1.0);
            let ink = ((1.0 - t) * 255.0).round() as u8;
            let d = i * 4;
            out[d] = ink;
            out[d + 1] = ink;
            out[d + 2] = ink;
            out[d + 3] = 255;
        }
    } else {
        // Contrast-stretch dark text on lighter dialogue box -> clean black ink on white
        let low_cut = p10.min(130.0);
        let high_cut = p50.max(low_cut + 30.0);
        let span = (high_cut - low_cut).max(1.0);
        for (i, &l) in lumas.iter().enumerate() {
            let t = ((l as f32 - low_cut) / span).clamp(0.0, 1.0);
            let val = (t * 255.0).round() as u8;
            let d = i * 4;
            out[d] = val;
            out[d + 1] = val;
            out[d + 2] = val;
            out[d + 3] = 255;
        }
    }
    out
}

/// Isolates bright/yellow game subtitle text that has a dark outline or shadow (e.g. GTA V white text
/// over bright concrete/sky) using an O(W*H) separable 11x11 minimum-luma filter.
/// Uniform bright backgrounds (pavement, sky, snow) have high local minimums so they turn pure white,
/// while bright glyph strokes next to a dark outline become crisp black ink on white.
pub fn extract_outlined_subtitle_rgba(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let pixel_cnt = w.saturating_mul(h);
    if pixel_cnt == 0 || rgba.len() < pixel_cnt * 4 {
        return rgba.to_vec();
    }

    let mut lumas = vec![0u8; pixel_cnt];
    for (i, px) in rgba[..pixel_cnt * 4].chunks_exact(4).enumerate() {
        lumas[i] = ((px[0] as u32 * 77 + px[1] as u32 * 150 + px[2] as u32 * 29) >> 8) as u8;
    }

    const R: usize = 6;
    let mut hmin = vec![255u8; pixel_cnt];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let x0 = x.saturating_sub(R);
            let x1 = (x + R).min(w - 1);
            let mut m = 255u8;
            for xx in x0..=x1 {
                let v = lumas[row + xx];
                if v < m {
                    m = v;
                }
            }
            hmin[row + x] = m;
        }
    }

    let mut out = vec![255u8; pixel_cnt * 4];
    for y in 0..h {
        let y0 = y.saturating_sub(R);
        let y1 = (y + R).min(h - 1);
        for x in 0..w {
            let idx = y * w + x;
            let l = lumas[idx];
            let d = idx * 4;
            let r = rgba[d];
            let g = rgba[d + 1];
            let b = rgba[d + 2];
            let sat = r.max(g).max(b).saturating_sub(r.min(g).min(b));
            // Keep smooth anti-aliased thin strokes (>=136) for white, yellow, or cyan/light-blue
            // subtitles so thin glyphs like i/l/t/apostrophe don't break into jagged fragments.
            let is_white_sub = l >= 136 && sat <= 88;
            let is_yellow_sub = r >= 165 && g >= 135 && b <= 135 && l >= 130;
            let is_cyan_sub = g >= 165 && b >= 165 && l >= 145;
            if !is_white_sub && !is_yellow_sub && !is_cyan_sub {
                continue;
            }
            let mut local_min = 255u8;
            for yy in y0..=y1 {
                let v = hmin[yy * w + x];
                if v < local_min {
                    local_min = v;
                }
            }
            let contrast = l.saturating_sub(local_min);
            // Catch crisp dark outlines, thin anti-aliased strokes next to dark borders, and
            // bright white cores over bright floors with semi-transparent drop shadows.
            let outlined_hit = (local_min <= 138 && contrast >= 64)
                || (l >= 210 && local_min <= 154 && contrast >= 52);
            if outlined_hit {
                let base_l = if is_yellow_sub || is_cyan_sub {
                    126.0
                } else {
                    130.0
                };
                let t = ((l as f32 - base_l) / (234.0 - base_l).max(1.0)).clamp(0.0, 1.0);
                let ink = ((1.0 - t) * 215.0).round() as u8;
                out[d] = ink;
                out[d + 1] = ink;
                out[d + 2] = ink;
                out[d + 3] = 255;
            }
        }
    }
    out
}

/// Fast O(W*H) gate checking whether an outline-isolated strip actually contains real dark letter
/// strokes in the center dialogue zone, skipping blank/dark frames without hurting noisy scenes.
pub fn has_subtitle_ink_band(outlined_rgba: &[u8], width: u32, height: u32) -> bool {
    let w = width as usize;
    let h = height as usize;
    if w < 32 || h < 16 || outlined_rgba.len() < w * h * 4 {
        return false;
    }
    let x0 = (w * 10) / 100;
    let x1 = ((w * 90) / 100).max(x0 + 1).min(w);

    let mut total_ink = 0usize;
    let mut active_rows = 0usize;
    for y in 0..h {
        let mut row_ink = 0usize;
        let row_base = y * w;
        for x in x0..x1 {
            if outlined_rgba[(row_base + x) * 4] < 180 {
                row_ink += 1;
            }
        }
        if row_ink >= 8 {
            active_rows += 1;
        }
        total_ink += row_ink;
    }

    total_ink >= 90 && active_rows >= 6
}

/// Samples 4 horizontal quarters of the bottom subtitle zone in <0.1ms to check if bright scenery
/// or a partial sunbeam crosses any part of the line (mixed dark + bright backgrounds).
pub fn strip_has_bright_background(rgba: &[u8], width: u32, height: u32) -> bool {
    let w = width as usize;
    let h = height as usize;
    if w < 32 || h < 16 || rgba.len() < w * h * 4 {
        return false;
    }
    let x0 = (w * 18) / 100;
    let x1 = ((w * 82) / 100).max(x0 + 4).min(w);
    let span = x1 - x0;
    let y0 = (h * 68) / 100;
    let y1 = ((h * 97) / 100).max(y0 + 1).min(h);
    let mut total = [0usize; 4];
    let mut bright = [0usize; 4];
    for y in (y0..y1).step_by(3) {
        let row = y * w;
        for x in (x0..x1).step_by(6) {
            let q = (((x - x0) * 4) / span).min(3);
            let d = (row + x) * 4;
            let l = (rgba[d] as u32 * 77 + rgba[d + 1] as u32 * 150 + rgba[d + 2] as u32 * 29) >> 8;
            total[q] += 1;
            if l >= 140 {
                bright[q] += 1;
            }
        }
    }
    (0..4).any(|q| total[q] > 0 && bright[q] * 100 >= total[q] * 28)
}

/// Scores OCR output cleanliness: rewards multi-letter words & letters, penalizes noisy punctuation
/// and common thin-font OCR character confusions (e.g. `l` instead of `I`, digits inside English words).
pub fn ocr_readability_score(text: &str) -> i32 {
    let mut score = 0i32;
    for tok in text.split_whitespace() {
        let alpha = tok.chars().filter(|c| c.is_alphabetic()).count() as i32;
        let digits = tok.chars().filter(|c| c.is_ascii_digit()).count() as i32;
        let junk = tok
            .chars()
            .filter(|c| matches!(c, '|' | '~' | '^' | '_' | '`' | '\\' | '<' | '>'))
            .count() as i32;
        score += alpha * 3 - junk * 6;
        if alpha >= 2 {
            score += 4;
        } else if alpha == 1 && tok.chars().count() == 1 && !matches!(tok, "I" | "a" | "A") {
            score -= 2;
        }
        let lower = tok.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "l" | "l'm" | "l’m" | "l'll" | "l’ll" | "l've" | "l’ve" | "l'd" | "l’d" | "lt's"
                | "lt’s" | "lt" | "lsn't" | "lsn’t" | "lf" | "ln" | "ls"
        ) {
            score -= 4;
        }
        if alpha > 0 && digits > 0 {
            let is_ordinal = lower.ends_with("st")
                || lower.ends_with("nd")
                || lower.ends_with("rd")
                || lower.ends_with("th");
            if !is_ordinal {
                score -= 5;
            }
        }
    }
    score
}

fn has_suspicious_ocr_artifacts(text: &str) -> bool {
    if text
        .chars()
        .any(|c| matches!(c, '|' | '~' | '^' | '_' | '\\' | '<' | '>'))
    {
        return true;
    }
    for tok in text.split_whitespace() {
        let trimmed = tok.trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';' | ':' | '"' | '(' | ')'));
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if trimmed.is_ascii() {
            let alpha = trimmed.chars().filter(|c| c.is_ascii_alphabetic()).count();
            let digits = trimmed.chars().filter(|c| c.is_ascii_digit()).count();
            if alpha > 0
                && digits > 0
                && !(low.ends_with("st")
                    || low.ends_with("nd")
                    || low.ends_with("rd")
                    || low.ends_with("th"))
            {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct OcrOutcome {
    pub text: String,
    pub norm_y_range: Option<(f32, f32)>,
}

fn kept_norm_y_range(kept: &[&OcrLineBox], img_h: u32) -> Option<(f32, f32)> {
    if kept.is_empty() || img_h == 0 {
        return None;
    }
    let min_y = kept
        .iter()
        .map(|l| l.y)
        .fold(f32::INFINITY, f32::min);
    let max_b = kept
        .iter()
        .map(|l| l.y + l.height)
        .fold(0.0f32, f32::max);
    if !min_y.is_finite() || max_b <= min_y {
        return None;
    }
    let h = img_h as f32;
    Some(((min_y / h).clamp(0.0, 1.0), (max_b / h).clamp(0.0, 1.0)))
}

fn join_ocr_lines<'a>(lines: impl IntoIterator<Item = &'a OcrLineBox>) -> String {
    lines
        .into_iter()
        .map(|l| l.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn windows_ocr_rgba(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    source_lang: String,
    spatial_filter: bool,
    scan_region: &OcrRegion,
    exclude_rects: &[OcrRegion],
) -> Result<OcrOutcome, String> {
    // Upscale compact subtitle strips immediately before Pass 1 so Windows OCR reads small fonts
    // cleanly at native speed (~15-25ms) without clipping edge words.
    let (pass1_w, pass1_h, pass1_rgba, scale_used) = if width < 900 && height < 260 {
        if let Some((uw, uh, up)) =
            crop_and_upscale_sharpen_rgba(&rgba, width, height, 0, 0, width, height, 2.0)
        {
            let sx = uw as f32 / (width.max(1) as f32);
            (uw, uh, up, sx)
        } else {
            (width, height, rgba.clone(), 1.0)
        }
    } else if height <= 420 {
        if let Some((uw, uh, up)) =
            crop_and_upscale_sharpen_rgba(&rgba, width, height, 0, 0, width, height, 1.5)
        {
            let sx = uw as f32 / (width.max(1) as f32);
            (uw, uh, up, sx)
        } else {
            (width, height, rgba.clone(), 1.0)
        }
    } else {
        (width, height, rgba.clone(), 1.0)
    };

    let raw_lines = windows_ocr_lines(pass1_rgba.clone(), pass1_w, pass1_h, source_lang.clone())?;
    let lines: Vec<OcrLineBox> = if scale_used > 1.01 {
        raw_lines
            .into_iter()
            .map(|mut l| {
                l.x /= scale_used;
                l.y /= scale_used;
                l.width /= scale_used;
                l.height /= scale_used;
                l
            })
            .collect()
    } else {
        raw_lines
    };
    let kept = select_subtitle_lines_multi(&lines, scan_region, spatial_filter, exclude_rects);
    let y_range = kept_norm_y_range(&kept, height);
    let pass1_text = join_ocr_lines(kept.iter().copied());

    // On compact subtitle strips (or when raw Pass 1 missed/chopped text on bright scenes),
    // also run Windows OCR on the 11x11 outline-isolated image (~10ms) and keep whichever
    // yields the cleaner, more complete readability score.
    let mut best_text = pass1_text.clone();
    let mut best_y_range = y_range;
    let should_try_outlined = height <= 560
        || (width >= 1000 && height.saturating_mul(100) <= width.saturating_mul(46))
        || kept.is_empty()
        || has_suspicious_ocr_artifacts(&pass1_text)
        || ocr_readability_score(&pass1_text) < 40;

    if should_try_outlined {
        let outlined = extract_outlined_subtitle_rgba(&pass1_rgba, pass1_w, pass1_h);
        if let Ok(out_raw_lines) = windows_ocr_lines(outlined, pass1_w, pass1_h, source_lang.clone()) {
            let out_lines: Vec<OcrLineBox> = if scale_used > 1.01 {
                out_raw_lines
                    .into_iter()
                    .map(|mut l| {
                        l.x /= scale_used;
                        l.y /= scale_used;
                        l.width /= scale_used;
                        l.height /= scale_used;
                        l
                    })
                    .collect()
            } else {
                out_raw_lines
            };
            let out_kept =
                select_subtitle_lines_multi(&out_lines, scan_region, spatial_filter, exclude_rects);
            let out_text = join_ocr_lines(out_kept.iter().copied());
            if !out_text.is_empty()
                && (best_text.is_empty()
                    || ocr_readability_score(&out_text) > ocr_readability_score(&best_text) + 2)
            {
                best_text = out_text;
                best_y_range = kept_norm_y_range(&out_kept, height).or(best_y_range);
            }
        }
    }

    if best_text.is_empty() {
        return Ok(OcrOutcome {
            text: best_text,
            norm_y_range: None,
        });
    }

    // Pass 2: refine only if still noisy/weak on small fonts (< 46px)
    let pass1_needs_refine =
        has_suspicious_ocr_artifacts(&best_text) || ocr_readability_score(&best_text) < 20;
    let avg_h = kept
        .iter()
        .map(|l| l.height)
        .sum::<f32>()
        / (kept.len().max(1) as f32);
    if pass1_needs_refine && !kept.is_empty() && avg_h > 0.0 && avg_h < 46.0 {
        let min_x = kept.iter().map(|l| l.x).fold(f32::INFINITY, f32::min);
        let min_y = kept.iter().map(|l| l.y).fold(f32::INFINITY, f32::min);
        let max_r = kept
            .iter()
            .map(|l| l.x + l.width)
            .fold(0.0f32, f32::max);
        let max_b = kept
            .iter()
            .map(|l| l.y + l.height)
            .fold(0.0f32, f32::max);

        let pad_x = (width as f32 * 0.08).clamp(48.0, 140.0);
        let pad_y = 16.0f32;
        let cx = ((min_x - pad_x).max(0.0) as u32).min(width.saturating_sub(1));
        let cy = ((min_y - pad_y).max(0.0) as u32).min(height.saturating_sub(1));
        let cr = ((max_r + pad_x).min(width as f32) as u32).clamp(cx + 1, width.max(1));
        let cb = ((max_b + pad_y).min(height as f32) as u32).clamp(cy + 1, height.max(1));
        let cw = cr - cx;
        let ch = cb - cy;

        let target_scale = (56.0 / avg_h).clamp(1.6, 2.8);
        if let Some((uw, uh, strip)) =
            crop_and_upscale_sharpen_rgba(&rgba, width, height, cx, cy, cw, ch, target_scale)
        {
            let isolated = isolate_high_contrast_text_rgba(&strip, uw, uh);
            let mut candidates: Vec<String> = Vec::with_capacity(2);
            candidates.push(best_text.clone());

            if let Ok(iso_lines) = windows_ocr_lines(isolated, uw, uh, source_lang) {
                let mut ordered: Vec<&OcrLineBox> = iso_lines
                    .iter()
                    .filter(|l| !l.text.trim().is_empty())
                    .collect();
                sort_ocr_lines_reading_order(&mut ordered);
                let t = join_ocr_lines(ordered);
                if !t.is_empty() {
                    candidates.push(t);
                }
            }
            if let Some(best) = candidates.into_iter().max_by_key(|s| ocr_readability_score(s)) {
                return Ok(OcrOutcome {
                    text: best,
                    norm_y_range: best_y_range,
                });
            }
        }
    }

    Ok(OcrOutcome {
        text: best_text,
        norm_y_range: best_y_range,
    })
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
    exclude_rects: Vec<OcrRegion>,
) -> Result<OcrOutcome, String> {
    match cfg.ocr_engine.as_str() {
        "gemini_vision" => match ocr_gemini_vision(client, &rgba, width, height, cfg).await {
            Ok(txt) => Ok(OcrOutcome {
                text: txt,
                norm_y_range: None,
            }),
            Err(VisionErr::Fatal(e)) => Err(e),
            Err(VisionErr::Fallback) => {
                run_local_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rects).await
            }
        },
        "openai_vision" => match ocr_openai_vision(client, &rgba, width, height, cfg).await {
            Ok(txt) => Ok(OcrOutcome {
                text: txt,
                norm_y_range: None,
            }),
            Err(VisionErr::Fatal(e)) => Err(e),
            Err(VisionErr::Fallback) => {
                run_local_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rects).await
            }
        },
        "paddle_ocr" => {
            run_local_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rects).await
        }
        _ => run_windows_ocr_blocking(rgba, width, height, cfg, scan_region, exclude_rects).await,
    }
}

enum VisionErr {
    Fatal(String),
    Fallback,
}

async fn run_local_ocr_blocking(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    cfg: &AppConfig,
    scan_region: OcrRegion,
    exclude_rects: Vec<OcrRegion>,
) -> Result<OcrOutcome, String> {
    let lang = cfg.source_lang.clone();
    let spatial = cfg.smart_subtitle_filter;
    let try_paddle = crate::ocr_paddle::is_available_for_lang(&lang);
    tokio::task::spawn_blocking(move || {
        if try_paddle {
            let pick_better = |cur_text: &str,
                               cur_score: i32,
                               cand_text: &str,
                               cand_score: i32|
             -> bool {
                if cand_text.is_empty() {
                    return false;
                }
                if cur_text.is_empty() {
                    return true;
                }
                let cur_lower = cur_text.chars().next().is_some_and(|c| c.is_ascii_lowercase());
                let cand_upper = cand_text.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                let fixed_left =
                    cur_lower && cand_upper && cand_text.chars().count() >= cur_text.chars().count();
                let cur_bad = has_suspicious_ocr_artifacts(cur_text);
                let cand_clean = !has_suspicious_ocr_artifacts(cand_text);
                fixed_left
                    || (cand_clean && (cand_score > cur_score + 2 || (cur_bad && cand_score >= cur_score)))
            };

            let is_compact_strip = height <= 560
                || (width >= 1000 && height.saturating_mul(100) <= width.saturating_mul(46));
            let outlined_first = if is_compact_strip && strip_has_bright_background(&rgba, width, height) {
                let outlined = extract_outlined_subtitle_rgba(&rgba, width, height);
                if has_subtitle_ink_band(&outlined, width, height) {
                    Some(outlined)
                } else {
                    None
                }
            } else {
                None
            };

            let (primary_res, used_outlined_first, outlined_buf) = match outlined_first {
                Some(outlined) => (
                    crate::ocr_paddle::recognize_lines(&outlined, width, height, &lang),
                    true,
                    Some(outlined),
                ),
                None => (
                    crate::ocr_paddle::recognize_lines(&rgba, width, height, &lang),
                    false,
                    None,
                ),
            };

            if let Ok(lines) = primary_res {
                let kept = select_subtitle_lines_multi(
                    &lines,
                    &scan_region,
                    spatial,
                    &exclude_rects,
                );
                let mut best_y_range = kept_norm_y_range(&kept, height);
                let mut best_text = join_ocr_lines(kept.iter().copied());
                let mut best_score = ocr_readability_score(&best_text);
                let primary_starts_lower = best_text
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase());
                let primary_suspicious = has_suspicious_ocr_artifacts(&best_text);
                let auto_ascii = (lang == "auto" || lang.is_empty())
                    && best_text.is_ascii()
                    && best_text.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 5;

                // Dual verification / rescue:
                // - When Pass 1 ran on background-removed `outlined`, fall back to raw `rgba` if empty
                //   (e.g. dark-on-light boxes or shadowless subtitles) or if Pass 1 looks clipped/noisy.
                // - When Pass 1 ran on raw `rgba`, fall back to lightweight Windows OCR + outline rescue if empty.
                let alpha_cnt = best_text.chars().filter(|c| c.is_alphabetic()).count();
                let needs_fallback = is_compact_strip
                    && (best_text.is_empty()
                        || primary_suspicious
                        || primary_starts_lower
                        || (best_score < 12 && alpha_cnt >= 5));

                if needs_fallback {
                    let fb_lang = if auto_ascii { "en" } else { lang.as_str() };
                    if used_outlined_first {
                        let mut allow_raw_paddle = !best_text.is_empty();
                        if best_text.is_empty() {
                            if let Some(ref outlined) = outlined_buf {
                                if let Ok(out_win_lines) = windows_ocr_lines(
                                    outlined.clone(),
                                    width,
                                    height,
                                    fb_lang.to_string(),
                                ) {
                                    let win_kept = select_subtitle_lines_multi(
                                        &out_win_lines,
                                        &scan_region,
                                        spatial,
                                        &exclude_rects,
                                    );
                                    let wt = join_ocr_lines(win_kept.iter().copied());
                                    if !wt.trim().is_empty() {
                                        let ws = ocr_readability_score(&wt);
                                        if pick_better(&best_text, best_score, &wt, ws) {
                                            best_text = wt;
                                            best_score = ws;
                                            best_y_range =
                                                kept_norm_y_range(&win_kept, height).or(best_y_range);
                                        }
                                    }
                                }
                            }
                            if best_text.is_empty() {
                                if let Ok(raw_win_lines) =
                                    windows_ocr_lines(rgba.clone(), width, height, fb_lang.to_string())
                                {
                                    let win_kept = select_subtitle_lines_multi(
                                        &raw_win_lines,
                                        &scan_region,
                                        spatial,
                                        &exclude_rects,
                                    );
                                    let wt = join_ocr_lines(win_kept.iter().copied());
                                    if !wt.trim().is_empty() {
                                        let ws = ocr_readability_score(&wt);
                                        if pick_better(&best_text, best_score, &wt, ws) {
                                            best_text = wt;
                                            best_score = ws;
                                            best_y_range = kept_norm_y_range(&win_kept, height).or(best_y_range);
                                        }
                                        allow_raw_paddle = true;
                                    }
                                } else {
                                    allow_raw_paddle = true;
                                }
                            }
                        }

                        if allow_raw_paddle {
                            if let Ok(raw_lines) =
                                crate::ocr_paddle::recognize_lines(&rgba, width, height, fb_lang)
                            {
                                let raw_kept = select_subtitle_lines_multi(
                                    &raw_lines,
                                    &scan_region,
                                    spatial,
                                    &exclude_rects,
                                );
                                let raw_text = join_ocr_lines(raw_kept.iter().copied());
                                let raw_score = ocr_readability_score(&raw_text);
                                if pick_better(&best_text, best_score, &raw_text, raw_score) {
                                    best_text = raw_text;
                                    best_score = raw_score;
                                    best_y_range =
                                        kept_norm_y_range(&raw_kept, height).or(best_y_range);
                                }
                            }
                        }
                    } else {
                        let outlined = outlined_buf
                            .unwrap_or_else(|| extract_outlined_subtitle_rgba(&rgba, width, height));
                        let mut gate_text = String::new();
                        let mut gate_score = i32::MIN;
                        let mut gate_y_range = None;

                        let allow_paddle_outline = if !best_text.is_empty() {
                            true
                        } else {
                            let mut found_gate = false;
                            if has_subtitle_ink_band(&outlined, width, height) {
                                if let Ok(win_lines) = windows_ocr_lines(
                                    outlined.clone(),
                                    width,
                                    height,
                                    fb_lang.to_string(),
                                ) {
                                    let win_kept = select_subtitle_lines_multi(
                                        &win_lines,
                                        &scan_region,
                                        spatial,
                                        &exclude_rects,
                                    );
                                    let wt = join_ocr_lines(win_kept.iter().copied());
                                    if !wt.trim().is_empty() {
                                        gate_score = ocr_readability_score(&wt);
                                        gate_y_range = kept_norm_y_range(&win_kept, height);
                                        gate_text = wt;
                                        found_gate = true;
                                    }
                                } else {
                                    found_gate = true;
                                }
                            }
                            if !found_gate {
                                if let Ok(raw_win_lines) =
                                    windows_ocr_lines(rgba.clone(), width, height, fb_lang.to_string())
                                {
                                    let win_kept = select_subtitle_lines_multi(
                                        &raw_win_lines,
                                        &scan_region,
                                        spatial,
                                        &exclude_rects,
                                    );
                                    let wt = join_ocr_lines(win_kept.iter().copied());
                                    if !wt.trim().is_empty() {
                                        gate_score = ocr_readability_score(&wt);
                                        gate_y_range = kept_norm_y_range(&win_kept, height);
                                        gate_text = wt;
                                    }
                                }
                            }
                            found_gate
                        };

                        if allow_paddle_outline {
                            if let Ok(out_lines) =
                                crate::ocr_paddle::recognize_lines(&outlined, width, height, fb_lang)
                            {
                                let out_kept = select_subtitle_lines_multi(
                                    &out_lines,
                                    &scan_region,
                                    spatial,
                                    &exclude_rects,
                                );
                                let out_text = join_ocr_lines(out_kept.iter().copied());
                                let out_score = ocr_readability_score(&out_text);
                                if pick_better(&best_text, best_score, &out_text, out_score) {
                                    best_text = out_text;
                                    best_score = out_score;
                                    best_y_range =
                                        kept_norm_y_range(&out_kept, height).or(best_y_range);
                                }
                            }
                        }

                        if !gate_text.is_empty()
                            && pick_better(&best_text, best_score, &gate_text, gate_score)
                        {
                            best_text = gate_text;
                            best_score = gate_score;
                            best_y_range = gate_y_range.or(best_y_range);
                        }
                    }
                }

                // Tight-crop refinement: ONLY when PP-OCR sees actual glitches, very weak text,
                // or English text under "auto" (CJK) mode; skip on clean reads so OCR stays fast.
                if !kept.is_empty() && !best_text.is_empty() {
                    let avg_h = kept.iter().map(|l| l.height).sum::<f32>() / (kept.len() as f32);
                    let suspicious = has_suspicious_ocr_artifacts(&best_text);
                    let low_score = best_score < 16;

                    if suspicious || low_score || auto_ascii {
                        let min_x = kept.iter().map(|l| l.x).fold(f32::INFINITY, f32::min);
                        let min_y = kept.iter().map(|l| l.y).fold(f32::INFINITY, f32::min);
                        let max_r = kept
                            .iter()
                            .map(|l| l.x + l.width)
                            .fold(0.0f32, f32::max);
                        let max_b = kept
                            .iter()
                            .map(|l| l.y + l.height)
                            .fold(0.0f32, f32::max);

                        let pad_x = 42.0f32;
                        let pad_y = 14.0f32;
                        let cx = ((min_x - pad_x).max(0.0) as u32).min(width.saturating_sub(1));
                        let cy = ((min_y - pad_y).max(0.0) as u32).min(height.saturating_sub(1));
                        let cr =
                            ((max_r + pad_x).min(width as f32) as u32).clamp(cx + 1, width.max(1));
                        let cb =
                            ((max_b + pad_y).min(height as f32) as u32).clamp(cy + 1, height.max(1));
                        let cw = cr - cx;
                        let ch = cb - cy;

                        let scale = if avg_h > 0.0 && avg_h < 38.0 {
                            (48.0 / avg_h.max(14.0)).clamp(1.25, 2.2)
                        } else {
                            1.0
                        };

                        if let Some((uw, uh, crop_rgba)) =
                            crop_and_upscale_sharpen_rgba(&rgba, width, height, cx, cy, cw, ch, scale)
                        {
                            if auto_ascii {
                                if let Ok(en_lines) =
                                    crate::ocr_paddle::recognize_lines(&crop_rgba, uw, uh, "en")
                                {
                                    let mut ordered: Vec<&OcrLineBox> = en_lines
                                        .iter()
                                        .filter(|l| !l.text.trim().is_empty())
                                        .collect();
                                    sort_ocr_lines_reading_order(&mut ordered);
                                    let en_text = join_ocr_lines(ordered);
                                    let en_score = ocr_readability_score(&en_text);
                                    if !en_text.is_empty() && en_score >= best_score {
                                        best_text = en_text;
                                        best_score = en_score;
                                    }
                                }
                            }

                            if suspicious || low_score {
                                let isolated = isolate_high_contrast_text_rgba(&crop_rgba, uw, uh);
                                let win_lang = if auto_ascii {
                                    "en".to_string()
                                } else {
                                    lang.clone()
                                };
                                if let Ok(iso_lines) =
                                    windows_ocr_lines(isolated, uw, uh, win_lang)
                                {
                                    let mut ordered: Vec<&OcrLineBox> = iso_lines
                                        .iter()
                                        .filter(|l| !l.text.trim().is_empty())
                                        .collect();
                                    sort_ocr_lines_reading_order(&mut ordered);
                                    let iso_text = join_ocr_lines(ordered);
                                    let iso_score = ocr_readability_score(&iso_text);
                                    if !iso_text.is_empty()
                                        && (iso_score > best_score + 2
                                            || (suspicious
                                                && !has_suspicious_ocr_artifacts(&iso_text)
                                                && iso_score >= best_score))
                                    {
                                        best_text = iso_text;
                                    }
                                }
                            }

                            return Ok(OcrOutcome {
                                text: best_text,
                                norm_y_range: best_y_range,
                            });
                        }
                    }
                }
                return Ok(OcrOutcome {
                    text: best_text,
                    norm_y_range: best_y_range,
                });
            }
        }
        windows_ocr_rgba(
            rgba,
            width,
            height,
            lang,
            spatial,
            &scan_region,
            &exclude_rects,
        )
    })
    .await
    .map_err(|e| format!("OCR join error: {e}"))?
}

async fn run_windows_ocr_blocking(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    cfg: &AppConfig,
    scan_region: OcrRegion,
    exclude_rects: Vec<OcrRegion>,
) -> Result<OcrOutcome, String> {
    let lang = cfg.source_lang.clone();
    let spatial = cfg.smart_subtitle_filter;
    let paddle_fallback = crate::ocr_paddle::is_available_for_lang(&lang);
    tokio::task::spawn_blocking(move || {
        let backup = if paddle_fallback {
            Some(rgba.clone())
        } else {
            None
        };
        match windows_ocr_rgba(
            rgba,
            width,
            height,
            lang.clone(),
            spatial,
            &scan_region,
            &exclude_rects,
        ) {
            Ok(outcome) => Ok(outcome),
            Err(win_err) => {
                if let Some(raw) = backup {
                    if let Ok(lines) = crate::ocr_paddle::recognize_lines(&raw, width, height, &lang) {
                        let kept = select_subtitle_lines_multi(
                            &lines,
                            &scan_region,
                            spatial,
                            &exclude_rects,
                        );
                        let norm_y_range = kept_norm_y_range(&kept, height);
                        let text = join_ocr_lines(kept.iter().copied());
                        return Ok(OcrOutcome { text, norm_y_range });
                    }
                }
                Err(win_err)
            }
        }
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
    fn full_window_filter_drops_gta_street_signs_and_license_plates() {
        let scan = OcrRegion {
            left: 192,
            top: 54,
            width: 1536,
            height: 1015,
        };
        let props_and_hud = vec![
            OcrLineBox {
                text: "Press E to sound horn.".into(),
                x: 24.0,
                y: 28.0,
                width: 320.0,
                height: 22.0,
            },
            OcrLineBox {
                text: "46EEK572".into(),
                x: 710.0,
                y: 610.0,
                width: 110.0,
                height: 24.0,
            },
            OcrLineBox {
                text: "AMMU-NATION".into(),
                x: 620.0,
                y: 440.0,
                width: 280.0,
                height: 30.0,
            },
        ];
        let kept = select_subtitle_lines(&props_and_hud, &scan, true, None);
        assert!(kept.is_empty());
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

    #[test]
    fn crop_and_upscale_sharpen_produces_expected_dimensions() {
        let rgba = vec![200u8; 40 * 20 * 4];
        let (uw, uh, out) =
            crop_and_upscale_sharpen_rgba(&rgba, 40, 20, 5, 4, 20, 10, 2.5).unwrap();
        assert_eq!(uw, 50);
        assert_eq!(uh, 25);
        assert_eq!(out.len(), 50 * 25 * 4);
    }

    #[test]
    fn isolate_contrast_turns_bright_text_dark_on_white() {
        // Dark background (luma ~30) with bright white stroke pixels (245)
        let mut rgba = vec![30u8; 20 * 10 * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        // Make ~15% pixels bright subtitle text
        for i in 0..30 {
            let d = i * 4;
            rgba[d] = 245;
            rgba[d + 1] = 245;
            rgba[d + 2] = 245;
        }
        let iso = isolate_high_contrast_text_rgba(&rgba, 20, 10);
        // White subtitle stroke becomes dark ink (< 40), dark background becomes white (> 230)
        assert!(iso[0] < 40);
        assert!(iso[40 * 4] > 230);
    }

    #[test]
    fn outline_isolator_keeps_outlined_white_text_and_erases_bright_concrete() {
        // Bright sunlit concrete background (luma ~195) everywhere
        let w = 24usize;
        let h = 16usize;
        let mut rgba = vec![195u8; w * h * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        // Dark outline around (12, 8) and bright white letter center at (12, 8)
        for dy in -2i32..=2 {
            for dx in -2i32..=2 {
                let x = (12 + dx) as usize;
                let y = (8 + dy) as usize;
                let d = (y * w + x) * 4;
                rgba[d] = 25;
                rgba[d + 1] = 25;
                rgba[d + 2] = 25;
            }
        }
        let c = (8 * w + 12) * 4;
        rgba[c] = 245;
        rgba[c + 1] = 245;
        rgba[c + 2] = 245;

        let out = extract_outlined_subtitle_rgba(&rgba, w as u32, h as u32);
        // Concrete corner (0, 0) turns pure white (255); outlined letter center turns dark (< 40)
        assert_eq!(out[0], 255);
        assert!(out[c] < 40);
    }

    #[test]
    fn readability_score_prefers_clean_words_over_glitches() {
        assert!(
            ocr_readability_score("I'm sure it's fine now.")
                > ocr_readability_score("|'m sur3 _ ~ < it")
        );
        assert!(has_suspicious_ocr_artifacts("|'m sure it's fine."));
        assert!(has_suspicious_ocr_artifacts("h0w are y0u"));
        assert!(!has_suspicious_ocr_artifacts("On the 1st and 2nd floor, I am ready."));
    }

    #[test]
    fn spatial_filter_strips_inworld_allcaps_props_next_to_dialogue_and_del() {
        let scan = OcrRegion {
            left: 192,
            top: 54,
            width: 1536,
            height: 1015,
        };
        let mixed = vec![
            OcrLineBox {
                text: "SANTC PEF".into(),
                x: 610.0,
                y: 890.0,
                width: 140.0,
                height: 22.0,
            },
            OcrLineBox {
                text: "I am that kind of person!".into(),
                x: 560.0,
                y: 945.0,
                width: 410.0,
                height: 26.0,
            },
        ];
        let kept = select_subtitle_lines(&mixed, &scan, true, None);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "I am that kind of person!");

        let del_only = vec![OcrLineBox {
            text: "DEL".into(),
            x: 720.0,
            y: 860.0,
            width: 65.0,
            height: 22.0,
        }];
        assert!(select_subtitle_lines(&del_only, &scan, true, None).is_empty());
    }

    #[test]
    fn reading_order_sorts_same_row_boxes_left_to_right_despite_subpixel_y_jitter() {
        let scan = OcrRegion {
            left: 192,
            top: 54,
            width: 1536,
            height: 1015,
        };
        let split_row = vec![
            OcrLineBox {
                text: "plants.".into(),
                x: 820.0,
                y: 949.6,
                width: 110.0,
                height: 24.0,
            },
            OcrLineBox {
                text: "To consume".into(),
                x: 510.0,
                y: 950.4,
                width: 165.0,
                height: 24.0,
            },
            OcrLineBox {
                text: "medicinal".into(),
                x: 685.0,
                y: 951.2,
                width: 125.0,
                height: 24.0,
            },
        ];
        let kept = select_subtitle_lines(&split_row, &scan, true, None);
        let joined = join_ocr_lines(kept);
        assert_eq!(joined, "To consume medicinal plants.");
    }

    #[test]
    fn bright_bg_detector_catches_mixed_half_bright_patch_and_ignores_upper_glare() {
        let w = 200u32;
        let h = 100u32;
        let mut rgba = vec![18u8; (w * h * 4) as usize];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        // Bright white shirt above bottom zone (y=0..60) must NOT trigger bright-subtitle mode
        for y in 0..60 {
            for x in 40..160 {
                let d = ((y * w + x) * 4) as usize;
                rgba[d] = 220;
                rgba[d + 1] = 220;
                rgba[d + 2] = 220;
            }
        }
        assert!(!strip_has_bright_background(&rgba, w, h));

        // Sunbeam crossing just the rightmost quarter of the bottom subtitle zone must trigger it
        for y in 70..96 {
            for x in 135..164 {
                let d = ((y * w + x) * 4) as usize;
                rgba[d] = 200;
                rgba[d + 1] = 200;
                rgba[d + 2] = 200;
            }
        }
        assert!(strip_has_bright_background(&rgba, w, h));
    }

    #[test]
    fn locked_bottom_band_drops_car_plates_and_badges_but_keeps_short_dialogue() {
        let locked_band = OcrRegion {
            left: 154,
            top: 712,
            width: 1612,
            height: 356,
        };
        let props = vec![
            OcrLineBox {
                text: "SA 46EEK572".into(),
                x: 720.0,
                y: 160.0,
                width: 140.0,
                height: 24.0,
            },
            OcrLineBox {
                text: "SAN ANDREAS".into(),
                x: 690.0,
                y: 220.0,
                width: 190.0,
                height: 24.0,
            },
        ];
        assert!(select_subtitle_lines(&props, &locked_band, true, None).is_empty());

        let dialogue = vec![OcrLineBox {
            text: "Watch out!".into(),
            x: 740.0,
            y: 280.0,
            width: 160.0,
            height: 26.0,
        }];
        let kept = select_subtitle_lines(&dialogue, &locked_band, true, None);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "Watch out!");
    }
}
