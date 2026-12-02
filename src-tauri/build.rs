fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_embedded_ppocr)");
    println!("cargo::rustc-check-cfg=cfg(has_embedded_vi_tts)");
    println!("cargo::rerun-if-changed=models");

    let models_dir = std::path::Path::new("models");
    let required = [
        "ppocrv6_tiny_det.onnx",
        "ppocrv6_tiny_det.yml",
        "ppocrv5_rec_en.onnx",
        "ppocrv5_rec_en.yml",
        "ppocrv5_rec_cjk.onnx",
        "ppocrv5_rec_cjk.yml",
        "ppocrv5_rec_latin.onnx",
        "ppocrv5_rec_latin.yml",
        "ppocrv5_rec_korean.onnx",
        "ppocrv5_rec_korean.yml",
    ];
    if required.iter().all(|f| models_dir.join(f).is_file()) {
        println!("cargo::rustc-cfg=has_embedded_ppocr");
    }
    if models_dir.join("mms_tts_vie.onnx").is_file() {
        println!("cargo::rustc-cfg=has_embedded_vi_tts");
    }

    tauri_build::build()
}
