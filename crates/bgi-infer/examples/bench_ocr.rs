use std::path::PathBuf;
use std::time::Instant;

use bgi_infer::paddle_ocr::{OcrBackend, PaddleOcrEngine, PaddleOcrPaths};
use opencv::imgcodecs::{IMREAD_COLOR, imread};
use opencv::prelude::MatTraitConst;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let iters: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);

    let img_path = if let Some(p) = args.get(1).filter(|s| !s.is_empty()) {
        PathBuf::from(p)
    } else {
        first_png_in("log/failed").unwrap_or_else(|| {
            eprintln!("未找到测试截图，请传入图片路径: cargo run --release -p bgi-infer --features paddle-ocr --example bench_ocr -- <img.png> [iters]");
            std::process::exit(1);
        })
    };

    let bgr = imread(img_path.to_str().expect("invalid UTF-8 path"), IMREAD_COLOR)
        .expect("读取测试截图失败");
    assert!(!bgr.empty(), "图片为空: {}", img_path.display());
    println!(
        "测试图片: {} ({}x{}), OpenCV: {}, 迭代次数: {iters}",
        img_path.display(),
        bgr.cols(),
        bgr.rows(),
        opencv::core::get_version_string().unwrap_or_default()
    );

    let ort_dll = std::env::var_os("BGI_ORT_DLL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("vendor/ort/onnxruntime.dll"));
    println!("ORT DLL: {}", ort_dll.display());
    let ort_dll_opt = ort_dll.exists().then_some(ort_dll);
    let paddle_root = PathBuf::from("assets/Model/PaddleOCR");

    let variants = [
        (
            "PP-OCRv6_tiny",
            paddle_root.join(r"Det\V6\PP-OCRv6_tiny_det_infer\slim.onnx"),
            paddle_root.join(r"Rec\V6\PP-OCRv6_tiny_rec_infer\slim.onnx"),
            paddle_root.join(r"Rec\V6\PP-OCRv6_tiny_rec_infer\inference.yml"),
        ),
        (
            "PP-OCRv6_small",
            paddle_root.join(r"Det\V6\PP-OCRv6_small_det_infer\slim.onnx"),
            paddle_root.join(r"Rec\V6\PP-OCRv6_small_rec_infer\slim.onnx"),
            paddle_root.join(r"Rec\V6\PP-OCRv6_small_rec_infer\inference.yml"),
        ),
        (
            "PP-OCRv5_mobile",
            paddle_root.join(r"Det\V5\PP-OCRv5_mobile_det_infer\slim.onnx"),
            paddle_root.join(r"Rec\V5\PP-OCRv5_mobile_rec_infer\slim.onnx"),
            paddle_root.join(r"Rec\V5\PP-OCRv5_mobile_rec_infer\inference.yml"),
        ),
        (
            "PP-OCRv4_mobile",
            paddle_root.join(r"Det\V4\PP-OCRv4_mobile_det_infer\slim.onnx"),
            paddle_root.join(r"Rec\V4\PP-OCRv4_mobile_rec_infer\slim.onnx"),
            paddle_root.join(r"Rec\V4\PP-OCRv4_mobile_rec_infer\inference.yml"),
        ),
    ];

    for (name, det, rec, yml) in variants {
        if !(det.exists() && rec.exists() && yml.exists()) {
            println!("\n[{name}] 跳过（模型文件缺失）");
            continue;
        }
        for backend in [OcrBackend::Ort, OcrBackend::OpenCvDnn] {
            let paths = PaddleOcrPaths {
                ort_dll_path: ort_dll_opt.clone(),
                det_model_path: det.clone(),
                rec_model_path: rec.clone(),
                rec_yml_path: yml.clone(),
            };
            let mut engine = PaddleOcrEngine::new(paths);
            engine.set_backend(backend);

            let t_load = Instant::now();
            if let Err(e) = engine.ensure_loaded() {
                println!("\n[{name}] ({}) 加载失败: {e}", backend.as_config_str());
                continue;
            }
            let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

            // Warmup
            let warm = match engine.recognize_bgr_mat(&bgr) {
                Ok(w) => w,
                Err(e) => {
                    println!("\n[{name}] ({}) 推理失败: {e}", backend.as_config_str());
                    continue;
                }
            };

            let mut times = Vec::with_capacity(iters);
            for _ in 0..iters {
                let t = Instant::now();
                let _ = engine.recognize_bgr_mat(&bgr).expect("OCR 失败");
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            times.sort_by(|a, b| a.total_cmp(b));
            let mean = times.iter().sum::<f64>() / times.len() as f64;
            let min = times[0];
            let p50 = times[times.len() / 2];
            let p95 = times[((times.len() as f64 * 0.95).ceil() as usize)
                .saturating_sub(1)
                .min(times.len() - 1)];
            let max = *times.last().unwrap();

            let preview: Vec<String> = warm
                .regions
                .iter()
                .take(5)
                .map(|r| format!("{}({:.2})", r.text, r.score))
                .collect();
            println!("\n[{name}] ({})", backend.as_config_str());
            println!("  冷加载: {load_ms:.1} ms");
            println!(
                "  耗时:   mean={mean:.1} ms  p50={p50:.1} ms  p95={p95:.1} ms  min={min:.1} ms  max={max:.1} ms"
            );
            println!("  识别数: {} 条  前5: {:?}", warm.regions.len(), preview);
        }
    }
}

fn first_png_in(dir: &str) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("png"))
        .collect();
    entries.sort();
    entries.pop()
}
