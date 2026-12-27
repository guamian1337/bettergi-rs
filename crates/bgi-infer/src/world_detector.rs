//! 大世界通用目标检测器（对应 C# `BgiOnnxModel.BgiWorld`，模型 `Assets/Model/World/bgi_world.onnx`）。
//!
//! 用于战后掉落物/矿石扫描拾取（`ScanPickTask`：`"drops"` / `"ore"`）以及战斗态目标检测
//! （`"health_bar"` / `"enemy_identify"`）。
//! 动态读取模型输入分辨率与 ONNX `names` 元数据，不设硬编码 SHA256 白名单；
//! 同时兼容 YOLOv8（`[1, 4+C, N]`）与 YOLOv5（`[1, N, 5+C]`）输出布局。

use std::path::{Path, PathBuf};

use bgi_image::{ImageFormat, ImageView};
use opencv::core::{
    BORDER_CONSTANT, CV_8UC3, Mat, MatTraitConst, MatTraitConstManual, Scalar, Size,
};
use opencv::imgproc::{INTER_NEAREST, resize};
use ort::session::Session;
use ort::value::{TensorElementType, TensorRef, ValueType};

use crate::InferError;
use crate::combat_classifier::parse_names_metadata;
use crate::paddle_ocr::{build_cpu_session, get_or_init_ort_env};

const DEFAULT_CONFIDENCE: f32 = 0.30;
const NMS_IOU: f32 = 0.45;

#[derive(Debug, Clone, PartialEq)]
pub struct WorldDetection {
    pub class_id: usize,
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub confidence: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum YoloLayout {
    /// YOLOv8: `[1, 4 + C, N]`
    V8 { anchors: usize },
    /// YOLOv5: `[1, N, 5 + C]`
    V5 { anchors: usize },
}

pub struct WorldDetector {
    input_name: String,
    output_name: String,
    input_size: usize,
    labels: Vec<String>,
    layout: YoloLayout,
    session: Session,
    min_confidence: f32,
    nchw_buf: Vec<f32>,
}

impl WorldDetector {
    pub fn load(
        model_path: impl AsRef<Path>,
        ort_dll_path: Option<PathBuf>,
    ) -> Result<Self, InferError> {
        Self::load_with_confidence(model_path, ort_dll_path, DEFAULT_CONFIDENCE)
    }

    pub fn load_with_confidence(
        model_path: impl AsRef<Path>,
        ort_dll_path: Option<PathBuf>,
        min_confidence: f32,
    ) -> Result<Self, InferError> {
        let model_path = model_path.as_ref();
        let env = get_or_init_ort_env(ort_dll_path.as_deref())?;
        let session = build_cpu_session(&env, model_path, 2)
            .map_err(|error| {
                InferError::Runtime(format!(
                    "加载 BgiWorld YOLO 模型 {} 失败: {error}",
                    model_path.display()
                ))
            })?;
        let (input_name, output_name, input_size, labels, layout) = validate_session(&session)?;
        let nchw_buf = vec![0.0f32; 3 * input_size * input_size];
        Ok(Self {
            input_name,
            output_name,
            input_size,
            labels,
            layout,
            session,
            min_confidence: min_confidence.clamp(0.05, 0.99),
            nchw_buf,
        })
    }

    fn detect_bgr(&mut self, bgr: &Mat) -> Result<Vec<WorldDetection>, InferError> {
        let span = tracing::debug_span!(
            target: "bgi::vision",
            "infer.bgi_world",
            model = "bgi_world",
            kind = "yolo",
            min_confidence = self.min_confidence as f64,
            hits = tracing::field::Empty,
            confidence = tracing::field::Empty,
            ok = tracing::field::Empty,
            error = tracing::field::Empty
        );
        let _guard = span.enter();
        let res = (|| -> Result<Vec<WorldDetection>, InferError> {
            if bgr.empty() || bgr.typ() != CV_8UC3 {
                return Err(InferError::Runtime(
                    "BgiWorld 输入必须是非空 CV_8UC3 BGR 图像".into(),
                ));
            }
            let letterbox = prepare_input(bgr, self.input_size, &mut self.nchw_buf)?;
            let tensor = TensorRef::from_array_view((
                [1usize, 3, self.input_size, self.input_size],
                self.nchw_buf.as_slice(),
            ))
            .map_err(|error| {
                InferError::Runtime(format!("构造 BgiWorld 输入 Tensor 失败: {error}"))
            })?;
            let outputs = self
                .session
                .run(ort::inputs![self.input_name.as_str() => tensor])
                .map_err(|error| InferError::Runtime(format!("BgiWorld 推理失败: {error}")))?;
            let output = outputs
                .get(self.output_name.as_str())
                .ok_or_else(|| InferError::Runtime("BgiWorld 模型未返回输出张量".into()))?;
            let (shape, values) = output
                .try_extract_tensor::<f32>()
                .map_err(|error| InferError::Runtime(format!("读取 BgiWorld 输出失败: {error}")))?;
            decode_output(
                shape,
                values,
                letterbox,
                &self.labels,
                self.layout,
                self.min_confidence,
            )
        })();
        match &res {
            Ok(dets) => {
                span.record("ok", true);
                span.record("hits", dets.len() as u64);
                if let Some(best) = dets.iter().max_by(|a, b| a.confidence.total_cmp(&b.confidence)) {
                    span.record("confidence", best.confidence as f64);
                }
            }
            Err(err) => {
                span.record("ok", false);
                span.record("error", tracing::field::display(err));
            }
        }
        res
    }

    pub fn detect_bgr_view(
        &mut self,
        view: ImageView<'_>,
    ) -> Result<Vec<WorldDetection>, InferError> {
        if view.format != ImageFormat::Bgr24 {
            return Err(InferError::Runtime(format!(
                "BgiWorld 输入必须为 Bgr24 图像，实际为 {:?}",
                view.format
            )));
        }
        let mut res = None;
        bgi_cv::with_mat_view(view, |mat| {
            res = Some(self.detect_bgr(mat));
            Ok(())
        })?;
        res.expect("with_mat_view must invoke closure on Ok")
    }
}

fn validate_session(
    session: &Session,
) -> Result<(String, String, usize, Vec<String>, YoloLayout), InferError> {
    if session.inputs().is_empty() || session.outputs().is_empty() {
        return Err(InferError::Runtime("BgiWorld 模型缺少输入或输出张量".into()));
    }
    let input = &session.inputs()[0];
    let input_size = match input.dtype() {
        ValueType::Tensor {
            ty: TensorElementType::Float32,
            shape,
            ..
        } if shape.len() == 4 && shape[1] == 3 => {
            let h = if shape[2] > 0 { shape[2] as usize } else { 640 };
            let w = if shape[3] > 0 { shape[3] as usize } else { h };
            if h != w {
                return Err(InferError::Runtime(format!(
                    "BgiWorld 输入必须为正方形，实际 {w}x{h}"
                )));
            }
            h
        }
        other => {
            return Err(InferError::Runtime(format!(
                "BgiWorld 输入类型不支持: {other:?}"
            )));
        }
    };

    let metadata = session
        .metadata()
        .map_err(|e| InferError::Runtime(format!("读取 BgiWorld 元数据失败: {e}")))?;
    let raw_names = metadata
        .custom("names")
        .ok_or_else(|| InferError::Runtime("BgiWorld 缺少 names 元数据".into()))?;
    let labels = parse_names_metadata(&raw_names)
        .map_err(|e| InferError::Runtime(format!("BgiWorld names 元数据无效: {e}")))?;
    let num_classes = labels.len();

    let output = &session.outputs()[0];
    let layout = match output.dtype() {
        ValueType::Tensor {
            ty: TensorElementType::Float32,
            shape,
            ..
        } if shape.len() == 3 && shape[0] == 1 => {
            let d1 = shape[1];
            let d2 = shape[2];
            if d1 == (4 + num_classes) as i64 && d2 > 0 {
                YoloLayout::V8 {
                    anchors: d2 as usize,
                }
            } else if d2 == (5 + num_classes) as i64 && d1 > 0 {
                YoloLayout::V5 {
                    anchors: d1 as usize,
                }
            } else {
                return Err(InferError::Runtime(format!(
                    "BgiWorld 输出维度 {shape:?} 与类别数 {num_classes} 不匹配"
                )));
            }
        }
        other => {
            return Err(InferError::Runtime(format!(
                "BgiWorld 输出类型不支持: {other:?}"
            )));
        }
    };

    Ok((
        input.name().to_string(),
        output.name().to_string(),
        input_size,
        labels,
        layout,
    ))
}

#[derive(Debug, Clone, Copy)]
struct Letterbox {
    resized_width: i32,
    resized_height: i32,
    padding_x: i32,
    padding_y: i32,
    scale: f32,
}

impl Letterbox {
    fn new(width: u32, height: u32, model_size: usize) -> Result<Self, InferError> {
        if width == 0 || height == 0 {
            return Err(InferError::Runtime("BgiWorld 输入尺寸不能为零".into()));
        }
        let scale = width.max(height) as f32 / model_size as f32;
        let fit = model_size as f32 / width.max(height) as f32;
        let resized_width = ((width as f32 * fit).round() as i32).clamp(1, model_size as i32);
        let resized_height = ((height as f32 * fit).round() as i32).clamp(1, model_size as i32);
        Ok(Self {
            resized_width,
            resized_height,
            padding_x: (model_size as i32 - resized_width) / 2,
            padding_y: (model_size as i32 - resized_height) / 2,
            scale,
        })
    }

    fn restore(self, x: f32, y: f32, width: f32, height: f32) -> (f32, f32, f32, f32) {
        (
            (x - self.padding_x as f32) * self.scale,
            (y - self.padding_y as f32) * self.scale,
            width * self.scale,
            height * self.scale,
        )
    }
}

fn prepare_input(
    bgr: &Mat,
    model_size: usize,
    nchw_buf: &mut Vec<f32>,
) -> Result<Letterbox, InferError> {
    let layout = Letterbox::new(bgr.cols() as u32, bgr.rows() as u32, model_size)?;
    let mut resized = Mat::default();
    resize(
        bgr,
        &mut resized,
        Size::new(layout.resized_width, layout.resized_height),
        0.0,
        0.0,
        INTER_NEAREST,
    )
    .map_err(|error| InferError::Runtime(format!("BgiWorld 图像缩放失败: {error}")))?;
    let mut padded = Mat::default();
    opencv::core::copy_make_border(
        &resized,
        &mut padded,
        layout.padding_y,
        model_size as i32 - layout.resized_height - layout.padding_y,
        layout.padding_x,
        model_size as i32 - layout.resized_width - layout.padding_x,
        BORDER_CONSTANT,
        Scalar::all(0.0),
    )
    .map_err(|error| InferError::Runtime(format!("BgiWorld 图像填充失败: {error}")))?;
    if padded.rows() != model_size as i32
        || padded.cols() != model_size as i32
        || padded.typ() != opencv::core::CV_8UC3
        || !padded.is_continuous()
    {
        return Err(InferError::Runtime(format!(
            "BgiWorld 预处理输出格式异常: {}x{}, typ={}, continuous={}",
            padded.cols(),
            padded.rows(),
            padded.typ(),
            padded.is_continuous()
        )));
    }
    let bytes = padded
        .data_bytes()
        .map_err(|error| InferError::Runtime(format!("读取 BgiWorld 预处理像素失败: {error}")))?;
    let plane = model_size * model_size;
    let total = 3 * plane;
    if nchw_buf.len() != total {
        nchw_buf.resize(total, 0.0);
    }
    for index in 0..plane {
        let base = index * 3;
        nchw_buf[index] = f32::from(bytes[base + 2]) / 255.0;
        nchw_buf[plane + index] = f32::from(bytes[base + 1]) / 255.0;
        nchw_buf[2 * plane + index] = f32::from(bytes[base]) / 255.0;
    }
    Ok(layout)
}

fn decode_output(
    shape: &[i64],
    values: &[f32],
    letterbox: Letterbox,
    labels: &[String],
    layout: YoloLayout,
    min_confidence: f32,
) -> Result<Vec<WorldDetection>, InferError> {
    let num_classes = labels.len();
    let mut candidates = Vec::new();
    match layout {
        YoloLayout::V8 { anchors } => {
            let expected_rows = 4 + num_classes;
            if shape != [1, expected_rows as i64, anchors as i64]
                || values.len() != expected_rows * anchors
            {
                return Err(InferError::Runtime(format!(
                    "BgiWorld V8 输出维度异常: shape={shape:?}, len={}",
                    values.len()
                )));
            }
            for a in 0..anchors {
                let mut best_cls = 0usize;
                let mut best_score = f32::NEG_INFINITY;
                for c in 0..num_classes {
                    let s = values[(4 + c) * anchors + a];
                    if s > best_score {
                        best_score = s;
                        best_cls = c;
                    }
                }
                if !best_score.is_finite() || best_score < min_confidence {
                    continue;
                }
                let cx = values[a];
                let cy = values[anchors + a];
                let w = values[2 * anchors + a];
                let h = values[3 * anchors + a];
                if ![cx, cy, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
                    continue;
                }
                let (x, y, width, height) = letterbox.restore(cx - w / 2.0, cy - h / 2.0, w, h);
                candidates.push(WorldDetection {
                    class_id: best_cls,
                    label: labels[best_cls].clone(),
                    x,
                    y,
                    width,
                    height,
                    confidence: best_score,
                });
            }
        }
        YoloLayout::V5 { anchors } => {
            let stride = 5 + num_classes;
            if shape != [1, anchors as i64, stride as i64] || values.len() != anchors * stride {
                return Err(InferError::Runtime(format!(
                    "BgiWorld V5 输出维度异常: shape={shape:?}, len={}",
                    values.len()
                )));
            }
            for a in 0..anchors {
                let base = a * stride;
                let obj = values[base + 4];
                if !obj.is_finite() || obj < min_confidence {
                    continue;
                }
                let mut best_cls = 0usize;
                let mut best_score = f32::NEG_INFINITY;
                for c in 0..num_classes {
                    let s = obj * values[base + 5 + c];
                    if s > best_score {
                        best_score = s;
                        best_cls = c;
                    }
                }
                if !best_score.is_finite() || best_score < min_confidence {
                    continue;
                }
                let cx = values[base];
                let cy = values[base + 1];
                let w = values[base + 2];
                let h = values[base + 3];
                if ![cx, cy, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
                    continue;
                }
                let (x, y, width, height) = letterbox.restore(cx - w / 2.0, cy - h / 2.0, w, h);
                candidates.push(WorldDetection {
                    class_id: best_cls,
                    label: labels[best_cls].clone(),
                    x,
                    y,
                    width,
                    height,
                    confidence: best_score,
                });
            }
        }
    }
    Ok(per_class_nms(candidates))
}

fn per_class_nms(mut boxes: Vec<WorldDetection>) -> Vec<WorldDetection> {
    boxes.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    let mut kept: Vec<WorldDetection> = Vec::new();
    for candidate in boxes {
        let suppressed = kept
            .iter()
            .any(|sel| sel.class_id == candidate.class_id && iou(&candidate, sel) > NMS_IOU);
        if !suppressed {
            kept.push(candidate);
        }
    }
    kept
}

fn iou(a: &WorldDetection, b: &WorldDetection) -> f32 {
    let area_a = a.width * a.height;
    let area_b = b.width * b.height;
    if area_a <= 0.0 || area_b <= 0.0 {
        return 0.0;
    }
    let w = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
    let h = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
    let inter = w.max(0.0) * h.max(0.0);
    inter / (area_a + area_b - inter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v8_decode_and_per_class_nms_work() {
        let labels = vec!["drops".into(), "ore".into()];
        let anchors = 2;
        let mut values = vec![0.0f32; 6 * anchors];
        // anchor 0: drops at (320, 320, 40, 40), score 0.85
        values[0] = 320.0;
        values[2] = 320.0;
        values[4] = 40.0;
        values[6] = 40.0;
        values[8] = 0.85;
        values[10] = 0.1;
        // anchor 1: overlapping ore at same box, score 0.75 -> different class, not suppressed
        values[1] = 320.0;
        values[3] = 320.0;
        values[5] = 40.0;
        values[7] = 40.0;
        values[9] = 0.1;
        values[11] = 0.75;

        let lb = Letterbox::new(1920, 1080, 640).unwrap();
        let dets = decode_output(
            &[1, 6, 2],
            &values,
            lb,
            &labels,
            YoloLayout::V8 { anchors: 2 },
            0.3,
        )
        .unwrap();
        assert_eq!(dets.len(), 2);
        assert_eq!(dets[0].label, "drops");
        assert_eq!(dets[1].label, "ore");
    }
}
