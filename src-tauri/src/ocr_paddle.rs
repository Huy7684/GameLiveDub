use crate::ocr::OcrLineBox;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaddleScript {
    English,
    Latin,
    Cjk,
    Korean,
}

pub fn script_for_lang(source_lang: &str) -> Option<PaddleScript> {
    match source_lang.trim() {
        "en" => Some(PaddleScript::English),
        "ja" | "zh-CN" | "zh-TW" | "auto" | "" => Some(PaddleScript::Cjk),
        "ko" => Some(PaddleScript::Korean),
        "vi" | "fr" | "de" | "es" | "pt" | "it" | "id" | "pl" | "tr" | "nl" => {
            Some(PaddleScript::Latin)
        }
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
    use pure_onnx_ocr::{OcrEngine, OcrEngineBuilder, RecCropMode};
    use std::sync::{Arc, OnceLock};

    static DET_ONNX: &[u8] = include_bytes!("../models/ppocrv6_tiny_det.onnx");
    static DET_YML: &str = include_str!("../models/ppocrv6_tiny_det.yml");

    static REC_EN_ONNX: &[u8] = include_bytes!("../models/ppocrv5_rec_en.onnx");
    static REC_EN_YML: &str = include_str!("../models/ppocrv5_rec_en.yml");

    static REC_CJK_ONNX: &[u8] = include_bytes!("../models/ppocrv5_rec_cjk.onnx");
    static REC_CJK_YML: &str = include_str!("../models/ppocrv5_rec_cjk.yml");

    static REC_LATIN_ONNX: &[u8] = include_bytes!("../models/ppocrv5_rec_latin.onnx");
    static REC_LATIN_YML: &str = include_str!("../models/ppocrv5_rec_latin.yml");

    static REC_KOREAN_ONNX: &[u8] = include_bytes!("../models/ppocrv5_rec_korean.onnx");
    static REC_KOREAN_YML: &str = include_str!("../models/ppocrv5_rec_korean.yml");

    static ENGINE_EN: OnceLock<Result<Arc<OcrEngine>, String>> = OnceLock::new();
    static ENGINE_CJK: OnceLock<Result<Arc<OcrEngine>, String>> = OnceLock::new();
    static ENGINE_LATIN: OnceLock<Result<Arc<OcrEngine>, String>> = OnceLock::new();
    static ENGINE_KO: OnceLock<Result<Arc<OcrEngine>, String>> = OnceLock::new();

    fn build_engine(script: PaddleScript) -> Result<Arc<OcrEngine>, String> {
        let (rec_bytes, rec_yml) = match script {
            PaddleScript::English => (REC_EN_ONNX, REC_EN_YML),
            PaddleScript::Cjk => (REC_CJK_ONNX, REC_CJK_YML),
            PaddleScript::Latin => (REC_LATIN_ONNX, REC_LATIN_YML),
            PaddleScript::Korean => (REC_KOREAN_ONNX, REC_KOREAN_YML),
        };

        let engine = OcrEngineBuilder::new()
            .det_model_bytes(DET_ONNX.to_vec())
            .det_config_yaml(DET_YML)
            .rec_model_bytes(rec_bytes.to_vec())
            .rec_config_yaml(rec_yml)
            .det_postprocess_from_model_config(true)
            .det_limit_side_len(960)
            .det_threshold(0.20)
            .det_box_threshold(0.38)
            .rec_crop_mode(RecCropMode::AxisAligned)
            .inference_threads(
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(8)
                    .clamp(4, 16),
            )
            .build()
            .map_err(|e| format!("PP-OCR init error: {e}"))?;

        Ok(Arc::new(engine))
    }

    fn get_or_build_engine(script: PaddleScript) -> Result<Arc<OcrEngine>, String> {
        let slot = match script {
            PaddleScript::English => &ENGINE_EN,
            PaddleScript::Cjk => &ENGINE_CJK,
            PaddleScript::Latin => &ENGINE_LATIN,
            PaddleScript::Korean => &ENGINE_KO,
        };
        slot.get_or_init(|| build_engine(script)).clone()
    }

    pub fn prewarm(script: PaddleScript) {
        if let Ok(engine) = get_or_build_engine(script) {
            let _ = engine.warmup(960, 180);
        }
    }

    pub fn detect_lines(
        rgba: &[u8],
        width: u32,
        height: u32,
        script: PaddleScript,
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

        let engine = get_or_build_engine(script)?;
        let results = engine
            .run_from_image(&dyn_img)
            .map_err(|e| format!("PP-OCR inference error: {e}"))?;

        let mut out = Vec::with_capacity(results.len());
        for res in results {
            let trimmed = res.text.trim();
            if trimmed.is_empty() || res.confidence < 0.32 {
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
        Err("Embedded PP-OCR models are not present in this build".into())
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
        .ok_or_else(|| format!("PP-OCR does not cover source_lang={source_lang}"))?;
    imp::detect_lines(rgba, width, height, script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_routing_matches_languages() {
        assert_eq!(script_for_lang("en"), Some(PaddleScript::English));
        assert_eq!(script_for_lang("ja"), Some(PaddleScript::Cjk));
        assert_eq!(script_for_lang("vi"), Some(PaddleScript::Latin));
        assert_eq!(script_for_lang("ko"), Some(PaddleScript::Korean));
        assert_eq!(script_for_lang("ru"), None);
    }
}
