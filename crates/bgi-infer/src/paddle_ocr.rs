use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};


use bgi_cv::matchers::frame_to_bgr_mat;
use opencv::core::{
    self, BORDER_REPLICATE, CMP_GT, CV_8UC1, Mat, MatTraitConst, MatTraitConstManual, Point,
    Point2f, Rect, RotatedRect, Scalar, Size, Vector,
};
use opencv::imgproc::{self, CHAIN_APPROX_SIMPLE, INTER_CUBIC, INTER_LINEAR, RETR_LIST, fill_poly};
use opencv::prelude::MatExprTraitConst;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;

use crate::{InferError, OcrRegion, OcrResult, OcrService};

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
    /// Resolves PP-OCRv6 (falling back to V5, then V4 if absent) under an `Assets/Model/PaddleOCR` folder.
    pub fn from_model_root(
        paddle_dir: impl AsRef<Path>,
        ort_dll_path: Option<PathBuf>,
    ) -> Option<Self> {
        let root = paddle_dir.as_ref();
        let candidates = [
            (
                root.join(r"Det\V6\PP-OCRv6_small_det_infer\slim.onnx"),
                root.join(r"Rec\V6\PP-OCRv6_small_rec_infer\slim.onnx"),
                root.join(r"Rec\V6\PP-OCRv6_small_rec_infer\inference.yml"),
            ),
            (
                root.join(r"Det\V5\PP-OCRv5_mobile_det_infer\slim.onnx"),
                root.join(r"Rec\V5\PP-OCRv5_mobile_rec_infer\slim.onnx"),
                root.join(r"Rec\V5\PP-OCRv5_mobile_rec_infer\inference.yml"),
            ),
            (
                root.join(r"Det\V4\PP-OCRv4_mobile_det_infer\slim.onnx"),
                root.join(r"Rec\V4\PP-OCRv4_mobile_rec_infer\slim.onnx"),
                root.join(r"Rec\V4\PP-OCRv4_mobile_rec_infer\inference.yml"),
            ),
        ];

        for (det, rec, yml) in candidates {
            if det.exists() && rec.exists() && yml.exists() {
                return Some(Self {
                    ort_dll_path,
                    det_model_path: det,
                    rec_model_path: rec,
                    rec_yml_path: yml,
                });
            }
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
    let manifest_vendor = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("vendor")
        .join("ort")
        .join("onnxruntime.dll");
    if manifest_vendor.exists() {
        return Some(manifest_vendor);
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
    Ok(Arc::clone(ORT_ENV.get_or_init(|| Arc::new(env))))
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
    Ort { det: Session, rec: Session },
    OpenCvDnn { det: SendSyncNet, rec: SendSyncNet },
}

struct LoadedModels {
    backend: ModelBackend,
    labels: Vec<String>,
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

    pub fn backend(&self) -> OcrBackend {
        self.backend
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
                let det = Session::builder(&env)
                    .and_then(|b| {
                        b.with_intra_threads(2)?
                            .commit_from_file(&self.paths.det_model_path)
                    })
                    .map_err(|e| InferError::Runtime(format!("加载 Det 模型失败: {e}")))?;
                let rec = Session::builder(&env)
                    .and_then(|b| {
                        b.with_intra_threads(2)?
                            .commit_from_file(&self.paths.rec_model_path)
                    })
                    .map_err(|e| InferError::Runtime(format!("加载 Rec 模型失败: {e}")))?;
                ModelBackend::Ort { det, rec }
            }
            OcrBackend::OpenCvDnn => {
                use opencv::dnn::{
                    DNN_BACKEND_OPENCV, DNN_TARGET_CPU, ENGINE_AUTO, NetTrait, read_net_from_onnx,
                };
                let mut det = read_net_from_onnx(&self.paths.det_model_path, ENGINE_AUTO)
                    .map_err(|e| InferError::Runtime(format!("OpenCV DNN 加载 Det 模型失败: {e}")))?;
                let mut rec = read_net_from_onnx(&self.paths.rec_model_path, ENGINE_AUTO)
                    .map_err(|e| InferError::Runtime(format!("OpenCV DNN 加载 Rec 模型失败: {e}")))?;
                let _ = det.set_preferable_backend(DNN_BACKEND_OPENCV);
                let _ = det.set_preferable_target(DNN_TARGET_CPU);
                let _ = rec.set_preferable_backend(DNN_BACKEND_OPENCV);
                let _ = rec.set_preferable_target(DNN_TARGET_CPU);
                ModelBackend::OpenCvDnn {
                    det: SendSyncNet(det),
                    rec: SendSyncNet(rec),
                }
            }
        };

        self.models = Some(LoadedModels { backend, labels });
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
            width = bgr.cols().max(0) as u32,
            height = bgr.rows().max(0) as u32,
            hits = tracing::field::Empty,
            confidence = tracing::field::Empty,
            text = tracing::field::Empty,
            ok = tracing::field::Empty
        );
        let _guard = span.enter();
        self.ensure_loaded()?;
        let loaded = self.models.as_mut().unwrap();
        let (text, score) = match run_rec(&mut loaded.backend, bgr, &loaded.labels) {
            Ok(v) => v,
            Err(e) => {
                span.record("ok", false);
                return Err(e);
            }
        };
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
            width = bgr.cols().max(0) as u32,
            height = bgr.rows().max(0) as u32,
            hits = tracing::field::Empty,
            confidence = tracing::field::Empty,
            text = tracing::field::Empty,
            ok = tracing::field::Empty
        );
        let _guard = span.enter();
        self.ensure_loaded()?;
        let loaded = self.models.as_mut().unwrap();
        let boxes = match run_det(&mut loaded.backend, bgr) {
            Ok(b) => b,
            Err(e) => {
                span.record("ok", false);
                return Err(e);
            }
        };
        if boxes.is_empty() {
            span.record("ok", true);
            span.record("hits", 0_u64);
            return Ok(OcrResult::default());
        }

        let mut regions = Vec::with_capacity(boxes.len());
        let mut texts = Vec::with_capacity(boxes.len());
        for b in boxes {
            let crop = get_rotate_crop_image(bgr, &b.points)?;
            let (text, score) = run_rec(&mut loaded.backend, &crop, &loaded.labels)?;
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
        let full_bgr = frame_to_bgr_mat(bytes, width, height, is_bgr24)?;
        let iw = full_bgr.cols().max(1);
        let ih = full_bgr.rows().max(1);
        let x0 = ((roi.x0.clamp(0.0, 1.0) * iw as f32).floor() as i32).clamp(0, iw - 1);
        let y0 = ((roi.y0.clamp(0.0, 1.0) * ih as f32).floor() as i32).clamp(0, ih - 1);
        let x1 = ((roi.x1.clamp(0.0, 1.0) * iw as f32).ceil() as i32).clamp(x0 + 1, iw);
        let y1 = ((roi.y1.clamp(0.0, 1.0) * ih as f32).ceil() as i32).clamp(y0 + 1, ih);

        let view = Mat::roi(&full_bgr, Rect::new(x0, y0, x1 - x0, y1 - y0))
            .map_err(|e| InferError::Runtime(e.message))?;
        let contiguous = view
            .try_clone()
            .map_err(|e| InferError::Runtime(e.message))?;
        let res = self.recognize_bgr_mat(&contiguous)?;
        Ok((x0, y0, res))
    }

    pub fn recognize_bgra_roi(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        roi: NormalizedRoi,
    ) -> Result<(i32, i32, OcrResult), InferError> {
        self.recognize_frame_roi(bgra, width, height, false, roi)
    }
}

impl OcrService for PaddleOcrEngine {
    fn recognize_bgra(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
    ) -> Result<OcrResult, InferError> {
        let bgr = frame_to_bgr_mat(bgra, width, height, false)?;
        self.recognize_bgr_mat(&bgr)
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

fn mat_bgr_to_nchw_norm(
    bgr: &Mat,
    mean: [f32; 3],
    std: [f32; 3],
    scale: f32,
) -> Result<Vec<f32>, InferError> {
    mat_to_nchw_norm(bgr, mean, std, scale)
}

fn mat_to_nchw_norm(
    image: &Mat,
    mean: [f32; 3],
    std: [f32; 3],
    scale: f32,
) -> Result<Vec<f32>, InferError> {
    let h = image.rows() as usize;
    let w = image.cols() as usize;
    let channels = image.channels() as usize;
    if channels != 1 && channels != 3 {
        return Err(InferError::Runtime(format!(
            "OCR 输入必须为单通道或三通道图像，实际通道数 {channels}"
        )));
    }
    let plane = h * w;
    let mut out = vec![0.0f32; 3 * plane];
    let bytes = image
        .data_bytes()
        .map_err(|e| InferError::Runtime(e.message))?;

    for idx in 0..plane {
        let base = idx * channels;
        let first = bytes[base] as f32;
        let second = if channels == 3 {
            bytes[base + 1] as f32
        } else {
            first
        };
        let third = if channels == 3 {
            bytes[base + 2] as f32
        } else {
            first
        };
        out[idx] = (first * scale - mean[0]) / std[0];
        out[plane + idx] = (second * scale - mean[1]) / std[1];
        out[2 * plane + idx] = (third * scale - mean[2]) / std[2];
    }
    Ok(out)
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

fn run_det(backend: &mut ModelBackend, src_bgr: &Mat) -> Result<Vec<DetBox>, InferError> {
    let resized = det_resize_for_test(src_bgr, 960)?;
    let rw = resized.cols();
    let rh = resized.rows();

    let nchw = mat_bgr_to_nchw_norm(
        &resized,
        [0.485, 0.456, 0.406],
        [0.229, 0.224, 0.225],
        1.0 / 255.0,
    )?;

    let (out_h, pred_vec) = match backend {
        ModelBackend::Ort { det: session, .. } => {
            let input_tensor = Tensor::from_array(([1usize, 3, rh as usize, rw as usize], nchw))
                .map_err(|e| InferError::Runtime(format!("Det Tensor 构造失败: {e}")))?;
            let input_name = session.inputs()[0].name().to_string();
            let outputs = session
                .run(ort::inputs![input_name => input_tensor])
                .map_err(|e| InferError::Runtime(format!("Det 推理失败: {e}")))?;
            let (shape, pred_slice) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| InferError::Runtime(format!("读取 Det 输出失败: {e}")))?;
            if shape.len() != 4 {
                return Err(InferError::Runtime(format!("Det 输出维度异常: {shape:?}")));
            }
            (shape[2] as i32, pred_slice.to_vec())
        }
        ModelBackend::OpenCvDnn { det, .. } => {
            let (shape, data) = run_opencv_dnn_nchw(&mut det.0, &nchw, rh, rw)?;
            if shape.len() != 4 {
                return Err(InferError::Runtime(format!("Det 输出维度异常: {shape:?}")));
            }
            (shape[2] as i32, data)
        }
    };

    let pred_base = Mat::from_slice(&pred_vec).map_err(|e| InferError::Runtime(e.message))?;
    let pred = pred_base
        .reshape(1, out_h)
        .map_err(|e| InferError::Runtime(e.message))?
        .clone_pointee();
    let mut boxes = db_post_process(&pred, src_bgr.cols(), src_bgr.rows())?;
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

        let score = box_score(&mini_box, pred)?;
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
    rect.points(&mut corners).unwrap_or_default();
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

fn box_score(box_pts: &[Point2f; 4], pred: &Mat) -> Result<f32, InferError> {
    let xmin = box_pts
        .iter()
        .map(|p| p.x.floor() as i32)
        .min()
        .unwrap_or(0)
        .clamp(0, pred.cols() - 1);
    let xmax = box_pts
        .iter()
        .map(|p| p.x.ceil() as i32)
        .max()
        .unwrap_or(0)
        .clamp(0, pred.cols() - 1);
    let ymin = box_pts
        .iter()
        .map(|p| p.y.floor() as i32)
        .min()
        .unwrap_or(0)
        .clamp(0, pred.rows() - 1);
    let ymax = box_pts
        .iter()
        .map(|p| p.y.ceil() as i32)
        .max()
        .unwrap_or(0)
        .clamp(0, pred.rows() - 1);

    let w = (xmax - xmin + 1).max(1);
    let h = (ymax - ymin + 1).max(1);
    let mut mask = Mat::zeros(h, w, CV_8UC1)
        .map_err(|e| InferError::Runtime(e.message))?
        .to_mat()
        .map_err(|e| InferError::Runtime(e.message))?;

    let mut poly = Vector::<Point>::with_capacity(4);
    for p in box_pts {
        poly.push(Point::new((p.x as i32) - xmin, (p.y as i32) - ymin));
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

    let crop = Mat::roi(pred, opencv::core::Rect::new(xmin, ymin, w, h))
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

    let nchw = mat_to_nchw_norm(&input_mat, [0.5, 0.5, 0.5], [0.5, 0.5, 0.5], 1.0 / 255.0)?;

    let (char_count, label_count, arr) = match backend {
        ModelBackend::Ort { rec: session, .. } => {
            let tensor = Tensor::from_array(([1usize, 3, MODEL_H as usize, input_w as usize], nchw))
                .map_err(|e| InferError::Runtime(format!("Rec Tensor 构造失败: {e}")))?;
            let input_name = session.inputs()[0].name().to_string();
            let outputs = session
                .run(ort::inputs![input_name => tensor])
                .map_err(|e| InferError::Runtime(format!("Rec 推理失败: {e}")))?;
            let (shape, slice) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| InferError::Runtime(format!("读取 Rec 输出失败: {e}")))?;
            if shape.len() != 3 {
                return Err(InferError::Runtime(format!("Rec 输出维度异常: {shape:?}")));
            }
            (shape[1] as usize, shape[2] as usize, slice.to_vec())
        }
        ModelBackend::OpenCvDnn { rec, .. } => {
            let (shape, data) = run_opencv_dnn_nchw(&mut rec.0, &nchw, MODEL_H, input_w)?;
            if shape.len() != 3 {
                return Err(InferError::Runtime(format!("Rec 输出维度异常: {shape:?}")));
            }
            (shape[1], shape[2], data)
        }
    };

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
    fn from_model_root_prefers_v6_over_v5_and_v4() {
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
        let p4 = PaddleOcrPaths::from_model_root(&temp_root, None).unwrap();
        assert!(p4.det_model_path.to_string_lossy().contains("PP-OCRv4"));

        create_triplet(
            r"Det\V5\PP-OCRv5_mobile_det_infer\slim.onnx",
            r"Rec\V5\PP-OCRv5_mobile_rec_infer\slim.onnx",
            r"Rec\V5\PP-OCRv5_mobile_rec_infer\inference.yml",
        );
        let p5 = PaddleOcrPaths::from_model_root(&temp_root, None).unwrap();
        assert!(p5.det_model_path.to_string_lossy().contains("PP-OCRv5"));

        create_triplet(
            r"Det\V6\PP-OCRv6_small_det_infer\slim.onnx",
            r"Rec\V6\PP-OCRv6_small_rec_infer\slim.onnx",
            r"Rec\V6\PP-OCRv6_small_rec_infer\inference.yml",
        );
        let p6 = PaddleOcrPaths::from_model_root(&temp_root, None).unwrap();
        assert!(p6.det_model_path.to_string_lossy().contains("PP-OCRv6"));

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
            paths.det_model_path.to_string_lossy().contains("PP-OCRv6"),
            "expected V6 det model, got {:?}",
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
}
