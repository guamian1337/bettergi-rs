//! Synchronous CPU classifiers for the BetterGI Avatar/E/Q ONNX models.
//!
//! Scores are the model's existing probabilities. This module deliberately does
//! not apply a confidence threshold or a second softmax; callers choose the
//! threshold appropriate to the Avatar class or E/Q state.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use bgi_image::{ImageFormat, ImageView};
use opencv::core::{
    BORDER_CONSTANT, CV_8UC3, Mat, MatTraitConst, MatTraitConstManual, Scalar, Size, ToInputArray,
};
use opencv::imgproc::{INTER_NEAREST, resize};
use ort::session::Session;
use ort::value::{TensorElementType, TensorRef, ValueType};

use crate::InferError;
use crate::paddle_ocr::{build_cpu_session, get_or_init_ort_env};

const MODEL_SIZE: usize = 64;
const DEFAULT_TOP_N: usize = 3;
const AVATAR_FILE: &str = "avatar_side_classify_sim.onnx";
const E_FILE: &str = "e_classify_sim.onnx";
const Q_FILE: &str = "q_classify_sim.onnx";

/// The three independently versioned combat models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CombatModelKind {
    Avatar,
    E,
    Q,
}

/// Version information for a loaded model. `None` for E when E loading is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombatModelInfo {
    pub kind: CombatModelKind,
    pub model_path: PathBuf,
    pub sha256: String,
    pub class_count: usize,
}

/// One ranked model class. `class_index` is the ONNX output column.
#[derive(Debug, Clone, PartialEq)]
pub struct CombatCandidate {
    pub class_index: usize,
    pub label: String,
    pub confidence: f32,
}

/// Threshold-independent classification output. `candidates` includes the top
/// result and is sorted by descending confidence, then ascending class index.
#[derive(Debug, Clone, PartialEq)]
pub struct CombatClassification {
    pub label: String,
    pub confidence: f32,
    pub candidates: Vec<CombatCandidate>,
}

fn record_combat_span(span: &tracing::Span, res: &Result<CombatClassification, InferError>) {
    match res {
        Ok(cls) => {
            span.record("ok", true);
            span.record("label", cls.label.as_str());
            span.record("confidence", cls.confidence as f64);
        }
        Err(err) => {
            span.record("ok", false);
            span.record("error", tracing::field::display(err));
        }
    }
}

struct LoadedModel {
    info: CombatModelInfo,
    labels: Vec<String>,
    input_name: String,
    session: Session,
    nchw_buf: Vec<f32>,
}

/// Owns the CPU ONNX sessions for Avatar/Q and, optionally, E.
///
/// `model_dir` is the directory containing the three files (normally
/// `Assets/Model/Common`). Inference methods require exclusive access because an
/// ONNX Runtime session is not concurrently runnable.
pub struct CombatClassifier {
    avatar: LoadedModel,
    e: Option<LoadedModel>,
    q: LoadedModel,
}

impl CombatClassifier {
    /// Loads Avatar and Q, and loads E only when `load_e` is true.
    /// The ONNX Runtime DLL is discovered using the shared inference setup.
    pub fn load(model_dir: impl AsRef<Path>, load_e: bool) -> Result<Self, InferError> {
        Self::load_with_ort_dll(model_dir, load_e, None)
    }

    /// Same as [`Self::load`], with an optional preferred ONNX Runtime DLL path.
    pub fn load_with_ort_dll(
        model_dir: impl AsRef<Path>,
        load_e: bool,
        ort_dll_path: Option<PathBuf>,
    ) -> Result<Self, InferError> {
        let model_dir = model_dir.as_ref().to_path_buf();
        let avatar = load_model(&model_dir, CombatModelKind::Avatar, ort_dll_path.as_deref())?;
        let q = load_model(&model_dir, CombatModelKind::Q, ort_dll_path.as_deref())?;
        let e = if load_e {
            Some(load_model(
                &model_dir,
                CombatModelKind::E,
                ort_dll_path.as_deref(),
            )?)
        } else {
            None
        };
        Ok(Self {
            avatar,
            e,
            q,
        })
    }

    /// Classifies a BGR Avatar ROI, returning the top three candidates.
    #[cfg(test)]
    fn classify_avatar(&mut self, bgr: &Mat) -> Result<CombatClassification, InferError> {
        self.classify_avatar_top_n(bgr, DEFAULT_TOP_N)
    }

    /// Classifies a BGR24 Avatar ROI view, returning the top three candidates.
    pub fn classify_avatar_view(
        &mut self,
        view: ImageView<'_>,
    ) -> Result<CombatClassification, InferError> {
        self.classify_avatar_top_n_view(view, DEFAULT_TOP_N)
    }

    /// Classifies a BGR Avatar ROI without applying any confidence threshold.
    fn classify_avatar_top_n(
        &mut self,
        bgr: &Mat,
        top_n: usize,
    ) -> Result<CombatClassification, InferError> {
        let span = tracing::debug_span!(
            target: "bgi::vision",
            "infer.combat_avatar",
            model = "combat_avatar",
            kind = "classifier",
            label = tracing::field::Empty,
            confidence = tracing::field::Empty,
            ok = tracing::field::Empty,
            error = tracing::field::Empty
        );
        let _guard = span.enter();
        let res = classify(&mut self.avatar, bgr, top_n, "Avatar");
        record_combat_span(&span, &res);
        res
    }

    /// Classifies a BGR24 Avatar ROI view without applying any confidence threshold.
    pub fn classify_avatar_top_n_view(
        &mut self,
        view: ImageView<'_>,
        top_n: usize,
    ) -> Result<CombatClassification, InferError> {
        with_bgr_view(view, |mat| self.classify_avatar_top_n(mat, top_n))
    }

    /// Classifies a BGR E-skill ROI. Returns an error when E was not loaded.
    #[cfg(test)]
    fn classify_e(&mut self, bgr: &Mat) -> Result<CombatClassification, InferError> {
        self.classify_e_top_n(bgr, DEFAULT_TOP_N)
    }

    /// Classifies a BGR24 E-skill ROI view. Returns an error when E was not loaded.
    pub fn classify_e_view(
        &mut self,
        view: ImageView<'_>,
    ) -> Result<CombatClassification, InferError> {
        self.classify_e_top_n_view(view, DEFAULT_TOP_N)
    }

    /// Classifies a BGR E-skill ROI without applying any confidence threshold.
    fn classify_e_top_n(
        &mut self,
        bgr: &Mat,
        top_n: usize,
    ) -> Result<CombatClassification, InferError> {
        let span = tracing::debug_span!(
            target: "bgi::vision",
            "infer.combat_e",
            model = "combat_e",
            kind = "classifier",
            label = tracing::field::Empty,
            confidence = tracing::field::Empty,
            ok = tracing::field::Empty,
            error = tracing::field::Empty
        );
        let _guard = span.enter();
        let Some(model) = self.e.as_mut() else {
            let err = InferError::Runtime("E 分类模型未加载（load_e=false）".into());
            span.record("ok", false);
            span.record("error", tracing::field::display(&err));
            return Err(err);
        };
        let res = classify(model, bgr, top_n, "E");
        record_combat_span(&span, &res);
        res
    }

    /// Classifies a BGR24 E-skill ROI view without applying any confidence threshold.
    pub fn classify_e_top_n_view(
        &mut self,
        view: ImageView<'_>,
        top_n: usize,
    ) -> Result<CombatClassification, InferError> {
        with_bgr_view(view, |mat| self.classify_e_top_n(mat, top_n))
    }

    /// Classifies a BGR Q-skill ROI, returning the top three candidates.
    #[cfg(test)]
    fn classify_q(&mut self, bgr: &Mat) -> Result<CombatClassification, InferError> {
        self.classify_q_top_n(bgr, DEFAULT_TOP_N)
    }

    /// Classifies a BGR24 Q-skill ROI view, returning the top three candidates.
    pub fn classify_q_view(
        &mut self,
        view: ImageView<'_>,
    ) -> Result<CombatClassification, InferError> {
        self.classify_q_top_n_view(view, DEFAULT_TOP_N)
    }

    /// Classifies a BGR Q-skill ROI without applying any confidence threshold.
    fn classify_q_top_n(
        &mut self,
        bgr: &Mat,
        top_n: usize,
    ) -> Result<CombatClassification, InferError> {
        let span = tracing::debug_span!(
            target: "bgi::vision",
            "infer.combat_q",
            model = "combat_q",
            kind = "classifier",
            label = tracing::field::Empty,
            confidence = tracing::field::Empty,
            ok = tracing::field::Empty,
            error = tracing::field::Empty
        );
        let _guard = span.enter();
        let res = classify(&mut self.q, bgr, top_n, "Q");
        record_combat_span(&span, &res);
        res
    }

    /// Classifies a BGR24 Q-skill ROI view without applying any confidence threshold.
    pub fn classify_q_top_n_view(
        &mut self,
        view: ImageView<'_>,
        top_n: usize,
    ) -> Result<CombatClassification, InferError> {
        with_bgr_view(view, |mat| self.classify_q_top_n(mat, top_n))
    }

    pub fn model_info(&self, kind: CombatModelKind) -> Option<&CombatModelInfo> {
        match kind {
            CombatModelKind::Avatar => Some(&self.avatar.info),
            CombatModelKind::E => self.e.as_ref().map(|model| &model.info),
            CombatModelKind::Q => Some(&self.q.info),
        }
    }

    /// Metadata labels indexed by ONNX output column.
    pub fn labels(&self, kind: CombatModelKind) -> Option<&[String]> {
        match kind {
            CombatModelKind::Avatar => Some(&self.avatar.labels),
            CombatModelKind::E => self.e.as_ref().map(|model| model.labels.as_slice()),
            CombatModelKind::Q => Some(&self.q.labels),
        }
    }
}

fn with_bgr_view<R>(
    view: ImageView<'_>,
    f: impl FnOnce(&Mat) -> Result<R, InferError>,
) -> Result<R, InferError> {
    if view.format != ImageFormat::Bgr24 {
        return Err(InferError::Runtime(format!(
            "战斗分类输入必须为 Bgr24 图像，实际为 {:?}",
            view.format
        )));
    }
    let mut res = None;
    bgi_cv::with_mat_view(view, |mat| {
        res = Some(f(mat));
        Ok(())
    })?;
    res.expect("with_mat_view must invoke closure on Ok")
}

fn load_model(
    model_dir: &Path,
    kind: CombatModelKind,
    ort_dll_path: Option<&Path>,
) -> Result<LoadedModel, InferError> {
    let path = model_dir.join(kind.file_name());
    let sha256 = sha256_file(&path).map_err(|error| {
        InferError::Io(std::io::Error::new(
            error.kind(),
            format!(
                "读取{}模型 {} 失败: {error}",
                kind.display_name(),
                path.display()
            ),
        ))
    })?;

    let env = get_or_init_ort_env(ort_dll_path)?;
    let session = build_cpu_session(&env, &path, 2)
        .map_err(|error| {
            InferError::Runtime(format!(
                "加载 {} 模型 {} 失败: {error}",
                kind.display_name(),
                path.display()
            ))
        })?;
    let (labels, input_name) = validate_session(&session, kind)?;
    Ok(LoadedModel {
        info: CombatModelInfo {
            kind,
            model_path: path,
            sha256,
            class_count: labels.len(),
        },
        labels,
        input_name,
        session,
        nchw_buf: vec![0.0f32; 3 * MODEL_SIZE * MODEL_SIZE],
    })
}

impl CombatModelKind {
    fn file_name(self) -> &'static str {
        match self {
            Self::Avatar => AVATAR_FILE,
            Self::E => E_FILE,
            Self::Q => Q_FILE,
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Avatar => "Avatar",
            Self::E => "E",
            Self::Q => "Q",
        }
    }
}

fn normalize_model_label(label: String) -> String {
    label.replace('_', " ")
}

fn validate_session(
    session: &Session,
    kind: CombatModelKind,
) -> Result<(Vec<String>, String), InferError> {
    let invalid = |message: String| {
        InferError::Runtime(format!("{} 模型结构无效: {message}", kind.display_name()))
    };
    if session.inputs().len() != 1 {
        return Err(invalid("必须恰好有一个输入".into()));
    }
    let input = &session.inputs()[0];
    let valid_input = matches!(
        input.dtype(),
        ValueType::Tensor {
            ty: TensorElementType::Float32,
            shape,
            ..
        } if shape.iter().copied().eq([1, 3, MODEL_SIZE as i64, MODEL_SIZE as i64])
    );
    if input.name() != "images" || !valid_input {
        return Err(invalid("输入必须为 images: Float32 [1,3,64,64]".into()));
    }
    if session.outputs().len() != 1 {
        return Err(invalid("必须恰好有一个输出".into()));
    }

    // 与 C# 一致：直接从 ONNX 元数据读取 names，不设硬编码 SHA256 白名单，
    // 再校验 output0 维度 [1, labels.len()] 与元数据一致。
    let metadata = session
        .metadata()
        .map_err(|error| invalid(format!("读取 ONNX 元数据失败: {error}")))?;
    let raw_names = metadata
        .custom("names")
        .ok_or_else(|| invalid("缺少 names 元数据".into()))?;
    let labels = parse_names_metadata(&raw_names)
        .map_err(|error| invalid(format!("names 元数据无效: {error}")))?
        .into_iter()
        .map(normalize_model_label)
        .collect::<Vec<_>>();

    let output = &session.outputs()[0];
    let valid_output = matches!(
        output.dtype(),
        ValueType::Tensor {
            ty: TensorElementType::Float32,
            shape,
            ..
        } if validate_output_shape(shape, labels.len()).is_ok()
    );
    if output.name() != "output0" || !valid_output {
        return Err(invalid(
            "输出必须为 output0: Float32 [1,类别数]，且类别数与 names 元数据一致".into(),
        ));
    }
    Ok((labels, input.name().to_string()))
}

fn validate_output_shape(shape: &[i64], expected_class_count: usize) -> Result<usize, String> {
    if shape.len() != 2 || shape[0] != 1 || shape[1] <= 0 {
        return Err(format!(
            "实际 shape={shape:?}，期望 [1,{expected_class_count}]"
        ));
    }
    let count =
        usize::try_from(shape[1]).map_err(|_| format!("输出类别数 {shape:?} 无法转换为 usize"))?;
    if count != expected_class_count {
        return Err(format!(
            "实际 shape={shape:?}，期望 [1,{expected_class_count}]"
        ));
    }
    Ok(count)
}

fn classify(
    model: &mut LoadedModel,
    bgr: &Mat,
    top_n: usize,
    display_name: &str,
) -> Result<CombatClassification, InferError> {
    if top_n == 0 {
        return Err(InferError::Runtime("top_n 必须大于 0".into()));
    }
    preprocess_bgr_into(bgr, &mut model.nchw_buf)?;
    let tensor = TensorRef::from_array_view((
        [1usize, 3, MODEL_SIZE, MODEL_SIZE],
        model.nchw_buf.as_slice(),
    ))
    .map_err(|error| {
        InferError::Runtime(format!("构造 {display_name} 输入 Tensor 失败: {error}"))
    })?;
    let outputs = model
        .session
        .run(ort::inputs![model.input_name.as_str() => tensor])
        .map_err(|error| InferError::Runtime(format!("{display_name} 推理失败: {error}")))?;
    let output = outputs
        .get("output0")
        .ok_or_else(|| InferError::Runtime(format!("{display_name} 模型没有返回 output0")))?;
    let (shape, values) = output.try_extract_tensor::<f32>().map_err(|error| {
        InferError::Runtime(format!("读取 {display_name} 模型输出失败: {error}"))
    })?;
    parse_classification(shape, values, &model.labels, top_n)
        .map_err(|error| InferError::Runtime(format!("{display_name} 模型输出无效: {error}")))
}

/// Exact combat preprocessing: BGR -> RGB, nearest-neighbor resize with the
/// long side at 64, centered zero padding, planar NCHW, and `/255` only.
#[cfg(test)]
fn preprocess_bgr(bgr: &(impl MatTraitConst + ToInputArray)) -> Result<Vec<f32>, InferError> {
    let mut buf = Vec::new();
    preprocess_bgr_into(bgr, &mut buf)?;
    Ok(buf)
}

fn preprocess_bgr_into(
    bgr: &(impl MatTraitConst + ToInputArray),
    out: &mut Vec<f32>,
) -> Result<(), InferError> {
    if bgr.empty() || bgr.typ() != CV_8UC3 {
        return Err(InferError::Runtime(format!(
            "战斗分类输入必须为非空 CV_8UC3 BGR 图像，实际 {}x{}、类型 {}",
            bgr.cols(),
            bgr.rows(),
            bgr.typ()
        )));
    }
    let (resized_width, resized_height, padding_x, padding_y) =
        letterbox_dimensions(bgr.cols(), bgr.rows())?;
    let mut resized = Mat::default();
    resize(
        bgr,
        &mut resized,
        Size::new(resized_width, resized_height),
        0.0,
        0.0,
        INTER_NEAREST,
    )
    .map_err(|error| InferError::Runtime(format!("战斗分类图像缩放失败: {error}")))?;
    let mut padded = Mat::default();
    opencv::core::copy_make_border(
        &resized,
        &mut padded,
        padding_y,
        MODEL_SIZE as i32 - resized_height - padding_y,
        padding_x,
        MODEL_SIZE as i32 - resized_width - padding_x,
        BORDER_CONSTANT,
        Scalar::all(0.0),
    )
    .map_err(|error| InferError::Runtime(format!("战斗分类图像补零失败: {error}")))?;
    if padded.rows() != MODEL_SIZE as i32
        || padded.cols() != MODEL_SIZE as i32
        || padded.typ() != CV_8UC3
        || !padded.is_continuous()
    {
        return Err(InferError::Runtime(
            "战斗分类预处理结果不是连续 64x64 BGR 图像".into(),
        ));
    }
    let bytes = padded
        .data_bytes()
        .map_err(|error| InferError::Runtime(format!("读取战斗分类预处理像素失败: {error}")))?;
    bgr_to_rgb_nchw_into(bytes, out);
    Ok(())
}

fn letterbox_dimensions(width: i32, height: i32) -> Result<(i32, i32, i32, i32), InferError> {
    if width <= 0 || height <= 0 {
        return Err(InferError::Runtime("战斗分类输入尺寸不能为零".into()));
    }
    let fit = MODEL_SIZE as f64 / f64::from(width.max(height));
    let resized_width = (f64::from(width) * fit).round() as i32;
    let resized_height = (f64::from(height) * fit).round() as i32;
    let resized_width = resized_width.clamp(1, MODEL_SIZE as i32);
    let resized_height = resized_height.clamp(1, MODEL_SIZE as i32);
    Ok((
        resized_width,
        resized_height,
        (MODEL_SIZE as i32 - resized_width) / 2,
        (MODEL_SIZE as i32 - resized_height) / 2,
    ))
}

fn bgr_to_rgb_nchw_into(bytes: &[u8], out: &mut Vec<f32>) {
    let plane = MODEL_SIZE * MODEL_SIZE;
    let needed = 3 * plane;
    if out.len() != needed {
        out.resize(needed, 0.0f32);
    }
    for index in 0..plane {
        let base = index * 3;
        out[index] = f32::from(bytes[base + 2]) / 255.0;
        out[plane + index] = f32::from(bytes[base + 1]) / 255.0;
        out[2 * plane + index] = f32::from(bytes[base]) / 255.0;
    }
}

fn parse_classification(
    shape: &[i64],
    values: &[f32],
    labels: &[String],
    top_n: usize,
) -> Result<CombatClassification, String> {
    if top_n == 0 {
        return Err("top_n 必须大于 0".into());
    }
    let class_count = validate_output_shape(shape, labels.len())?;
    if values.len() != class_count {
        return Err(format!("实际元素数={}，期望 {class_count}", values.len()));
    }
    if let Some(index) = values.iter().position(|value| !value.is_finite()) {
        return Err(format!("类别 {index} 的分数不是有限值"));
    }
    // Preserve model scores exactly: no thresholding, clamping, or softmax.
    let mut ranked: Vec<usize> = (0..class_count).collect();
    ranked.sort_by(|&left, &right| {
        values[right]
            .total_cmp(&values[left])
            .then_with(|| left.cmp(&right))
    });
    ranked.truncate(top_n.min(class_count));
    let candidates: Vec<_> = ranked
        .into_iter()
        .map(|class_index| CombatCandidate {
            class_index,
            label: labels[class_index].clone(),
            confidence: values[class_index],
        })
        .collect();
    let top = candidates
        .first()
        .ok_or_else(|| "模型没有输出类别".to_string())?;
    Ok(CombatClassification {
        label: top.label.clone(),
        confidence: top.confidence,
        candidates,
    })
}

/// Parses the Python-dict-like `names` value emitted by Ultralytics, e.g.
/// `{0: 'Ayaka', 1: "Traveler (Anemo)"}`. Integer keys must be contiguous from
/// zero; duplicate, missing, or empty labels are rejected rather than guessed.
pub(crate) fn parse_names_metadata(raw: &str) -> Result<Vec<String>, String> {
    let mut parser = NamesParser {
        input: raw.as_bytes(),
        position: 0,
    };
    parser.skip_whitespace();
    if !parser.take(b'{') {
        return Err("names 必须以 '{' 开头".into());
    }
    let mut entries = BTreeMap::new();
    parser.skip_whitespace();
    if parser.take(b'}') {
        return Err("names 不能为空".into());
    }
    loop {
        parser.skip_whitespace();
        let index = parser.parse_index()?;
        parser.skip_whitespace();
        if !parser.take(b':') {
            return Err(format!("类别 {index} 后缺少 ':'"));
        }
        parser.skip_whitespace();
        let label = parser.parse_string()?;
        if label.is_empty() {
            return Err(format!("类别 {index} 的名称为空"));
        }
        if entries.insert(index, label).is_some() {
            return Err(format!("类别 {index} 重复出现"));
        }
        parser.skip_whitespace();
        if parser.take(b'}') {
            break;
        }
        if !parser.take(b',') {
            return Err(format!("类别 {index} 后缺少 ',' 或 '}}'"));
        }
        parser.skip_whitespace();
        if parser.take(b'}') {
            break;
        }
    }
    parser.skip_whitespace();
    if parser.position != parser.input.len() {
        return Err(format!("第 {} 个字节处存在多余内容", parser.position + 1));
    }
    let mut labels = Vec::with_capacity(entries.len());
    for (expected, (index, label)) in entries.into_iter().enumerate() {
        if index != expected {
            return Err(format!(
                "类别索引必须从 0 连续编号，期望 {expected}，实际 {index}"
            ));
        }
        labels.push(label);
    }
    Ok(labels)
}

struct NamesParser<'a> {
    input: &'a [u8],
    position: usize,
}

impl NamesParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.position).copied()
    }

    fn take(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.position += 1;
        }
    }

    fn parse_index(&mut self) -> Result<usize, String> {
        let start = self.position;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.position += 1;
        }
        if start == self.position {
            return Err(format!("第 {} 个字节处缺少整数类别索引", start + 1));
        }
        std::str::from_utf8(&self.input[start..self.position])
            .map_err(|_| "类别索引不是有效 UTF-8".to_string())?
            .parse::<usize>()
            .map_err(|_| {
                format!(
                    "类别索引 {} 溢出",
                    self.input[start..self.position].escape_ascii()
                )
            })
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let quote = self
            .peek()
            .filter(|byte| matches!(byte, b'\'' | b'"'))
            .ok_or_else(|| format!("第 {} 个字节处缺少类别名称字符串", self.position + 1))?;
        self.position += 1;
        let mut output = Vec::new();
        loop {
            let byte = self
                .peek()
                .ok_or_else(|| "类别名称字符串未闭合".to_string())?;
            self.position += 1;
            match byte {
                byte if byte == quote => {
                    return String::from_utf8(output)
                        .map_err(|_| "类别名称包含无效 UTF-8".to_string());
                }
                b'\\' => self.parse_escape(&mut output)?,
                0..=0x1f => {
                    return Err(format!(
                        "类别名称第 {} 个字节包含未转义控制字符",
                        self.position
                    ));
                }
                _ => output.push(byte),
            }
        }
    }

    fn parse_escape(&mut self, output: &mut Vec<u8>) -> Result<(), String> {
        let escape = self
            .peek()
            .ok_or_else(|| "类别名称末尾存在未完成的转义".to_string())?;
        self.position += 1;
        match escape {
            b'\\' | b'\'' | b'"' => output.push(escape),
            b'a' => output.push(0x07),
            b'b' => output.push(0x08),
            b'f' => output.push(0x0c),
            b'n' => output.push(b'\n'),
            b'r' => output.push(b'\r'),
            b't' => output.push(b'\t'),
            b'v' => output.push(0x0b),
            b'\n' => {}
            b'\r' => {
                if self.peek() == Some(b'\n') {
                    self.position += 1;
                }
            }
            b'x' => output.push(self.parse_hex_digits(2)?),
            b'u' => self.parse_unicode_escape(4, output)?,
            b'U' => self.parse_unicode_escape(8, output)?,
            b'0'..=b'7' => {
                let mut value = u16::from(escape - b'0');
                for _ in 0..2 {
                    if self.peek().is_some_and(|byte| matches!(byte, b'0'..=b'7')) {
                        let byte = self.peek().unwrap();
                        self.position += 1;
                        value = value * 8 + u16::from(byte - b'0');
                    } else {
                        break;
                    }
                }
                output.push(u8::try_from(value).map_err(|_| "八进制转义超出 255".to_string())?);
            }
            _ => {
                return Err(format!(
                    "类别名称第 {} 个字节处存在未知转义 \\{}",
                    self.position, escape as char
                ));
            }
        }
        Ok(())
    }

    fn parse_hex_digits(&mut self, count: usize) -> Result<u8, String> {
        let mut value = 0_u16;
        for _ in 0..count {
            let digit = self
                .peek()
                .and_then(|byte| (byte as char).to_digit(16))
                .ok_or_else(|| "十六进制转义位数不足".to_string())?;
            self.position += 1;
            value = value * 16 + digit as u16;
        }
        u8::try_from(value).map_err(|_| "十六进制转义超出 255".to_string())
    }

    fn parse_unicode_escape(&mut self, digits: usize, output: &mut Vec<u8>) -> Result<(), String> {
        let mut value = 0_u32;
        for _ in 0..digits {
            let digit = self
                .peek()
                .and_then(|byte| (byte as char).to_digit(16))
                .ok_or_else(|| "Unicode 转义位数不足".to_string())?;
            self.position += 1;
            value = value * 16 + digit;
        }
        let character = char::from_u32(value)
            .ok_or_else(|| format!("Unicode 转义 U+{value:X} 不是有效字符"))?;
        let mut buffer = [0_u8; 4];
        output.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        Ok(())
    }
}

// SHA-256 is implemented locally to keep this optional feature dependency-free
// and avoid changing the workspace lockfile. File bytes are hashed incrementally.
fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = hasher.finish();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        write!(&mut hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(hex)
}

struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    byte_count: u64,
}

impl Sha256 {
    const INITIAL: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    const ROUND_CONSTANTS: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::INITIAL,
            buffer: [0; 64],
            buffered: 0,
            byte_count: 0,
        }
    }

    fn update(&mut self, mut bytes: &[u8]) {
        self.byte_count += bytes.len() as u64;
        if self.buffered != 0 {
            let count = (64 - self.buffered).min(bytes.len());
            self.buffer[self.buffered..self.buffered + count].copy_from_slice(&bytes[..count]);
            self.buffered += count;
            bytes = &bytes[count..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffered = 0;
            } else {
                return;
            }
        }
        while bytes.len() >= 64 {
            let block: &[u8; 64] = bytes[..64].try_into().unwrap();
            self.compress(block);
            bytes = &bytes[64..];
        }
        self.buffer[..bytes.len()].copy_from_slice(bytes);
        self.buffered = bytes.len();
    }

    fn finish(mut self) -> [u8; 32] {
        let bit_length = self.byte_count.wrapping_mul(8);
        self.buffer[self.buffered] = 0x80;
        self.buffered += 1;
        if self.buffered > 56 {
            self.buffer[self.buffered..].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffered = 0;
        }
        self.buffer[self.buffered..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_length.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);
        let mut digest = [0_u8; 32];
        for (chunk, value) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            chunk.copy_from_slice(&value.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut schedule = [0_u32; 64];
        for (index, bytes) in block.as_chunks::<4>().0.iter().enumerate() {
            schedule[index] = u32::from_be_bytes(*bytes);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (constant, word) in Self::ROUND_CONSTANTS.iter().zip(&schedule) {
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(sum1)
                .wrapping_add(choose)
                .wrapping_add(*constant)
                .wrapping_add(*word);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = sum0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (value, addition) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *value = value.wrapping_add(addition);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::core::{CV_8UC1, Rect, Vec3b};
    use opencv::prelude::MatTrait;

    fn pixel(input: &[f32], plane: usize, x: usize, y: usize) -> f32 {
        input[plane * MODEL_SIZE * MODEL_SIZE + y * MODEL_SIZE + x]
    }

    fn hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        // Exercise both partial-buffer and direct-block paths.
        for chunk in bytes.chunks(17) {
            hasher.update(chunk);
        }
        let digest = hasher.finish();
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn sha256_matches_standard_vectors_and_block_boundaries() {
        assert_eq!(
            hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn preprocessing_uses_rgb_centered_padding_and_no_mean_std() {
        let mut image =
            Mat::new_rows_cols_with_default(4, 2, CV_8UC3, Scalar::new(10.0, 20.0, 30.0, 0.0))
                .unwrap();
        image.at_2d_mut::<Vec3b>(0, 0).unwrap()[0] = 40;
        let input = preprocess_bgr(&image).unwrap();
        assert_eq!(input.len(), 3 * MODEL_SIZE * MODEL_SIZE);
        assert_eq!(
            (
                pixel(&input, 0, 16, 0),
                pixel(&input, 1, 16, 0),
                pixel(&input, 2, 16, 0)
            ),
            (30.0 / 255.0, 20.0 / 255.0, 40.0 / 255.0)
        );
        assert_eq!(pixel(&input, 0, 32, 0), 30.0 / 255.0);
        assert_eq!(pixel(&input, 2, 32, 0), 10.0 / 255.0);
        for plane in 0..3 {
            assert_eq!(pixel(&input, plane, 15, 32), 0.0);
            assert_eq!(pixel(&input, plane, 48, 32), 0.0);
            assert_eq!(
                pixel(&input, plane, 16, 64 - 1),
                [30.0, 20.0, 10.0][plane] / 255.0
            );
        }
        // The model receives raw [0, 1] values, with no mean/std normalization.
        assert_eq!(pixel(&input, 0, 16, 0), 30.0 / 255.0);
    }

    #[test]
    fn preprocessing_keeps_aspect_ratio_with_nearest_neighbor() {
        assert_eq!(letterbox_dimensions(1920, 1080).unwrap(), (64, 36, 0, 14));
        assert_eq!(letterbox_dimensions(1080, 1920).unwrap(), (36, 64, 14, 0));
        assert_eq!(letterbox_dimensions(5, 2).unwrap(), (64, 26, 0, 19));
        assert_eq!(letterbox_dimensions(2, 5).unwrap(), (26, 64, 19, 0));

        let mut image = Mat::new_rows_cols_with_default(2, 4, CV_8UC3, Scalar::all(0.0)).unwrap();
        for x in 0..4 {
            *image.at_2d_mut::<Vec3b>(0, x).unwrap() = Vec3b::from_array([x as u8 * 50, 0, 0]);
        }
        let input = preprocess_bgr(&image).unwrap();
        assert_eq!(pixel(&input, 2, 0, 0), 0.0);
        assert_eq!(pixel(&input, 2, 16, 19), 50.0 / 255.0);
        assert_eq!(pixel(&input, 2, 32, 19), 100.0 / 255.0);
        assert_eq!(pixel(&input, 2, 48, 19), 150.0 / 255.0);
        assert_eq!(pixel(&input, 2, 63, 19), 150.0 / 255.0);
        assert_eq!(pixel(&input, 2, 32, 0), 0.0);
    }

    #[test]
    fn preprocessing_accepts_strided_roi_and_rejects_invalid_mats() {
        let image = Mat::new_rows_cols_with_default(10, 10, CV_8UC3, Scalar::all(7.0)).unwrap();
        let roi = Mat::roi(&image, Rect::new(2, 2, 3, 7)).unwrap();
        assert!(!roi.is_continuous());
        assert_eq!(preprocess_bgr(&roi).unwrap().len(), 3 * 64 * 64);

        assert!(preprocess_bgr(&Mat::default()).is_err());
        let gray = Mat::new_rows_cols_with_default(8, 8, CV_8UC1, Scalar::all(0.0)).unwrap();
        assert!(preprocess_bgr(&gray).is_err());
        assert!(letterbox_dimensions(0, 64).is_err());
    }

    #[test]
    fn names_metadata_supports_python_repr_and_multiline_dicts() {
        let raw = r#"{
            0: 'Ayaka',
            1: "Traveler (Anemo)",
            2: 'O\'Brien',
            3: '\\name',
            4: '\u7533\u9886 \U0001F30D',
            5: 'line\nnext',
            6: '\x41',
        }"#;
        assert_eq!(
            parse_names_metadata(raw).unwrap(),
            [
                "Ayaka",
                "Traveler (Anemo)",
                "O'Brien",
                "\\name",
                "申领 🌍",
                "line\nnext",
                "A",
            ]
        );
    }

    #[test]
    fn model_labels_match_yolosharp_space_separated_format() {
        assert_eq!(
            normalize_model_label("energy_1_cd_0".into()),
            "energy 1 cd 0"
        );
        assert_eq!(
            normalize_model_label("S_Arlecchino_01_nocd".into()),
            "S Arlecchino 01 nocd"
        );
        assert_eq!(
            normalize_model_label("KamisatoAyaka".into()),
            "KamisatoAyaka"
        );
    }

    #[test]
    fn names_metadata_class_count_is_not_hardcoded() {
        for count in [162, 164] {
            let raw = (0..count)
                .map(|index| format!("{index}: 'Avatar{index}'"))
                .collect::<Vec<_>>()
                .join(", ");
            let labels = parse_names_metadata(&format!("{{{raw}}}")).unwrap();
            assert_eq!(labels.len(), count);
            assert_eq!(labels[0], "Avatar0");
            assert_eq!(labels[count - 1], format!("Avatar{}", count - 1));
        }
    }

    #[test]
    fn names_metadata_rejects_missing_duplicate_or_malformed_entries() {
        for raw in [
            "",
            "[]",
            "{}",
            "{1: 'Ayaka'}",
            "{0: 'Ayaka', 2: 'Furina'}",
            "{0: 'Ayaka', 0: 'Furina'}",
            "{0: ''}",
            "{0: Ayaka}",
            "{0: 'Ayaka'} trailing",
            "{0: 'unterminated}",
            "{0: 'bad\\q'}",
        ] {
            assert!(parse_names_metadata(raw).is_err(), "accepted {raw:?}");
        }
    }

    #[test]
    fn output_parsing_is_threshold_independent_and_does_not_softmax() {
        let labels = ["low", "top", "middle"].map(str::to_string);
        let result = parse_classification(&[1, 3], &[0.05, 0.8, 0.15], &labels, 3).unwrap();
        assert_eq!(result.label, "top");
        assert_eq!(result.confidence, 0.8);
        assert_eq!(
            result.candidates,
            [
                CombatCandidate {
                    class_index: 1,
                    label: "top".into(),
                    confidence: 0.8
                },
                CombatCandidate {
                    class_index: 2,
                    label: "middle".into(),
                    confidence: 0.15
                },
                CombatCandidate {
                    class_index: 0,
                    label: "low".into(),
                    confidence: 0.05
                },
            ]
        );
        let limited = parse_classification(&[1, 3], &[0.05, 0.8, 0.15], &labels, 2).unwrap();
        assert_eq!(limited.candidates.len(), 2);
        let oversized = parse_classification(&[1, 3], &[0.05, 0.8, 0.15], &labels, 99).unwrap();
        assert_eq!(oversized.candidates.len(), 3);
        // A low maximum is still returned; callers own the decision threshold.
        let low = parse_classification(&[1, 3], &[0.1, 0.2, 0.3], &labels, 1).unwrap();
        assert_eq!(low.confidence, 0.3);
    }

    #[test]
    fn output_parsing_validates_shape_length_and_finite_scores() {
        let labels = ["a", "b", "c"].map(str::to_string);
        for (shape, values) in [
            (vec![3], vec![0.2, 0.3, 0.5]),
            (vec![2, 3], vec![0.2, 0.3, 0.5]),
            (vec![1, 2], vec![0.2, 0.3, 0.5]),
            (vec![1, -1], vec![0.2, 0.3, 0.5]),
            (vec![1, 3], vec![0.2, 0.3]),
            (vec![1, 3], vec![0.2, f32::NAN, 0.5]),
            (vec![1, 3], vec![0.2, f32::INFINITY, 0.5]),
        ] {
            assert!(parse_classification(&shape, &values, &labels, 3).is_err());
        }
        assert!(parse_classification(&[1, 3], &[0.2, 0.3, 0.5], &labels, 0).is_err());
        let tied = parse_classification(&[1, 3], &[0.5, 0.5, 0.0], &labels, 2).unwrap();
        assert_eq!(tied.candidates[0].class_index, 0);
        assert_eq!(tied.candidates[1].class_index, 1);
    }

    #[test]
    #[ignore = "requires real ONNX models in BGI_COMBAT_MODEL_DIR (Model/Common) and onnxruntime.dll"]
    fn real_models_load_validate_metadata_and_classify() {
        let Ok(model_dir) = std::env::var("BGI_COMBAT_MODEL_DIR") else {
            eprintln!("skipping real-model test: BGI_COMBAT_MODEL_DIR is not set");
            return;
        };
        let mut avatar_q_only = CombatClassifier::load(&model_dir, false).unwrap();
        assert!(avatar_q_only.model_info(CombatModelKind::E).is_none());
        assert!(avatar_q_only.labels(CombatModelKind::E).is_none());
        let image = Mat::new_rows_cols_with_default(64, 64, CV_8UC3, Scalar::all(0.0)).unwrap();
        assert!(avatar_q_only.classify_e(&image).is_err());

        let mut classifier = CombatClassifier::load(&model_dir, true).unwrap();
        assert!(matches!(classifier.model_info(CombatModelKind::Avatar).unwrap().class_count, 162 | 164));
        assert_eq!(classifier.model_info(CombatModelKind::E).unwrap().class_count, 1106);
        assert_eq!(classifier.model_info(CombatModelKind::Q).unwrap().class_count, 6);
        assert!(
            classifier
                .labels(CombatModelKind::E)
                .unwrap()
                .contains(&"S Arlecchino 01 nocd".to_string())
        );
        assert!(
            classifier
                .labels(CombatModelKind::Q)
                .unwrap()
                .contains(&"energy 1 cd 0".to_string())
        );
        for kind in [
            CombatModelKind::Avatar,
            CombatModelKind::E,
            CombatModelKind::Q,
        ] {
            let info = classifier.model_info(kind).unwrap();
            assert_eq!(info.class_count, classifier.labels(kind).unwrap().len());
            assert_eq!(info.sha256.len(), 64);
        }
        for (result, count) in [
            (
                classifier.classify_avatar(&image).unwrap(),
                classifier.model_info(CombatModelKind::Avatar).unwrap().class_count,
            ),
            (classifier.classify_e(&image).unwrap(), 1106),
            (classifier.classify_q(&image).unwrap(), 6),
        ] {
            assert!(!result.candidates.is_empty());
            assert!(result.candidates.len() <= 3.min(count));
            assert!(result.confidence.is_finite());
            assert_eq!(result.label, result.candidates[0].label);
            assert_eq!(result.confidence, result.candidates[0].confidence);
        }
    }
}
