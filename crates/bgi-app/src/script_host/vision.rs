#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone)]
pub(super) struct RegionResult {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) width: f64,
    pub(super) height: f64,
    score: f64,
    pub(super) text: String,
    pub(super) exists: bool,
}

impl RegionResult {
    pub(super) fn empty() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            score: 0.0,
            text: String::new(),
            exists: false,
        }
    }

    pub(super) fn into_value(self, id: u64) -> Value {
        json!({
            "$handle": id,
            "$kind": "ImageRegion",
            "x": self.x,
            "y": self.y,
            "width": self.width,
            "height": self.height,
            "matchScore": self.score,
            "text": self.text,
            "isEmpty": !self.exists,
        })
    }
}

pub(super) enum RecognitionKind {
    Template { bgr: CvImage, gray: CvImage },
    Ocr,
}

pub(super) struct RecognitionSpec {
    pub(super) kind: RecognitionKind,
    pub(super) roi: Option<PixelRect>,
}

pub(super) enum ResourceValue {
    Mat(CvImage),
    MatRoi { parent_id: u64, rect: PixelRect },
    Recognition(RecognitionSpec),
    Region(RegionResult),
}

pub(super) struct ResourceEntry {
    pub(super) kind: &'static str,
    pub(super) value: ResourceValue,
    /// 对齐 C# `ImageRegion.CacheGreyMat`：单通道灰度缓存，避免拾取循环每帧对百个模板重复 BGR→GRAY。
    pub(super) gray_cache: Option<CvImage>,
}


impl CoreHostKernel {
    pub(super) fn alloc_resource(&self, kind: &'static str, value: ResourceValue) -> u64 {
        let id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.handles.lock().unwrap().insert(
            id,
            ResourceEntry {
                kind,
                value,
                gray_cache: None,
            },
        );
        id
    }

    pub(super) fn alloc_mat(&self, kind: &'static str, mat: CvImage) -> HostValue {
        self.alloc_mat_at(kind, mat, 0, 0)
    }

    pub(super) fn alloc_mat_at(&self, kind: &'static str, mat: CvImage, x: i32, y: i32) -> HostValue {
        let cols = mat.cols();
        let rows = mat.rows();
        let id = self.alloc_resource(kind, ResourceValue::Mat(mat));
        json!({
            "$handle": id,
            "$kind": kind,
            "x": x,
            "y": y,
            "width": cols,
            "height": rows,
            "cols": cols,
            "rows": rows,
        })
    }

    pub(super) fn alloc_recognition(&self, spec: RecognitionSpec) -> HostValue {
        let id = self.alloc_resource("RecognitionObject", ResourceValue::Recognition(spec));
        HostHandle {
            id,
            kind: "RecognitionObject",
        }
        .to_value()
    }

    pub(super) fn alloc_region(&self, result: RegionResult) -> HostValue {
        let id = self.alloc_resource("ImageRegion", ResourceValue::Region(result.clone()));
        result.into_value(id)
    }

    pub(super) fn handle_id(value: &Value) -> Result<u64, HostError> {
        value
            .get("$handle")
            .and_then(Value::as_u64)
            .ok_or_else(|| HostError::InvalidArgs("handle".into(), "缺少有效句柄".into()))
    }

    pub(super) fn with_mat_or_roi_locked<R>(
        guard: &HashMap<u64, ResourceEntry>,
        value: &Value,
        f: impl FnOnce(&CvImage) -> Result<R, HostError>,
    ) -> Result<R, HostError> {
        let id = Self::handle_id(value)?;
        match guard.get(&id) {
            Some(entry) => match &entry.value {
                ResourceValue::Mat(mat) => f(mat),
                ResourceValue::MatRoi { parent_id, rect } => {
                    let Some(ResourceEntry {
                        value: ResourceValue::Mat(parent_mat),
                        ..
                    }) = guard.get(parent_id)
                    else {
                        return Err(HostError::Runtime("Mat".into(), "父 Mat 句柄已释放".into()));
                    };
                    let cropped = parent_mat.crop_clone(*rect).map_err(cv_runtime)?;
                    f(&cropped)
                }
                _ => Err(HostError::InvalidArgs(
                    "handle".into(),
                    format!("句柄类型 {} 不是图像区域或 Mat", entry.kind),
                )),
            },
            None => Err(HostError::Runtime("region".into(), "句柄已释放".into())),
        }
    }

    pub(super) fn clone_mat(&self, value: &Value) -> Result<CvImage, HostError> {
        let guard = self.handles.lock().unwrap();
        Self::with_mat_or_roi_locked(&guard, value, |mat| mat.clone_deep().map_err(cv_runtime))
    }

    pub(super) fn clone_region(&self, value: &Value) -> Result<RegionResult, HostError> {
        let id = Self::handle_id(value)?;
        let guard = self.handles.lock().unwrap();
        match &guard.get(&id).map(|entry| &entry.value) {
            Some(ResourceValue::Region(region)) => Ok(region.clone()),
            _ => Err(HostError::InvalidArgs(
                "handle".into(),
                "句柄不是识别结果".into(),
            )),
        }
    }

    pub(super) fn create_recognition(&self, method: &str, args: &[Value]) -> Result<HostValue, HostError> {
        let name = canonical_method(method);
        // 注意：C# `RecognitionObject.OcrMatch(x, y, w, h, params string[] matchTexts)` 附带匹配词表，
        // 当前 Rust 侧仅保留 OCR 类型与 ROI（compat-shim.js 也暂未导出 ocrMatch），后续如需完整语义需扩展 RecognitionKind。
        if name.eq_ignore_ascii_case("recognitionObject.ocr")
            || name.eq_ignore_ascii_case("recognitionObject.ocrMatch")
        {
            return Ok(self.alloc_recognition(RecognitionSpec {
                kind: RecognitionKind::Ocr,
                roi: parse_roi(args, 0)?,
            }));
        }
        let bgr = self.clone_mat(Self::arg(args, 0)?)?;
        let gray = to_gray_mat(&bgr)?;
        Ok(self.alloc_recognition(RecognitionSpec {
            kind: RecognitionKind::Template { bgr, gray },
            roi: parse_roi(args, 1)?,
        }))
    }

    /// 识别匹配入口：在句柄表锁内借用源 Mat 与识别模板直接匹配，避免每次深拷贝整帧
    /// （拾取循环每帧对数十个模板各调一次 find，深拷贝 6MB 源图会拖慢交互响应）。
    /// 匹配是纯 CV 调用、不回调 kernel，持锁安全；alloc_region 前先放锁。
    pub(super) fn find(
        &self,
        source_value: &Value,
        recognition_value: &Value,
        multi: bool,
    ) -> Result<HostValue, HostError> {
        let source_id = Self::handle_id(source_value)?;
        let recog_id = Self::handle_id(recognition_value)?;
        let use_3_channels = recognition_value
            .get("use3Channels")
            .or_else(|| recognition_value.get("Use3Channels"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut guard = self.handles.lock().unwrap();
        // 灰度模式（C# 默认 Use3Channels = false）下按需懒缓存单通道灰度图（CacheGreyMat）
        if !use_3_channels
            && matches!(
                guard.get(&recog_id).map(|e| &e.value),
                Some(ResourceValue::Recognition(RecognitionSpec {
                    kind: RecognitionKind::Template { .. },
                    ..
                }))
            )
            && let Some(src_entry) = guard.get_mut(&source_id)
            && src_entry.gray_cache.is_none()
            && let ResourceValue::Mat(ref mat) = src_entry.value
        {
            src_entry.gray_cache = Some(to_gray_mat(mat)?);
        }
        let (source_bgr, source_gray) = match guard.get(&source_id) {
            Some(entry) => match &entry.value {
                ResourceValue::Mat(mat) => (mat, entry.gray_cache.as_ref()),
                _ => {
                    let kind = entry.kind;
                    return Err(HostError::InvalidArgs(
                        "handle".into(),
                        format!("句柄类型 {kind} 不是图像区域或 Mat"),
                    ));
                }
            },
            None => return Err(HostError::Runtime("region".into(), "句柄已释放".into())),
        };
        let source = source_bgr;
        let spec = match guard.get(&recog_id).map(|entry| &entry.value) {
            Some(ResourceValue::Recognition(spec)) => spec,
            Some(_) => {
                return Err(HostError::InvalidArgs(
                    "handle".into(),
                    "句柄不是 RecognitionObject".into(),
                ));
            }
            None => {
                return Err(HostError::Runtime(
                    "region".into(),
                    "识别对象句柄已释放".into(),
                ));
            }
        };
        let roi_override = recognition_value
            .get("regionOfInterest")
            .or_else(|| recognition_value.get("RegionOfInterest"))
            .map(|v| parse_roi(std::slice::from_ref(v), 0))
            .transpose()?
            .flatten();
        let roi = clamp_roi(source.cols(), source.rows(), roi_override.or(spec.roi))?;
        match &spec.kind {
            RecognitionKind::Template { bgr, gray } => {
                let (src_mat, tpl_mat) = if !use_3_channels
                    && let Some(sg) = source_gray
                    && sg.channels() == gray.channels()
                {
                    (sg, gray)
                } else {
                    (source, bgr)
                };
                if multi {
                    let results = template_find_multi(src_mat, tpl_mat, roi, recognition_value)?;
                    drop(guard);
                    return Ok(Value::Array(
                        results.into_iter().map(|r| self.alloc_region(r)).collect(),
                    ));
                }
                let result = template_find_one(src_mat, tpl_mat, roi, recognition_value)?;
                drop(guard);
                return Ok(self.alloc_region(result));
            }
            RecognitionKind::Ocr => {
                let source_cols = source.cols();
                let source_rows = source.rows();
                let rect = roi.unwrap_or_else(|| {
                    PixelRect::new(0, 0, source_cols.max(0) as u32, source_rows.max(0) as u32)
                });
                // 仅深拷贝 ROI 以释放 handles 锁，避免阻塞期间长时间持锁。
                let roi_mat = source
                    .crop_clone(rect)
                    .map_err(|e| HostError::Runtime("OCR".into(), e.to_string()))?;
                drop(guard);
                let mut ocr_result = self
                    .runtime()?
                    .cv_ocr
                    .ocr_script_mat(&roi_mat, None)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                for item in &mut ocr_result.regions {
                    item.x += rect.x as f32;
                    item.y += rect.y as f32;
                }
                if multi {
                    return Ok(Value::Array(
                        ocr_result
                            .regions
                            .into_iter()
                            .map(|item| {
                                self.alloc_region(RegionResult {
                                    x: item.x as f64,
                                    y: item.y as f64,
                                    width: item.width as f64,
                                    height: item.height as f64,
                                    score: item.score as f64,
                                    text: item.text,
                                    exists: true,
                                })
                            })
                            .collect(),
                    ));
                }
                return Ok(self.alloc_region(RegionResult {
                    x: rect.x as f64,
                    y: rect.y as f64,
                    width: rect.width as f64,
                    height: rect.height as f64,
                    score: ocr_result.regions.first().map_or(0.0, |r| r.score as f64),
                    exists: !ocr_result.text.trim().is_empty(),
                    text: ocr_result.text,
                }));
            }
        }
    }
}

pub(super) fn rect_from_signed(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<PixelRect, HostError> {
    if width <= 0 || height <= 0 {
        return Err(HostError::InvalidArgs(
            "roi".into(),
            "宽高必须大于 0".into(),
        ));
    }
    let x0 = (x as i64).max(0);
    let y0 = (y as i64).max(0);
    // 兼容旧版 parse_roi + clamp_roi：负坐标完全越界（如 x=-10, width=5）时
    // 裁剪前缀后至少保留 1px 宽/高，交给 clamp_roi 进一步夹紧到图像边界。
    let x1 = (x as i64 + width as i64).max(x0 + 1);
    let y1 = (y as i64 + height as i64).max(y0 + 1);
    Ok(PixelRect::new(
        x0 as u32,
        y0 as u32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    ))
}

pub(super) fn parse_roi(args: &[Value], start: usize) -> Result<Option<PixelRect>, HostError> {
    if let Some(obj) = args.get(start).and_then(Value::as_object) {
        let rx = obj.get("x").or_else(|| obj.get("X")).and_then(value_f64);
        let ry = obj.get("y").or_else(|| obj.get("Y")).and_then(value_f64);
        let rw = obj
            .get("width")
            .or_else(|| obj.get("Width"))
            .and_then(value_f64);
        let rh = obj
            .get("height")
            .or_else(|| obj.get("Height"))
            .and_then(value_f64);
        if let (Some(x), Some(y), Some(w), Some(h)) = (rx, ry, rw, rh) {
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                return Err(HostError::InvalidArgs(
                    "roi".into(),
                    "宽高必须大于 0".into(),
                ));
            }
            return Ok(Some(rect_from_signed(
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                h.round() as i32,
            )?));
        }
    }
    if args.len() < start + 4 {
        return Ok(None);
    }
    let mut values = [0.0; 4];
    for (offset, value) in values.iter_mut().enumerate() {
        *value = value_f64(&args[start + offset])
            .filter(|v| v.is_finite())
            .ok_or_else(|| HostError::InvalidArgs("roi".into(), "坐标应为数值".into()))?;
    }
    if values[2] <= 0.0 || values[3] <= 0.0 {
        return Err(HostError::InvalidArgs(
            "roi".into(),
            "宽高必须大于 0".into(),
        ));
    }
    Ok(Some(rect_from_signed(
        values[0].round() as i32,
        values[1].round() as i32,
        values[2].round() as i32,
        values[3].round() as i32,
    )?))
}

pub(super) fn clamp_roi(
    width: i32,
    height: i32,
    roi: Option<PixelRect>,
) -> Result<Option<PixelRect>, HostError> {
    let Some(roi) = roi else {
        return Ok(None);
    };
    if width <= 0 || height <= 0 || roi.is_empty() {
        return Err(HostError::InvalidArgs("roi".into(), "识别区域为空".into()));
    }
    let x0 = (roi.x as i64).clamp(0, width as i64 - 1);
    let y0 = (roi.y as i64).clamp(0, height as i64 - 1);
    let x1 = (roi.x as i64 + roi.width as i64).clamp(x0 + 1, width as i64);
    let y1 = (roi.y as i64 + roi.height as i64).clamp(y0 + 1, height as i64);
    Ok(Some(PixelRect::new(
        x0 as u32,
        y0 as u32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    )))
}

pub(super) fn recognition_threshold(value: &Value) -> f64 {
    value
        .get("threshold")
        .or_else(|| value.get("Threshold"))
        .and_then(value_f64)
        .unwrap_or(0.8)
}

pub(super) fn parse_scalar(value: &Value) -> [f64; 4] {
    if let Some(n) = value_f64(value) {
        return [n; 4];
    }
    let v0 = value
        .get("val0")
        .or_else(|| value.get("Val0"))
        .and_then(value_f64)
        .unwrap_or(0.0);
    let v1 = value
        .get("val1")
        .or_else(|| value.get("Val1"))
        .and_then(value_f64)
        .unwrap_or(0.0);
    let v2 = value
        .get("val2")
        .or_else(|| value.get("Val2"))
        .and_then(value_f64)
        .unwrap_or(0.0);
    let v3 = value
        .get("val3")
        .or_else(|| value.get("Val3"))
        .and_then(value_f64)
        .unwrap_or(0.0);
    [v0, v1, v2, v3]
}

/// 将脚本全局 `cancel` 与可选 `CancellationTokenSource` 标志合并：任一置位即取消任务。

pub(super) fn to_gray_mat(src: &CvImage) -> Result<CvImage, HostError> {
    src.to_gray().map_err(cv_runtime)
}

pub(super) fn template_find_one(
    source: &CvImage,
    template: &CvImage,
    roi: Option<PixelRect>,
    recognition: &Value,
) -> Result<RegionResult, HostError> {
    let threshold = recognition_threshold(recognition);
    let full = PixelRect::new(0, 0, source.cols().max(0) as u32, source.rows().max(0) as u32);
    let rect = roi.unwrap_or(full);
    if template.cols() <= 0
        || template.rows() <= 0
        || template.cols() as u32 > rect.width
        || template.rows() as u32 > rect.height
    {
        return Ok(RegionResult::empty());
    }
    let cropped;
    let search = if rect == full {
        source
    } else {
        // `CvImage` 暂未暴露零拷贝 ROI 匹配接口，仅对非全图 ROI 执行裁剪拷贝。
        cropped = source.crop_clone(rect).map_err(cv_runtime)?;
        &cropped
    };
    let matched = search
        .match_template_subpix_ccoeff_normed(template)
        .map_err(|e| HostError::Runtime("TemplateMatch".into(), e.to_string()))?;
    let exists = matched.score.is_finite() && matched.score >= threshold;
    Ok(RegionResult {
        x: rect.x as f64 + matched.x,
        y: rect.y as f64 + matched.y,
        width: template.cols() as f64,
        height: template.rows() as f64,
        score: matched.score,
        text: String::new(),
        exists,
    })
}

pub(super) fn template_find_multi(
    source: &CvImage,
    template: &CvImage,
    roi: Option<PixelRect>,
    recognition: &Value,
) -> Result<Vec<RegionResult>, HostError> {
    let threshold = recognition_threshold(recognition);
    let full = PixelRect::new(0, 0, source.cols().max(0) as u32, source.rows().max(0) as u32);
    let rect = roi.unwrap_or(full);
    if template.cols() <= 0
        || template.rows() <= 0
        || template.cols() as u32 > rect.width
        || template.rows() as u32 > rect.height
    {
        return Ok(Vec::new());
    }
    let cropped;
    let search = if rect == full {
        source
    } else {
        // `CvImage` 暂未暴露零拷贝 ROI 匹配接口，仅对非全图 ROI 执行裁剪拷贝。
        cropped = source.crop_clone(rect).map_err(cv_runtime)?;
        &cropped
    };
    let mut scores = search
        .match_template_ccoeff_normed(template)
        .map_err(cv_runtime)?;
    let max_matches = recognition
        .get("maxMatchCount")
        .or_else(|| recognition.get("MaxMatchCount"))
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let mut results = Vec::new();
    for _ in 0..1000 {
        let loc = scores.min_max_loc().map_err(cv_runtime)?;
        let max_value = loc.max_val;
        let [max_x, max_y] = loc.max_loc;
        if !max_value.is_finite() || max_value < threshold {
            break;
        }
        results.push(RegionResult {
            x: (rect.x as i32 + max_x) as f64,
            y: (rect.y as i32 + max_y) as f64,
            width: template.cols() as f64,
            height: template.rows() as f64,
            score: max_value,
            text: String::new(),
            exists: true,
        });
        if max_matches >= 0 && results.len() >= max_matches as usize {
            break;
        }
        if max_x < 0 || max_y < 0 {
            break;
        }
        let suppress_w = template.cols().min(scores.cols() - max_x);
        let suppress_h = template.rows().min(scores.rows() - max_y);
        if suppress_w <= 0 || suppress_h <= 0 {
            break;
        }
        scores
            .draw_rectangle(
                PixelRect::new(
                    max_x as u32,
                    max_y as u32,
                    suppress_w as u32,
                    suppress_h as u32,
                ),
                [-1.0; 3],
                -1,
            )
            .map_err(cv_runtime)?;
    }
    Ok(results)
}

pub(super) fn cv_runtime(error: bgi_cv::CvError) -> HostError {
    HostError::Runtime("OpenCV".into(), error.to_string())
}

