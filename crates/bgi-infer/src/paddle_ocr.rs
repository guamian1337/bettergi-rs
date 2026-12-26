use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};


use bgi_cv::matchers::extract_roi_bgr_from_bytes;
use opencv::core::{
    self, BORDER_CONSTANT, BORDER_REPLICATE, CMP_GT, CV_8UC1, Mat, MatTraitConst,
    MatTraitConstManual, Point, Point2f, Rect, RotatedRect, Scalar, Size, Vector,
};
use opencv::imgproc::{self, CHAIN_APPROX_SIMPLE, INTER_CUBIC, INTER_LINEAR, RETR_LIST, fill_poly};
use opencv::prelude::MatExprTraitConst;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;

use crate::{InferError, OcrRegion, OcrResult};

static ORT_ENV: OnceLock<Arc<Environment>> = OnceLock::new();

/// A rectangle in normalized frame coordinates, clamped to `[0..1]` during recognition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizedRoi {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

#[derive(Debug, Clone)]
pub struct PaddleOcrPaths {
    pub ort_dll_path: Option<PathBuf>,
    pub det_model_path: PathBuf,
    pub rec_model_path: PathBuf,
    pub rec_yml_path: PathBuf,
}

impl PaddleOcrPaths {
    /// Resolves required PP-OCRv6 tiny files under an `Assets/Model/PaddleOCR` folder.
    /// Does not silently fall back to V6 small, V5, or V4 when tiny is missing.
    pub fn from_model_root(
        paddle_dir: impl AsRef<Path>,
        ort_dll_path: Option<PathBuf>,
    ) -> Option<Self> {
        let root = paddle_dir.as_ref();
        let det = root.join(r"Det\V6\PP-OCRv6_tiny_det_infer\slim.onnx");
        let rec = root.join(r"Rec\V6\PP-OCRv6_tiny_rec_infer\slim.onnx");
        let yml = root.join(r"Rec\V6\PP-OCRv6_tiny_rec_infer\inference.yml");

        if det.exists() && rec.exists() && yml.exists() {
            tracing::info!(
                target: "bgi::vision",
                det = %det.display(),
                rec = %rec.display(),
                dict = %yml.display(),
                "selected PaddleOCR model"
            );
            return Some(Self {
                ort_dll_path,
                det_model_path: det,
                rec_model_path: rec,
                rec_yml_path: yml,
            });
        }
        None
    }
}

pub(crate) fn find_ort_dll(preferred: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = preferred
        && p.exists()
    {
        return Some(p.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let beside = dir.join("onnxruntime.dll");
        if beside.exists() {
            return Some(beside);
        }
        for ancestor in dir.ancestors().take(4) {
            let vendored = ancestor.join("vendor").join("ort").join("onnxruntime.dll");
            if vendored.exists() {
                return Some(vendored);
            }
        }
    }
    #[cfg(test)]
    {
        let manifest_vendor = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("vendor")
            .join("ort")
            .join("onnxruntime.dll");
        if manifest_vendor.exists() {
            return Some(manifest_vendor);
        }
    }
    None
}

pub(crate) fn get_or_init_ort_env(
    preferred_dll: Option<&Path>,
) -> Result<Arc<Environment>, InferError> {
    if let Some(env) = ORT_ENV.get() {
        return Ok(Arc::clone(env));
    }
    let dll = find_ort_dll(preferred_dll).ok_or_else(|| {
        InferError::Unavailable(
            "未找到 onnxruntime.dll，请先运行 scripts/setup_native_deps.ps1".into(),
        )
    })?;
    let env = ort::init_from(&dll)
        .map_err(|e| InferError::Unavailable(format!("加载 {dll:?} 失败: {e}")))?
        .with_name("bgi-infer")
        .build()
        .map_err(|e| InferError::Unavailable(format!("初始化 ORT Environment 失败: {e}")))?;
    tracing::info!(
        target: "bgi::vision",
        dll = %dll.display(),
        "loaded ONNX Runtime DLL"
    );
    Ok(Arc::clone(ORT_ENV.get_or_init(|| Arc::new(env))))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CpuSessionProfile {
    /// Fixed-shape models (YOLO, combat classifier, item icons): keep CPU arena & mem pattern enabled.
    StaticShape,
    /// Variable-shape models (PaddleOCR Det/Rec): disable CPU arena & mem pattern to cap RSS growth.
    DynamicShape,
}

pub(crate) fn build_cpu_session(
    env: &Arc<Environment>,
    path: &Path,
    intra_threads: usize,
) -> Result<Session, ort::Error> {
    build_cpu_session_with_profile(env, path, intra_threads, CpuSessionProfile::StaticShape)
}

pub(crate) fn build_cpu_session_with_profile(
    env: &Arc<Environment>,
    path: &Path,
    intra_threads: usize,
    profile: CpuSessionProfile,
) -> Result<Session, ort::Error> {
    Session::builder(env).and_then(|b| {
        let mut b = b
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_intra_threads(intra_threads)?
            .with_inter_threads(1)?
            .with_intra_op_spinning(false)?;
        if matches!(profile, CpuSessionProfile::DynamicShape) {
            b = b
                .with_memory_pattern(false)?
                .with_execution_providers([
                    ort::ep::CPU::default().with_arena_allocator(false).build(),
                ])?;
        }
        b.commit_from_file(path)
    })
}

/// Parses `PostProcess -> character_dict` list from PaddleOCR `inference.yml`.
pub fn parse_character_dict(yml_path: impl AsRef<Path>) -> Result<Vec<String>, InferError> {
    let content = fs::read_to_string(yml_path)?;
    let mut in_post = false;
    let mut in_dict = false;
    let mut dict = Vec::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();
        if indent == 0 {
            in_post = trimmed.starts_with("PostProcess:");
            in_dict = false;
            continue;
        }
        if !in_post {
            continue;
        }
        if !in_dict {
            if trimmed.starts_with("character_dict:") {
                in_dict = true;
            }
            continue;
        }
        if let Some(item) = trimmed.strip_prefix("- ") {
            dict.push(unescape_yaml_scalar(item));
        } else if trimmed == "-" {
            dict.push(String::new());
        } else if !raw_line.trim_start().starts_with('-') {
            break;
        }
    }

    if dict.is_empty() {
        return Err(InferError::Runtime(
            "YAML 中未解析到 PostProcess.character_dict".into(),
        ));
    }
    Ok(dict)
}

fn unescape_yaml_scalar(raw: &str) -> String {
    let s = raw.trim_end_matches('\r');
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return s[1..s.len() - 1].replace("''", "'");
    }
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        return s[1..s.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\");
    }
    s.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrBackend {
    #[default]
    Ort,
    OpenCvDnn,
}

impl OcrBackend {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "opencv" | "opencv_dnn" | "opencv-dnn" | "dnn" => Self::OpenCvDnn,
            _ => Self::Ort,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Ort => "ort",
            Self::OpenCvDnn => "opencv_dnn",
        }
    }
}

struct SendSyncNet(opencv::dnn::Net);
// SAFETY: `SendSyncNet` is only mutated/invoked through `&mut self` on `PaddleOcrEngine`.
unsafe impl Send for SendSyncNet {}
unsafe impl Sync for SendSyncNet {}

enum ModelBackend {
    Ort {
        det: Session,
        det_input_name: String,
        rec: Session,
        rec_input_name: String,
    },
    OpenCvDnn { det: SendSyncNet, rec: SendSyncNet },
}

struct LoadedModels {
    backend: ModelBackend,
    labels: Vec<String>,
    det_nchw_buf: Vec<f32>,
    rec_nchw_buf: Vec<f32>,
}

pub struct PaddleOcrEngine {
    paths: PaddleOcrPaths,
    backend: OcrBackend,
    models: Option<LoadedModels>,
}

impl PaddleOcrEngine {
    pub fn new(paths: PaddleOcrPaths) -> Self {
        Self {
            paths,
            backend: OcrBackend::Ort,
            models: None,
        }
    }

    pub fn set_backend(&mut self, backend: OcrBackend) {
        if self.backend != backend {
            self.backend = backend;
            self.models = None;
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.models.is_some()
    }

    pub fn ensure_loaded(&mut self) -> Result<(), InferError> {
        if self.models.is_some() {
            return Ok(());
        }

        let labels = parse_character_dict(&self.paths.rec_yml_path)?;
        let backend = match self.backend {
            OcrBackend::Ort => {
                let env = get_or_init_ort_env(self.paths.ort_dll_path.as_deref())?;
                let det = build_cpu_session_with_profile(
                    &env,
                    &self.paths.det_model_path,
                    2,
                    CpuSessionProfile::DynamicShape,
                )
                .map_err(|e| InferError::Runtime(format!("加载 Det 模型失败: {e}")))?;
                let det_input_name = det.inputs()[0].name().to_string();
                let rec = build_cpu_session_with_profile(
                    &env,
                    &self.paths.rec_model_path,
                    2,
                    CpuSessionProfile::DynamicShape,
                )
                .map_err(|e| InferError::Runtime(format!("加载 Rec 模型失败: {e}")))?;
                let rec_input_name = rec.inputs()[0].name().to_string();
                ModelBackend::Ort {
                    det,
                    det_input_name,
                    rec,
                    rec_input_name,
                }
            }
            OcrBackend::OpenCvDnn => {
                use opencv::dnn::{
                    DNN_BACKEND_OPENCV, DNN_TARGET_CPU, ENGINE_AUTO, NetTrait, read_net_from_onnx,
                };
                let mut det = read_net_from_onnx(&self.paths.det_model_path, ENGINE_AUTO)
                    .map_err(|e| InferError::Runtime(format!("OpenCV DNN 加载 Det 模型失败: {e}")))?;
                let mut rec = read_net_from_onnx(&self.paths.rec_model_path, ENGINE_AUTO)
                    .map_err(|e| InferError::Runtime(format!("OpenCV DNN 加载 Rec 模型失败: {e}")))?;
                if let Err(e) = det.set_preferable_backend(DNN_BACKEND_OPENCV) {
                    tracing::warn!(target: "bgi::vision", error = %e, "OpenCV DNN Det set_preferable_backend failed");
                }
                if let Err(e) = det.set_preferable_target(DNN_TARGET_CPU) {
                    tracing::warn!(target: "bgi::vision", error = %e, "OpenCV DNN Det set_preferable_target failed");
                }
                if let Err(e) = rec.set_preferable_backend(DNN_BACKEND_OPENCV) {
                    tracing::warn!(target: "bgi::vision", error = %e, "OpenCV DNN Rec set_preferable_backend failed");
                }
                if let Err(e) = rec.set_preferable_target(DNN_TARGET_CPU) {
                    tracing::warn!(target: "bgi::vision", error = %e, "OpenCV DNN Rec set_preferable_target failed");
                }
                ModelBackend::OpenCvDnn {
                    det: SendSyncNet(det),
                    rec: SendSyncNet(rec),
                }
            }
        };

        self.models = Some(LoadedModels {
            backend,
            labels,
            det_nchw_buf: Vec::new(),
            rec_nchw_buf: Vec::new(),
        });
        Ok(())
    }

    pub fn unload_now(&mut self) {
        self.models = None;
    }

    /// Recognizes an already-cropped BGR or grayscale image without running detection.
    pub fn recognize_cropped_bgr_mat(&mut self, bgr: &Mat) -> Result<OcrResult, InferError> {
        let span = tracing::debug_span!(
            target: "bgi::vision",
            "infer.paddle_ocr_cropped",
            model = "paddle_ocr_rec",
            kind = "ocr",
            backend = self.backend.as_config_str(),
            width = bgr.cols().max(0) as u32,
            height = bgr.rows().max(0) as u32,
            rec_ms = tracing::field::Empty,
            hits = tracing::field::Empty,
            confidence = tracing::field::Empty,
            text = tracing::field::Empty,
            ok = tracing::field::Empty,
            error = tracing::field::Empty
        );
        let _guard = span.enter();
        if let Err(e) = self.ensure_loaded() {
            span.record("ok", false);
            span.record("error", tracing::field::display(&e));
            return Err(e);
        }
        let loaded = self.models.as_mut().unwrap();
        let rec_started = std::time::Instant::now();
        let (text, score) = match run_rec(&mut loaded.backend, bgr, &loaded.labels, &mut loaded.rec_nchw_buf) {
            Ok(v) => v,
            Err(e) => {
                span.record("rec_ms", rec_started.elapsed().as_secs_f64() * 1000.0);
                span.record("ok", false);
                span.record("error", tracing::field::display(&e));
                return Err(e);
            }
        };
        span.record("rec_ms", rec_started.elapsed().as_secs_f64() * 1000.0);
        span.record("ok", true);
        if text.is_empty() || !score.is_finite() {
            span.record("hits", 0_u64);
            return Ok(OcrResult::default());
        }
        span.record("hits", 1_u64);
        span.record("confidence", score as f64);
        let preview: String = text.chars().take(120).collect();
        span.record("text", preview.as_str());
        Ok(OcrResult {
            text: text.clone(),
            regions: vec![crate::OcrRegion {
                text,
                score,
                x: 0.0,
                y: 0.0,
                width: bgr.cols().max(0) as f32,
                height: bgr.rows().max(0) as f32,
            }],
        })
    }

    pub fn recognize_bgr_mat(&mut self, bgr: &Mat) -> Result<OcrResult, InferError> {
        let span = tracing::debug_span!(
            target: "bgi::vision",
            "infer.paddle_ocr",
            model = "paddle_ocr",
            kind = "ocr",
            backend = self.backend.as_config_str(),
            width = bgr.cols().max(0) as u32,
            height = bgr.rows().max(0) as u32,
            det_ms = tracing::field::Empty,
            rec_ms = tracing::field::Empty,
            box_count = tracing::field::Empty,
            hits = tracing::field::Empty,
            confidence = tracing::field::Empty,
            text = tracing::field::Empty,
            ok = tracing::field::Empty,
            error = tracing::field::Empty
        );
        let _guard = span.enter();
        if let Err(e) = self.ensure_loaded() {
            span.record("ok", false);
            span.record("error", tracing::field::display(&e));
            return Err(e);
        }
        let loaded = self.models.as_mut().unwrap();
        let det_started = std::time::Instant::now();
        let boxes = match run_det(&mut loaded.backend, bgr, &mut loaded.det_nchw_buf) {
            Ok(b) => b,
            Err(e) => {
                span.record("det_ms", det_started.elapsed().as_secs_f64() * 1000.0);
                span.record("ok", false);
                span.record("error", tracing::field::display(&e));
                return Err(e);
            }
        };
        span.record("det_ms", det_started.elapsed().as_secs_f64() * 1000.0);
        span.record("box_count", boxes.len() as u64);
        if boxes.is_empty() {
            span.record("ok", true);
            span.record("hits", 0_u64);
            return Ok(OcrResult::default());
        }

        let rec_started = std::time::Instant::now();
        let mut regions = Vec::with_capacity(boxes.len());
        let mut texts = Vec::with_capacity(boxes.len());
        let rec_res = (|| -> Result<(), InferError> {
            for b in boxes {
                let crop = get_rotate_crop_image(bgr, &b.points)?;
                let (text, score) =
                    run_rec(&mut loaded.backend, &crop, &loaded.labels, &mut loaded.rec_nchw_buf)?;
                if score >= 0.5 && !text.is_empty() {
                    let rr = opencv::geometry::min_area_rect(&Vector::<Point2f>::from_slice(&b.points))
                        .map_err(|e| InferError::Runtime(e.message))?;
                    let br = rr
                        .bounding_rect()
                        .map_err(|e| InferError::Runtime(e.message))?;
                    texts.push(text.clone());
                    regions.push(OcrRegion {
                        text,
                        score,
                        x: br.x as f32,
                        y: br.y as f32,
                        width: br.width as f32,
                        height: br.height as f32,
                    });
                }
            }
            Ok(())
        })();
        span.record("rec_ms", rec_started.elapsed().as_secs_f64() * 1000.0);
        if let Err(e) = rec_res {
            span.record("ok", false);
            span.record("error", tracing::field::display(&e));
            return Err(e);
        }

        let joined = texts.join("\n");
        span.record("ok", true);
        span.record("hits", regions.len() as u64);
        if let Some(best) = regions
            .iter()
            .max_by(|a, b| a.score.total_cmp(&b.score))
        {
            span.record("confidence", best.score as f64);
        }
        if !joined.is_empty() {
            let preview: String = joined.chars().take(120).collect();
            span.record("text", preview.as_str());
        }
        Ok(OcrResult {
            text: joined,
            regions,
        })
    }

    /// Runs OCR inside a normalized `[0..1]` rectangle and returns
    /// `(origin_x, origin_y, OcrResult)` in full-frame coordinates.
    pub fn recognize_frame_roi(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        roi: NormalizedRoi,
    ) -> Result<(i32, i32, OcrResult), InferError> {
        let iw = (width as i32).max(1);
        let ih = (height as i32).max(1);
        let x0 = ((roi.x0.clamp(0.0, 1.0) * iw as f32).floor() as i32).clamp(0, iw - 1);
        let y0 = ((roi.y0.clamp(0.0, 1.0) * ih as f32).floor() as i32).clamp(0, ih - 1);
        let x1 = ((roi.x1.clamp(0.0, 1.0) * iw as f32).ceil() as i32).clamp(x0 + 1, iw);
        let y1 = ((roi.y1.clamp(0.0, 1.0) * ih as f32).ceil() as i32).clamp(y0 + 1, ih);

        let contiguous = extract_roi_bgr_from_bytes(
            bytes,
            width,
            height,
            is_bgr24,
            Rect::new(x0, y0, x1 - x0, y1 - y0),
        )?;
        let res = self.recognize_bgr_mat(&contiguous)?;
        Ok((x0, y0, res))
    }
}

struct DetBox {
    points: [Point2f; 4],
}

fn det_resize_for_test(src: &Mat, limit_side_len: i32) -> Result<Mat, InferError> {
    let padded = if src.cols() + src.rows() < 64 {
        let nw = src.cols().max(32);
        let nh = src.rows().max(32);
        let mut canvas = Mat::zeros(nh, nw, src.typ())
            .map_err(|e| InferError::Runtime(e.message))?
            .to_mat()
            .map_err(|e| InferError::Runtime(e.message))?;
        let mut roi = Mat::roi_mut(
            &mut canvas,
            opencv::core::Rect::new(0, 0, src.cols(), src.rows()),
        )
        .map_err(|e| InferError::Runtime(e.message))?;
        src.copy_to(&mut roi)
            .map_err(|e| InferError::Runtime(e.message))?;
        canvas
    } else {
        src.try_clone()
            .map_err(|e| InferError::Runtime(e.message))?
    };

    let w = padded.cols();
    let h = padded.rows();
    let max_side = w.max(h);
    let ratio = if max_side > limit_side_len {
        (limit_side_len as f64) / (max_side as f64)
    } else {
        1.0
    };

    let mut rh = ((h as f64) * ratio).round() as i32;
    let mut rw = ((w as f64) * ratio).round() as i32;
    rh = (((rh as f64) / 32.0).round() as i32 * 32).max(32);
    rw = (((rw as f64) / 32.0).round() as i32 * 32).max(32);

    if rw == w && rh == h {
        return Ok(padded);
    }
    let mut out = Mat::default();
    imgproc::resize(&padded, &mut out, Size::new(rw, rh), 0.0, 0.0, INTER_LINEAR)
        .map_err(|e| InferError::Runtime(e.message))?;
    drop(padded);
    Ok(out)
}

fn mat_to_nchw_norm_into(
    image: &Mat,
    mean: [f32; 3],
    std: [f32; 3],
    scale: f32,
    out: &mut Vec<f32>,
) -> Result<(), InferError> {
    let h = image.rows() as usize;
    let w = image.cols() as usize;
    let channels = image.channels() as usize;
    if channels != 1 && channels != 3 {
        return Err(InferError::Runtime(format!(
            "OCR 输入必须为单通道或三通道图像，实际通道数 {channels}"
        )));
    }
    let plane = h * w;
    let needed = 3 * plane;
    if out.len() != needed {
        out.resize(needed, 0.0f32);
    }
    let bytes = image
        .data_bytes()
        .map_err(|e| InferError::Runtime(e.message))?;

    let mul = [scale / std[0], scale / std[1], scale / std[2]];
    let add = [-mean[0] / std[0], -mean[1] / std[1], -mean[2] / std[2]];
    if channels == 3 {
        for idx in 0..plane {
            let base = idx * 3;
            out[idx] = bytes[base] as f32 * mul[0] + add[0];
            out[plane + idx] = bytes[base + 1] as f32 * mul[1] + add[1];
            out[2 * plane + idx] = bytes[base + 2] as f32 * mul[2] + add[2];
        }
    } else {
        for idx in 0..plane {
            let v = bytes[idx] as f32;
            out[idx] = v * mul[0] + add[0];
            out[plane + idx] = v * mul[1] + add[1];
            out[2 * plane + idx] = v * mul[2] + add[2];
        }
    }
    Ok(())
}

fn run_opencv_dnn_nchw(
    net: &mut opencv::dnn::Net,
    nchw: &[f32],
    h: i32,
    w: i32,
) -> Result<(Vec<usize>, Vec<f32>), InferError> {
    use opencv::dnn::NetTrait;
    use opencv::prelude::MatTraitManual;
    let dims = [1i32, 3, h, w];
    let mut blob = Mat::new_nd_with_default(&dims, core::CV_32F, Scalar::default())
        .map_err(|e| InferError::Runtime(format!("构造 DNN Blob 失败: {e}")))?;
    let dst = blob
        .data_bytes_mut()
        .map_err(|e| InferError::Runtime(format!("读取 DNN Blob 缓冲失败: {e}")))?;
    let src_bytes = unsafe {
        std::slice::from_raw_parts(nchw.as_ptr() as *const u8, std::mem::size_of_val(nchw))
    };
    if dst.len() != src_bytes.len() {
        return Err(InferError::Runtime(format!(
            "DNN Blob 字节数不匹配: dst={} src={}",
            dst.len(),
            src_bytes.len()
        )));
    }
    dst.copy_from_slice(src_bytes);
    net.set_input(&blob, "", 1.0, Scalar::default())
        .map_err(|e| InferError::Runtime(format!("OpenCV DNN set_input 失败: {e}")))?;
    let out = net
        .forward_single("")
        .map_err(|e| InferError::Runtime(format!("OpenCV DNN 推理失败: {e}")))?;
    let out = if out.is_continuous() {
        out
    } else {
        out.try_clone()
            .map_err(|e| InferError::Runtime(format!("OpenCV DNN 输出连续化失败: {e}")))?
    };
    let size = out.mat_size();
    let shape: Vec<usize> = size.iter().map(|&d| d.max(0) as usize).collect();
    let total: usize = shape.iter().product();
    if out.typ() != core::CV_32F {
        return Err(InferError::Runtime(format!(
            "OpenCV DNN 输出类型异常: {:?} (期望 CV_32F)",
            out.typ()
        )));
    }
    let data = if total == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(out.data() as *const f32, total) }.to_vec()
    };
    Ok((shape, data))
}

/// 取图像四条最外圈边界像素的分通道中位数，作为小图 det 补边的背景色。
/// 相比 `BORDER_REPLICATE`，可避免裁图边缘被星级/边框截断时把噪点拉成竖向条纹干扰 DBNet。
fn median_border_scalar(src: &Mat) -> Result<Scalar, InferError> {
    let w = src.cols();
    let h = src.rows();
    let ch = src.channels();
    if w <= 0 || h <= 0 || (ch != 1 && ch != 3) {
        return Ok(Scalar::default());
    }
    let count = (w as usize) * 2 + (h as usize) * 2;
    let mut b_vals = Vec::with_capacity(count);
    let mut g_vals = Vec::with_capacity(if ch == 3 { count } else { 0 });
    let mut r_vals = Vec::with_capacity(if ch == 3 { count } else { 0 });

    let mut push = |row: i32, col: i32| -> Result<(), InferError> {
        if ch == 1 {
            b_vals.push(*src.at_2d::<u8>(row, col).map_err(|e| InferError::Runtime(e.message))?);
        } else {
            let p = *src
                .at_2d::<opencv::core::Vec3b>(row, col)
                .map_err(|e| InferError::Runtime(e.message))?;
            b_vals.push(p[0]);
            g_vals.push(p[1]);
            r_vals.push(p[2]);
        }
        Ok(())
    };
    for col in 0..w {
        push(0, col)?;
        push(h - 1, col)?;
    }
    for row in 0..h {
        push(row, 0)?;
        push(row, w - 1)?;
    }

    let median = |vals: &mut [u8]| -> f64 {
        let mid = vals.len() / 2;
        *vals.select_nth_unstable(mid).1 as f64
    };
    if ch == 1 {
        Ok(Scalar::all(median(&mut b_vals)))
    } else {
        Ok(Scalar::new(
            median(&mut b_vals),
            median(&mut g_vals),
            median(&mut r_vals),
            0.0,
        ))
    }
}

fn run_det(
    backend: &mut ModelBackend,
    src_bgr: &Mat,
    nchw_buf: &mut Vec<f32>,
) -> Result<Vec<DetBox>, InferError> {
    const SMALL_CROP_PAD: i32 = 32;
    let src_w = src_bgr.cols();
    let src_h = src_bgr.rows();
    let pad = if src_w < 96 || src_h < 64 {
        SMALL_CROP_PAD
    } else {
        0
    };
    let padded_holder;
    let det_src = if pad > 0 {
        let bg = median_border_scalar(src_bgr)?;
        let mut padded = Mat::default();
        core::copy_make_border(
            src_bgr,
            &mut padded,
            pad,
            pad,
            pad,
            pad,
            BORDER_CONSTANT,
            bg,
        )
        .map_err(|e| InferError::Runtime(e.message))?;
        padded_holder = padded;
        &padded_holder
    } else {
        src_bgr
    };
    let det_w = det_src.cols();
    let det_h = det_src.rows();
    let resized = det_resize_for_test(det_src, 960)?;
    let rw = resized.cols();
    let rh = resized.rows();

    mat_to_nchw_norm_into(
        &resized,
        [0.485, 0.456, 0.406],
        [0.229, 0.224, 0.225],
        1.0 / 255.0,
        nchw_buf,
    )?;

    let mut boxes = match backend {
        ModelBackend::Ort {
            det: session,
            det_input_name,
            ..
        } => {
            let input_tensor = TensorRef::from_array_view((
                [1usize, 3, rh as usize, rw as usize],
                nchw_buf.as_slice(),
            ))
            .map_err(|e| InferError::Runtime(format!("Det Tensor 构造失败: {e}")))?;
            let outputs = session
                .run(ort::inputs![det_input_name.as_str() => input_tensor])
                .map_err(|e| InferError::Runtime(format!("Det 推理失败: {e}")))?;
            let (shape, pred_slice) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| InferError::Runtime(format!("读取 Det 输出失败: {e}")))?;
            if shape.len() != 4 || shape[2] <= 0 || pred_slice.is_empty() {
                return Err(InferError::Runtime(format!("Det 输出维度异常: {shape:?}")));
            }
            let out_h = i32::try_from(shape[2])
                .map_err(|_| InferError::Runtime(format!("Det 输出高度溢出: {shape:?}")))?;
            let pred_base =
                Mat::from_slice(pred_slice).map_err(|e| InferError::Runtime(e.message))?;
            let pred = pred_base
                .reshape(1, out_h)
                .map_err(|e| InferError::Runtime(e.message))?
                .clone_pointee();
            db_post_process(&pred, det_w, det_h)?
        }
        ModelBackend::OpenCvDnn { det, .. } => {
            let (shape, data) = run_opencv_dnn_nchw(&mut det.0, nchw_buf.as_slice(), rh, rw)?;
            if shape.len() != 4 || shape[2] == 0 || data.is_empty() {
                return Err(InferError::Runtime(format!("Det 输出维度异常: {shape:?}")));
            }
            let out_h = i32::try_from(shape[2])
                .map_err(|_| InferError::Runtime(format!("Det 输出高度溢出: {shape:?}")))?;
            let pred_base = Mat::from_slice(&data).map_err(|e| InferError::Runtime(e.message))?;
            let pred = pred_base
                .reshape(1, out_h)
                .map_err(|e| InferError::Runtime(e.message))?
                .clone_pointee();
            db_post_process(&pred, det_w, det_h)?
        }
    };
    if pad > 0 {
        let pad_f = pad as f32;
        let max_x = (src_w - 1).max(0) as f32;
        let max_y = (src_h - 1).max(0) as f32;
        for b in &mut boxes {
            for p in &mut b.points {
                p.x = (p.x - pad_f).clamp(0.0, max_x);
                p.y = (p.y - pad_f).clamp(0.0, max_y);
            }
        }
        boxes.retain(|b| {
            dist_2f(b.points[0], b.points[1]) > 3.0 && dist_2f(b.points[0], b.points[3]) > 3.0
        });
    }
    sort_boxes(&mut boxes);
    Ok(boxes)
}

fn db_post_process(pred: &Mat, src_w: i32, src_h: i32) -> Result<Vec<DetBox>, InferError> {
    const BOX_THRESH: f32 = 0.3;
    const BOX_SCORE_THRESH: f32 = 0.6;
    const UNCLIP_RATIO: f32 = 1.5;
    const MIN_SIZE: f32 = 3.0;
    const MAX_CANDIDATES: usize = 1000;

    let mut bitmap = Mat::default();
    core::compare(pred, &Scalar::all(BOX_THRESH as f64), &mut bitmap, CMP_GT)
        .map_err(|e| InferError::Runtime(e.message))?;

    let mut contours = Vector::<Vector<Point>>::new();
    imgproc::find_contours(
        &bitmap,
        &mut contours,
        RETR_LIST,
        CHAIN_APPROX_SIMPLE,
        Point::default(),
    )
    .map_err(|e| InferError::Runtime(e.message))?;

    let pred_w = pred.cols();
    let pred_h = pred.rows();
    let mut out = Vec::new();

    for c_idx in 0..contours.len().min(MAX_CANDIDATES) {
        let contour = contours
            .get(c_idx)
            .map_err(|e| InferError::Runtime(e.message))?;
        let mut pts_f = Vector::<Point2f>::with_capacity(contour.len());
        for p_idx in 0..contour.len() {
            let p = contour
                .get(p_idx)
                .map_err(|e| InferError::Runtime(e.message))?;
            pts_f.push(Point2f::new(p.x as f32, p.y as f32));
        }

        let (mini_box, short_side) = min_box_from_points(&pts_f)?;
        if short_side < MIN_SIZE {
            continue;
        }

        let score = box_score_contour(&contour, pred)?;
        if score < BOX_SCORE_THRESH {
            continue;
        }

        // Unclip rotated box cleanly: inflate width & height by 2 * distance along box axes
        let (area, perim) = box_area_and_perimeter(&mini_box);
        if area <= 0.0 || perim <= 0.0 {
            continue;
        }
        let dist = (area * UNCLIP_RATIO) / perim;
        let inflated = inflate_rect_box(&pts_f, dist)?;
        let (expanded_box, expanded_short) = min_box_from_rect(&inflated);
        if expanded_short < MIN_SIZE + 2.0 {
            continue;
        }

        let mapped = map_to_source(&expanded_box, pred_w, pred_h, src_w, src_h);
        let bw = dist_2f(mapped[0], mapped[1]) as i32;
        let bh = dist_2f(mapped[0], mapped[3]) as i32;
        if bw > MIN_SIZE as i32 && bh > MIN_SIZE as i32 {
            out.push(DetBox { points: mapped });
        }
    }

    Ok(out)
}

fn min_box_from_points(pts: &Vector<Point2f>) -> Result<([Point2f; 4], f32), InferError> {
    let rect = opencv::geometry::min_area_rect(pts).map_err(|e| InferError::Runtime(e.message))?;
    Ok(min_box_from_rect(&rect))
}

fn min_box_from_rect(rect: &RotatedRect) -> ([Point2f; 4], f32) {
    let mut corners = [Point2f::default(); 4];
    if let Err(e) = rect.points(&mut corners) {
        tracing::debug!(target: "bgi::vision", error = %e, "RotatedRect::points failed in OCR min_box_from_rect");
    }
    corners.sort_by(|a, b| a.x.total_cmp(&b.x));

    let (idx1, idx4) = if corners[1].y > corners[0].y {
        (0, 1)
    } else {
        (1, 0)
    };
    let (idx2, idx3) = if corners[3].y > corners[2].y {
        (2, 3)
    } else {
        (3, 2)
    };
    let short = rect.size.width.min(rect.size.height);
    (
        [corners[idx1], corners[idx2], corners[idx3], corners[idx4]],
        short,
    )
}

fn inflate_rect_box(pts: &Vector<Point2f>, distance: f32) -> Result<RotatedRect, InferError> {
    let mut rr = opencv::geometry::min_area_rect(pts).map_err(|e| InferError::Runtime(e.message))?;
    rr.size.width += 2.0 * distance;
    rr.size.height += 2.0 * distance;
    Ok(rr)
}

/// 使用原始检测轮廓多边形计算置信度均值（对应 PaddleOCR `score_mode="slow"`）。
/// 相比用 `minAreaRect` 外接框，避免窄小单字符（如 `"1"`）因外接框包入大量背景 0 值而虚假拉低分数。
fn box_score_contour(contour: &Vector<Point>, pred: &Mat) -> Result<f32, InferError> {
    if contour.is_empty() {
        return Ok(0.0);
    }
    let mut xmin = i32::MAX;
    let mut xmax = i32::MIN;
    let mut ymin = i32::MAX;
    let mut ymax = i32::MIN;
    for i in 0..contour.len() {
        let p = contour
            .get(i)
            .map_err(|e| InferError::Runtime(e.message))?;
        xmin = xmin.min(p.x);
        xmax = xmax.max(p.x);
        ymin = ymin.min(p.y);
        ymax = ymax.max(p.y);
    }
    let max_x = pred.cols() - 1;
    let max_y = pred.rows() - 1;
    if max_x < 0 || max_y < 0 {
        return Ok(0.0);
    }
    xmin = xmin.clamp(0, max_x);
    xmax = xmax.clamp(0, max_x);
    ymin = ymin.clamp(0, max_y);
    ymax = ymax.clamp(0, max_y);

    let w = (xmax - xmin + 1).max(1);
    let h = (ymax - ymin + 1).max(1);
    let mut mask = Mat::zeros(h, w, CV_8UC1)
        .map_err(|e| InferError::Runtime(e.message))?
        .to_mat()
        .map_err(|e| InferError::Runtime(e.message))?;

    let mut poly = Vector::<Point>::with_capacity(contour.len());
    for i in 0..contour.len() {
        let p = contour
            .get(i)
            .map_err(|e| InferError::Runtime(e.message))?;
        poly.push(Point::new(p.x - xmin, p.y - ymin));
    }
    let mut polys = Vector::<Vector<Point>>::new();
    polys.push(poly);
    fill_poly(
        &mut mask,
        &polys,
        Scalar::all(255.0),
        imgproc::LINE_8,
        0,
        Point::default(),
    )
    .map_err(|e| InferError::Runtime(e.message))?;

    let crop = Mat::roi(pred, Rect::new(xmin, ymin, w, h))
        .map_err(|e| InferError::Runtime(e.message))?;
    let mean = core::mean(&crop, &mask).map_err(|e| InferError::Runtime(e.message))?;
    Ok(mean[0] as f32)
}

fn box_area_and_perimeter(pts: &[Point2f; 4]) -> (f32, f32) {
    let mut area = 0.0f32;
    let mut perim = 0.0f32;
    for i in 0..4 {
        let next = pts[(i + 1) % 4];
        area += pts[i].x * next.y - next.x * pts[i].y;
        perim += dist_2f(pts[i], next);
    }
    (area.abs() / 2.0, perim)
}

fn dist_2f(a: Point2f, b: Point2f) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    (dx * dx + dy * dy).sqrt()
}

fn map_to_source(
    pts: &[Point2f; 4],
    pred_w: i32,
    pred_h: i32,
    src_w: i32,
    src_h: i32,
) -> [Point2f; 4] {
    let sx = (src_w as f32) / (pred_w as f32);
    let sy = (src_h as f32) / (pred_h as f32);
    let mut out = [Point2f::default(); 4];
    for i in 0..4 {
        out[i] = Point2f::new(
            (pts[i].x * sx).round().clamp(0.0, (src_w - 1) as f32),
            (pts[i].y * sy).round().clamp(0.0, (src_h - 1) as f32),
        );
    }
    out
}

fn sort_boxes(boxes: &mut [DetBox]) {
    boxes.sort_by(|a, b| {
        a.points[0]
            .y
            .total_cmp(&b.points[0].y)
            .then_with(|| a.points[0].x.total_cmp(&b.points[0].x))
    });
    for i in 0..boxes.len().saturating_sub(1) {
        let mut j = i as isize;
        while j >= 0 {
            let idx = j as usize;
            if (boxes[idx + 1].points[0].y - boxes[idx].points[0].y).abs() < 10.0
                && boxes[idx + 1].points[0].x < boxes[idx].points[0].x
            {
                boxes.swap(idx, idx + 1);
                j -= 1;
            } else {
                break;
            }
        }
    }
}

fn get_rotate_crop_image(src: &Mat, pts: &[Point2f; 4]) -> Result<Mat, InferError> {
    let crop_w = (dist_2f(pts[0], pts[1]).max(dist_2f(pts[2], pts[3])) as i32).max(1);
    let crop_h = (dist_2f(pts[0], pts[3]).max(dist_2f(pts[1], pts[2])) as i32).max(1);

    let src_arr = [pts[0], pts[1], pts[2], pts[3]];
    let dst_arr = [
        Point2f::new(0.0, 0.0),
        Point2f::new(crop_w as f32, 0.0),
        Point2f::new(crop_w as f32, crop_h as f32),
        Point2f::new(0.0, crop_h as f32),
    ];

    let src_m = Mat::from_slice(&src_arr).map_err(|e| InferError::Runtime(e.message))?;
    let dst_m = Mat::from_slice(&dst_arr).map_err(|e| InferError::Runtime(e.message))?;
    let transform = opencv::geometry::get_perspective_transform(&src_m, &dst_m, core::DECOMP_LU)
        .map_err(|e| InferError::Runtime(e.message))?;

    let mut cropped = Mat::default();
    imgproc::warp_perspective(
        src,
        &mut cropped,
        &transform,
        Size::new(crop_w, crop_h),
        INTER_CUBIC,
        BORDER_REPLICATE,
        Scalar::default(),
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .map_err(|e| InferError::Runtime(e.message))?;

    if (cropped.rows() as f64) / (cropped.cols().max(1) as f64) >= 1.5 {
        let mut rotated = Mat::default();
        core::rotate(&cropped, &mut rotated, core::ROTATE_90_COUNTERCLOCKWISE)
            .map_err(|e| InferError::Runtime(e.message))?;
        return Ok(rotated);
    }
    Ok(cropped)
}

fn run_rec(
    backend: &mut ModelBackend,
    crop_bgr: &Mat,
    labels: &[String],
    nchw_buf: &mut Vec<f32>,
) -> Result<(String, f32), InferError> {
    const MODEL_H: i32 = 48;
    let ratio = (crop_bgr.cols() as f64) / (crop_bgr.rows().max(1) as f64);
    let target_w = ((MODEL_H as f64) * ratio).ceil().max(1.0) as i32;

    let mut resized = Mat::default();
    imgproc::resize(
        crop_bgr,
        &mut resized,
        Size::new(target_w, MODEL_H),
        0.0,
        0.0,
        INTER_LINEAR,
    )
    .map_err(|e| InferError::Runtime(e.message))?;

    let (input_w, input_mat) = if matches!(backend, ModelBackend::OpenCvDnn { .. }) && target_w < 320 {
        // OpenCV 5.1 new graph engine crashes (0xc0000409) when dynamic Rec width grows mid-session.
        // Right-padding to a fixed 320px width avoids re-shaping the Rec graph on every text box.
        let mut padded = Mat::zeros(MODEL_H, 320, resized.typ())
            .map_err(|e| InferError::Runtime(e.message))?
            .to_mat()
            .map_err(|e| InferError::Runtime(e.message))?;
        let mut roi = Mat::roi_mut(&mut padded, Rect::new(0, 0, target_w, MODEL_H))
            .map_err(|e| InferError::Runtime(e.message))?;
        resized
            .copy_to(&mut roi)
            .map_err(|e| InferError::Runtime(e.message))?;
        (320, padded)
    } else if matches!(backend, ModelBackend::OpenCvDnn { .. }) && target_w > 320 {
        let mut shrunk = Mat::default();
        imgproc::resize(
            &resized,
            &mut shrunk,
            Size::new(320, MODEL_H),
            0.0,
            0.0,
            INTER_LINEAR,
        )
        .map_err(|e| InferError::Runtime(e.message))?;
        (320, shrunk)
    } else {
        (target_w, resized)
    };

    mat_to_nchw_norm_into(
        &input_mat,
        [0.5, 0.5, 0.5],
        [0.5, 0.5, 0.5],
        1.0 / 255.0,
        nchw_buf,
    )?;

    let (out_text, avg_score) = match backend {
        ModelBackend::Ort {
            rec: session,
            rec_input_name,
            ..
        } => {
            let tensor = TensorRef::from_array_view((
                [1usize, 3, MODEL_H as usize, input_w as usize],
                nchw_buf.as_slice(),
            ))
            .map_err(|e| InferError::Runtime(format!("Rec Tensor 构造失败: {e}")))?;
            let outputs = session
                .run(ort::inputs![rec_input_name.as_str() => tensor])
                .map_err(|e| InferError::Runtime(format!("Rec 推理失败: {e}")))?;
            let (shape, slice) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| InferError::Runtime(format!("读取 Rec 输出失败: {e}")))?;
            if shape.len() != 3 || shape[1] < 0 || shape[2] <= 0 {
                return Err(InferError::Runtime(format!("Rec 输出维度异常: {shape:?}")));
            }
            decode_ctc_argmax(slice, shape[1] as usize, shape[2] as usize, labels)?
        }
        ModelBackend::OpenCvDnn { rec, .. } => {
            let (shape, data) = run_opencv_dnn_nchw(&mut rec.0, nchw_buf.as_slice(), MODEL_H, input_w)?;
            if shape.len() != 3 || shape[2] == 0 {
                return Err(InferError::Runtime(format!("Rec 输出维度异常: {shape:?}")));
            }
            decode_ctc_argmax(&data, shape[1], shape[2], labels)?
        }
    };
    Ok((out_text, avg_score))
}

fn decode_ctc_argmax(
    arr: &[f32],
    char_count: usize,
    label_count: usize,
    labels: &[String],
) -> Result<(String, f32), InferError> {
    let required = char_count
        .checked_mul(label_count)
        .ok_or_else(|| InferError::Runtime("Rec 输出维度乘法溢出".into()))?;
    if arr.len() < required {
        return Err(InferError::Runtime(format!(
            "Rec 输出长度不足: actual={}, required={required}",
            arr.len()
        )));
    }
    let mut out_text = String::new();
    let mut last_idx = 0usize;
    let mut score_sum = 0.0f32;
    let mut token_count = 0usize;

    for n in 0..char_count {
        let row = &arr[n * label_count..(n + 1) * label_count];
        let mut max_idx = 0usize;
        let mut max_val = f32::NEG_INFINITY;
        for (c, &v) in row.iter().enumerate() {
            if v > max_val {
                max_val = v;
                max_idx = c;
            }
        }
        if max_idx > 0 && !(n > 0 && max_idx == last_idx) {
            if max_idx <= labels.len() {
                out_text.push_str(&labels[max_idx - 1]);
            } else if max_idx == labels.len() + 1 {
                out_text.push(' ');
            }
            score_sum += max_val;
            token_count += 1;
        }
        last_idx = max_idx;
    }

    let avg_score = if token_count > 0 {
        score_sum / (token_count as f32)
    } else {
        0.0
    };
    Ok((out_text, avg_score))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::imgcodecs::{IMREAD_COLOR, imread};

    #[test]
    fn recognizes_paddle_ocr_test_image() {
        let root_buf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("Model")
            .join("PaddleOCR");
        let root = root_buf.as_path();
        let Some(paths) = PaddleOcrPaths::from_model_root(root, None) else {
            return;
        };
        let test_img = root.join("test_pp_ocr.png");
        if !test_img.exists() {
            return;
        }

        let mat = imread(&*test_img.to_string_lossy(), IMREAD_COLOR).unwrap();
        let mut engine = PaddleOcrEngine::new(paths);
        let res = engine.recognize_bgr_mat(&mat).unwrap();
        println!("OCR output: {:?}", res.text);
        assert!(
            !res.text.trim().is_empty(),
            "OCR output should not be empty"
        );
        assert!(engine.is_loaded());
    }

    #[test]
    fn from_model_root_requires_v6_tiny_without_fallback() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("bgi_ocr_ver_{nonce}"));
        let create_triplet = |det: &str, rec: &str, yml: &str| {
            for rel in [det, rec, yml] {
                let path = temp_root.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"stub").unwrap();
            }
        };

        create_triplet(
            r"Det\V4\PP-OCRv4_mobile_det_infer\slim.onnx",
            r"Rec\V4\PP-OCRv4_mobile_rec_infer\slim.onnx",
            r"Rec\V4\PP-OCRv4_mobile_rec_infer\inference.yml",
        );
        assert!(PaddleOcrPaths::from_model_root(&temp_root, None).is_none());

        create_triplet(
            r"Det\V5\PP-OCRv5_mobile_det_infer\slim.onnx",
            r"Rec\V5\PP-OCRv5_mobile_rec_infer\slim.onnx",
            r"Rec\V5\PP-OCRv5_mobile_rec_infer\inference.yml",
        );
        assert!(PaddleOcrPaths::from_model_root(&temp_root, None).is_none());

        create_triplet(
            r"Det\V6\PP-OCRv6_small_det_infer\slim.onnx",
            r"Rec\V6\PP-OCRv6_small_rec_infer\slim.onnx",
            r"Rec\V6\PP-OCRv6_small_rec_infer\inference.yml",
        );
        assert!(
            PaddleOcrPaths::from_model_root(&temp_root, None).is_none(),
            "must not silently fall back to PP-OCRv6_small when PP-OCRv6_tiny is absent"
        );

        create_triplet(
            r"Det\V6\PP-OCRv6_tiny_det_infer\slim.onnx",
            r"Rec\V6\PP-OCRv6_tiny_rec_infer\slim.onnx",
            r"Rec\V6\PP-OCRv6_tiny_rec_infer\inference.yml",
        );
        let p6_tiny = PaddleOcrPaths::from_model_root(&temp_root, None).unwrap();
        assert!(
            p6_tiny
                .det_model_path
                .to_string_lossy()
                .contains("PP-OCRv6_tiny")
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn recognizes_paddle_ocr_v6_model_and_rec_only() {
        let root_buf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("Model")
            .join("PaddleOCR");
        let root = root_buf.as_path();
        let Some(paths) = PaddleOcrPaths::from_model_root(root, None) else {
            return;
        };
        assert!(
            paths
                .det_model_path
                .to_string_lossy()
                .contains("PP-OCRv6_tiny"),
            "expected V6 tiny det model, got {:?}",
            paths.det_model_path
        );
        let test_img = root.join("test_pp_ocr.png");
        if !test_img.exists() {
            return;
        }

        let mat = imread(&*test_img.to_string_lossy(), IMREAD_COLOR).unwrap();
        let mut engine = PaddleOcrEngine::new(paths);
        let res = engine.recognize_bgr_mat(&mat).unwrap();
        println!("V6 det+rec output: {:?}", res.text);
        assert!(
            !res.text.trim().is_empty(),
            "V6 OCR output should not be empty"
        );
        let first_box = res
            .regions
            .first()
            .expect("V6 det should detect at least one region");
        let x0 = (first_box.x.floor() as i32).clamp(0, mat.cols() - 1);
        let y0 = (first_box.y.floor() as i32).clamp(0, mat.rows() - 1);
        let w = (first_box.width.ceil() as i32).clamp(1, mat.cols() - x0);
        let h = (first_box.height.ceil() as i32).clamp(1, mat.rows() - y0);
        let roi_mat = opencv::core::Mat::roi(&mat, opencv::core::Rect::new(x0, y0, w, h))
            .unwrap()
            .clone_pointee();
        let rec_res = engine.recognize_cropped_bgr_mat(&roi_mat).unwrap();
        println!("V6 rec-only output: {:?}", rec_res.text);
        assert!(
            !rec_res.text.trim().is_empty(),
            "V6 rec-only output should not be empty"
        );
    }

    #[test]
    fn recognizes_tiny_digit_crops_with_edge_padding() {
        let root_buf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("Model")
            .join("PaddleOCR");
        let Some(paths) = PaddleOcrPaths::from_model_root(&root_buf, None) else {
            return;
        };
        let regions_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("User")
            .join("JsScript")
            .join("背包材料统计")
            .join("user")
            .join("regions");
        let cases = [
            ("unknown_1798302770836.png", "31"),
            ("unknown_1798302770839.png", "20"),
        ];
        let mut engine = PaddleOcrEngine::new(paths);
        for (file_name, expected) in cases {
            let p = regions_dir.join(file_name);
            if !p.exists() {
                continue;
            }
            let bytes = fs::read(&p).unwrap();
            let buf = Vector::<u8>::from_slice(&bytes);
            let mat = opencv::imgcodecs::imdecode(&buf, IMREAD_COLOR).unwrap();
            let res = engine.recognize_bgr_mat(&mat).unwrap();
            println!("{file_name} => {:?} (expected {expected})", res.text);
            assert_eq!(res.text.trim(), expected, "tiny crop OCR mismatch for {file_name}");
        }

        // Pure det+rec (no rec-only fallback) should now cleanly detect narrow single digits too.
        let tpl_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("User")
            .join("JsScript")
            .join("背包材料统计")
            .join("assets")
            .join("regions");
        for (file_name, expected) in [("1.png", "1"), ("7.png", "7"), ("5.png", "5"), ("11.png", "11")] {
            let p = tpl_dir.join(file_name);
            if !p.exists() {
                continue;
            }
            let bytes = fs::read(&p).unwrap();
            let buf = Vector::<u8>::from_slice(&bytes);
            let tpl = opencv::imgcodecs::imdecode(&buf, IMREAD_COLOR).unwrap();
            let px = *tpl.at_2d::<opencv::core::Vec3b>(0, 0).unwrap();
            let mut canvas = Mat::new_rows_cols_with_default(
                24,
                62,
                opencv::core::CV_8UC3,
                Scalar::new(px[0] as f64, px[1] as f64, px[2] as f64, 0.0),
            )
            .unwrap();
            let cw = tpl.cols().min(62);
            let ch = tpl.rows().min(24);
            let x0 = (62 - cw) / 2;
            let y0 = (24 - ch) / 2;
            let src_roi = Mat::roi(&tpl, Rect::new(0, 0, cw, ch)).unwrap();
            let mut dst_roi = Mat::roi_mut(&mut canvas, Rect::new(x0, y0, cw, ch)).unwrap();
            src_roi.copy_to(&mut dst_roi).unwrap();
            let res = engine.recognize_bgr_mat(&canvas).unwrap();
            println!("slot {file_name} => {:?} (expected {expected})", res.text);
            assert_eq!(res.text.trim(), expected, "slot digit OCR mismatch for {file_name}");
        }

        // Verify real captured tiny crops with clipped rarity stars on top edge.
        let dbg_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("log")
            .join("tiny_ocr_debug");
        for (file_name, expected) in [
            ("miss-0-nobox.png", "1"),
            ("miss-1-nobox.png", "7"),
            ("miss-2-nobox.png", "1"),
            ("miss-3-nobox.png", "1"),
            ("miss-4-nobox.png", "1"),
        ] {
            let p = dbg_dir.join(file_name);
            if !p.exists() {
                continue;
            }
            let bytes = fs::read(&p).unwrap();
            let buf = Vector::<u8>::from_slice(&bytes);
            let mat = opencv::imgcodecs::imdecode(&buf, IMREAD_COLOR).unwrap();
            let res = engine.recognize_bgr_mat(&mat).unwrap();
            println!("dbg {file_name} => {:?} (expected {expected})", res.text);
            assert_eq!(res.text.trim(), expected, "real starred crop OCR mismatch for {file_name}");
        }
    }
}
