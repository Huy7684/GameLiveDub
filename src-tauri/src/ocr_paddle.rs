use crate::ocr::OcrLineBox;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaddleScript {
    Unified50,
}

pub fn script_for_lang(source_lang: &str) -> Option<PaddleScript> {
    match source_lang.trim() {
        "en" | "ja" | "zh-CN" | "zh-TW" | "ko" | "ru" | "vi" | "fr" | "de" | "es" | "pt"
        | "it" | "id" | "pl" | "tr" | "nl" | "auto" | "" => Some(PaddleScript::Unified50),
        _ => None,
    }
}

pub fn is_available_for_lang(source_lang: &str) -> bool {
    cfg!(has_embedded_ppocr) && script_for_lang(source_lang).is_some()
}

#[cfg(has_embedded_ppocr)]
mod imp {
    use super::{OcrLineBox, PaddleScript};
    use image::{DynamicImage, RgbImage};
    use parking_lot::Mutex;
    use pure_onnx_ocr::{OcrEngine, OcrEngineBuilder, RecCropMode};
    use std::sync::{Arc, OnceLock};

    static DET_ONNX: &[u8] = include_bytes!("../models/ppocrv6_small_det.onnx");
    static DET_YML: &str = include_str!("../models/ppocrv6_small_det.yml");

    static REC_ONNX: &[u8] = include_bytes!("../models/ppocrv6_small_rec.onnx");
    static REC_YML: &str = include_str!("../models/ppocrv6_small_rec.yml");

    static ENGINE: OnceLock<Mutex<Option<Arc<OcrEngine>>>> = OnceLock::new();

    fn get_or_build_engine() -> Result<Arc<OcrEngine>, String> {
        let cell = ENGINE.get_or_init(|| Mutex::new(None));
        if let Some(existing) = cell.lock().as_ref().cloned() {
            return Ok(existing);
        }

        let engine = OcrEngineBuilder::new()
            .det_model_bytes(DET_ONNX.to_vec())
            .det_config_yaml(DET_YML)
            .rec_model_bytes(REC_ONNX.to_vec())
            .rec_config_yaml(REC_YML)
            .det_postprocess_from_model_config(true)
            .det_limit_side_len(480)
            .det_threshold(0.22)
            .det_box_threshold(0.42)
            .rec_crop_mode(RecCropMode::AxisAligned)
            .inference_threads(
                std::thread::available_parallelism()
                    .map(|n| (n.get() / 2).max(2))
                    .unwrap_or(2)
                    .clamp(2, 4),
            )
            .build()
            .map_err(|e| format!("PP-OCRv6 Small init error: {e}"))?;

        let arc = Arc::new(engine);
        let mut guard = cell.lock();
        if let Some(existing) = guard.as_ref().cloned() {
            return Ok(existing);
        }
        *guard = Some(arc.clone());
        Ok(arc)
    }

    pub fn prewarm(_script: PaddleScript) {
        if let Ok(engine) = get_or_build_engine() {
            let _ = engine.warmup(1280, 260);
        }
    }

    pub fn detect_lines(
        rgba: &[u8],
        width: u32,
        height: u32,
        _script: PaddleScript,
    ) -> Result<Vec<OcrLineBox>, String> {
        if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
            return Ok(Vec::new());
        }
        let pixel_count = (width as usize) * (height as usize);
        let mut rgb = vec![0u8; pixel_count * 3];
        for (dst, px) in rgb
            .chunks_exact_mut(3)
            .zip(rgba[..pixel_count * 4].chunks_exact(4))
        {
            dst[0] = px[0];
            dst[1] = px[1];
            dst[2] = px[2];
        }
        let rgb_img = RgbImage::from_raw(width, height, rgb)
            .ok_or_else(|| "Invalid RGB frame buffer".to_string())?;
        let dyn_img = DynamicImage::ImageRgb8(rgb_img);

        let engine = get_or_build_engine()?;
        let results = engine
            .run_from_image(&dyn_img)
            .map_err(|e| format!("PP-OCRv6 Small inference error: {e}"))?;

        let mut out = Vec::with_capacity(results.len());
        for res in results {
            let trimmed = res.text.trim();
            if trimmed.is_empty() || res.confidence < 0.35 {
                continue;
            }
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for pt in res.bounding_box.exterior().points() {
                min_x = min_x.min(pt.x());
                min_y = min_y.min(pt.y());
                max_x = max_x.max(pt.x());
                max_y = max_y.max(pt.y());
            }
            if !min_x.is_finite() || !min_y.is_finite() {
                continue;
            }
            out.push(OcrLineBox {
                text: trimmed.to_string(),
                x: min_x.max(0.0) as f32,
                y: min_y.max(0.0) as f32,
                width: (max_x - min_x).max(0.0) as f32,
                height: (max_y - min_y).max(0.0) as f32,
            });
        }
        Ok(out)
    }
}

#[cfg(not(has_embedded_ppocr))]
mod imp {
    use super::{OcrLineBox, PaddleScript};

    pub fn prewarm(_script: PaddleScript) {}

    pub fn detect_lines(
        _rgba: &[u8],
        _width: u32,
        _height: u32,
        _script: PaddleScript,
    ) -> Result<Vec<OcrLineBox>, String> {
        Err("PP-OCRv6 Small models are not embedded in this build".into())
    }
}

pub fn prewarm_for_lang(source_lang: &str) {
    if cfg!(has_embedded_ppocr) {
        if let Some(script) = script_for_lang(source_lang) {
            imp::prewarm(script);
        }
    }
}

pub fn recognize_lines(
    rgba: &[u8],
    width: u32,
    height: u32,
    source_lang: &str,
) -> Result<Vec<OcrLineBox>, String> {
    let script = script_for_lang(source_lang)
        .ok_or_else(|| format!("PP-OCRv6 Small does not cover source_lang={source_lang}"))?;
    imp::detect_lines(rgba, width, height, script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_routing_matches_languages() {
        for lang in ["en", "ja", "vi", "ko", "ru", "zh-CN", "auto"] {
            assert_eq!(script_for_lang(lang), Some(PaddleScript::Unified50));
        }
        assert_eq!(script_for_lang("unknown_xx"), None);
    }
}
