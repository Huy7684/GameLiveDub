fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_embedded_ppocr)");
    println!("cargo::rerun-if-changed=models");

    let models_dir = std::path::Path::new("models");
    let required = [
        "ppocrv6_small_det.onnx",
        "ppocrv6_small_det.yml",
        "ppocrv6_small_rec.onnx",
        "ppocrv6_small_rec.yml",
        "ppocrv6_tiny_det.onnx",
        "ppocrv6_tiny_det.yml",
        "ppocrv6_tiny_rec.onnx",
        "ppocrv6_tiny_rec.yml",
    ];
    if required.iter().all(|f| models_dir.join(f).is_file()) {
        println!("cargo::rustc-cfg=has_embedded_ppocr");
    }

    tauri_build::build()
}
