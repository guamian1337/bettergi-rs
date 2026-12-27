//! `NativeHostKernel`（Native JS v2）在 `CoreHostKernel` 上的穷尽分发实现。
//!
//! 约束：
//! - 对 [`NativeSyncOp`] / [`NativeAsyncOp`] 严格使用穷尽 `match`，禁止 `_ => Unimplemented` 通配分支。
//! - 文件操作经 [`resolve_under_canonical`] 限制在脚本项目目录内，并防符号链接逃逸。
//! - 模板匹配复用 `template_cache` + `std::fs::read` + `imdecode`（Windows 中文文件名安全）。
//! - 所有阻塞操作响应 `cancel`（休眠切片 ≤ 50ms），结束或取消时调用 `bgi_input::release_all_keys()`。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bgi_control::LogLevel;
use bgi_cv::{CvImage, PixelRect};
use bgi_pathing::{PathExecutor, PathingTaskFile, TpTask};
use bgi_script::error::HostError;
use bgi_script::kernel::{HostFuture, HostHandle, HostValue, NativeHostKernel};
use bgi_script::native_op::{
    LogLevel as ScriptLogLevel, MouseButton as ScriptMouseButton, NativeAsyncOp, NativeSyncOp, Roi,
};
use serde_json::{Value, json};

use super::helpers::{parse_vk, required_runtime, run_blocking, write_text};
use super::vision::{
    RegionResult, ResourceValue, clamp_roi, cv_runtime, rect_from_signed, template_find_one,
};
use super::{CoreHostKernel, ScriptHostRuntime};

fn frame_meta_json(id: u64, width: i32, height: i32, origin_x: i32, origin_y: i32) -> Value {
    json!({
        "$handle": id,
        "$kind": "Mat",
        "width": width,
        "height": height,
        "originX": origin_x,
        "originY": origin_y,
    })
}

fn roi_to_rect(roi: Option<Roi>) -> Result<Option<PixelRect>, HostError> {
    let Some(r) = roi else {
        return Ok(None);
    };
    Ok(Some(rect_from_signed(r.x, r.y, r.width, r.height)?))
}

fn ocr_regions_to_json(ocr: bgi_infer::OcrResult) -> Vec<Value> {
    ocr.regions
        .into_iter()
        .map(|item| {
            json!({
                "text": item.text,
                "confidence": item.score as f64,
                "bounds": {
                    "x": item.x.round() as i32,
                    "y": item.y.round() as i32,
                    "width": item.width.round() as i32,
                    "height": item.height.round() as i32,
                },
            })
        })
        .collect()
}

fn template_match_to_json(result: &RegionResult) -> Value {
    if !result.exists {
        return Value::Null;
    }
    let cx = result.x + result.width / 2.0;
    let cy = result.y + result.height / 2.0;
    json!({
        "bounds": {
            "x": result.x.round() as i32,
            "y": result.y.round() as i32,
            "width": result.width.round() as i32,
            "height": result.height.round() as i32,
        },
        "center": {
            "x": cx.round() as i32,
            "y": cy.round() as i32,
        },
        "score": result.score_value(),
    })
}

trait RegionScoreExt {
    fn score_value(&self) -> f64;
}

impl RegionScoreExt for RegionResult {
    fn score_value(&self) -> f64 {
        // RegionResult::into_value serializes matchScore; reuse it to avoid changing vision.rs visibility.
        let v = self.clone().into_value(0);
        v.get("matchScore").and_then(Value::as_f64).unwrap_or(0.0)
    }
}

/// 沙箱路径校验：组合 `bgi_script::safe_relative` 与 `canonicalize` 防符号链接逃逸。
pub(super) fn resolve_under_canonical(root: &Path, raw: &str) -> Result<PathBuf, HostError> {
    let relative = bgi_script::safe_relative(raw)
        .ok_or_else(|| HostError::Io(format!("非法脚本路径: {raw}")))?;
    let candidate = root.join(&relative);
    if !candidate.starts_with(root) {
        return Err(HostError::Io(format!("路径越界: {raw}")));
    }

    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if candidate.exists() || candidate.is_symlink() {
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|e| HostError::Io(format!("无法规范化路径 {raw}: {e}")))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(HostError::Io(format!("路径越界（符号链接）: {raw}")));
        }
        return Ok(canonical);
    }

    // 目标尚不存在：向上找到最近存在的祖先目录，校验其 canonical 路径仍在 root 内。
    let mut ancestor = candidate.as_path();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        if let Some(name) = ancestor.file_name() {
            tail.push(name.to_os_string());
        }
        match ancestor.parent() {
            Some(p) if !p.as_os_str().is_empty() => ancestor = p,
            _ => break,
        }
    }
    if ancestor.exists() {
        let canonical_ancestor = std::fs::canonicalize(ancestor)
            .map_err(|e| HostError::Io(format!("无法规范化目录 {}: {e}", ancestor.display())))?;
        if !canonical_ancestor.starts_with(&canonical_root) {
            return Err(HostError::Io(format!("路径越界（符号链接）: {raw}")));
        }
        let mut out = canonical_ancestor;
        for part in tail.into_iter().rev() {
            out.push(part);
        }
        return Ok(out);
    }

    Ok(candidate)
}

fn posix_relative(root: &Path, full: &Path) -> Result<String, HostError> {
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let rel = full
        .strip_prefix(&canonical_root)
        .or_else(|_| full.strip_prefix(root))
        .map_err(|_| HostError::Io(format!("目录项越界: {}", full.display())))?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    Ok(parts.join("/"))
}

fn collect_dir_entries(
    root: &Path,
    dir: &Path,
    recursive: bool,
    out: &mut Vec<Value>,
) -> Result<(), HostError> {
    let mut items = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| HostError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| HostError::Io(e.to_string()))?;
        items.push(entry.path());
    }
    items.sort();
    for full in items {
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path = posix_relative(root, &full)?;
        let meta = std::fs::symlink_metadata(&full).map_err(|e| HostError::Io(e.to_string()))?;
        // 不跟随越界符号链接
        if meta.file_type().is_symlink() {
            if let Ok(target) = std::fs::canonicalize(&full) {
                let canonical_root =
                    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                if !target.starts_with(&canonical_root) {
                    continue;
                }
            } else {
                continue;
            }
        }
        let is_dir = full.is_dir();
        let is_file = full.is_file();
        out.push(json!({
            "name": name,
            "path": path,
            "isDir": is_dir,
            "isFile": is_file,
        }));
        if recursive && is_dir {
            collect_dir_entries(root, &full, true, out)?;
        }
    }
    Ok(())
}

/// 根据相对路径（优先脚本项目目录，其次宿主资产目录）加载并缓存模板图像。
/// 使用 `std::fs::read` + `imdecode`，避免底层 `imread` 在 Windows 中文路径下乱码。
fn load_template_cached(
    runtime: &ScriptHostRuntime,
    project_dir: &Path,
    raw_path: &str,
) -> Result<Arc<CvImage>, HostError> {
    let path = match resolve_under_canonical(project_dir, raw_path) {
        Ok(p) if p.is_file() => p,
        _ => runtime.resolve_asset(raw_path),
    };
    let mut cache = runtime.template_cache.lock().unwrap();
    if let Some(mat) = cache.get(&path) {
        return Ok(Arc::clone(mat));
    }
    let bytes = std::fs::read(&path)
        .map_err(|e| HostError::Io(format!("无法读取模板 {}: {e}", path.display())))?;
    let mat = CvImage::imdecode_color(&bytes)
        .map_err(|e| HostError::Runtime("template".into(), e.to_string()))?;
    if mat.is_empty() {
        return Err(HostError::Io(format!(
            "模板不存在或无法解码: {}",
            path.display()
        )));
    }
    let shared = Arc::new(mat);
    cache.insert(path, Arc::clone(&shared));
    Ok(shared)
}

pub(super) fn translate_roi_match(
    mut matched: RegionResult,
    base: PixelRect,
    is_roi: bool,
) -> RegionResult {
    // 仅在真正命中时平移坐标，避免模板过大返回的 empty (0, 0) 被改成负坐标。
    if is_roi && matched.exists {
        matched.x -= base.x as f64;
        matched.y -= base.y as f64;
    }
    matched
}

fn match_template_with_loaded(
    source: &CvImage,
    template: &CvImage,
    roi: Option<PixelRect>,
    threshold: Option<f64>,
    scale_base: (i32, i32),
) -> Result<RegionResult, HostError> {
    let scale = (scale_base.0 as f64 / 1920.0)
        .min(scale_base.1 as f64 / 1080.0)
        .max(0.01);
    let thr = threshold.unwrap_or(0.8);
    if (scale - 1.0).abs() > 0.01 {
        let w = (template.cols() as f64 * scale).round().max(1.0) as u32;
        let h = (template.rows() as f64 * scale).round().max(1.0) as u32;
        let resized = template.resize_area(w, h).map_err(cv_runtime)?;
        template_find_one(source, &resized, roi, &json!({ "threshold": thr }))
    } else {
        template_find_one(source, template, roi, &json!({ "threshold": thr }))
    }
}

fn match_template_on_mat(
    runtime: &ScriptHostRuntime,
    project_dir: &Path,
    source: &CvImage,
    template_path: &str,
    roi: Option<Roi>,
    threshold: Option<f64>,
) -> Result<RegionResult, HostError> {
    let template = load_template_cached(runtime, project_dir, template_path)?;
    let clamped = clamp_roi(source.cols(), source.rows(), roi_to_rect(roi)?)?;
    match_template_with_loaded(
        source,
        &template,
        clamped,
        threshold,
        (source.cols(), source.rows()),
    )
}

fn canonical_trigger_name(name: &str) -> Result<&'static str, HostError> {
    match name {
        "autoPick" | "AutoPick" => Ok("AutoPick"),
        "autoSkip" | "AutoSkip" => Ok("AutoSkip"),
        "autoEat" | "AutoEat" => Ok("AutoEat"),
        "autoFishing" | "AutoFishing" => Ok("AutoFishing"),
        "quickTeleport" | "QuickTeleport" => Ok("QuickTeleport"),
        other => Err(HostError::InvalidArgs(
            "tasks.setTrigger".into(),
            format!("不支持的触发器名称: {other}"),
        )),
    }
}

/// 将 Unix 秒数 + 时区偏移（分钟）格式化为 ISO 8601 字符串。
/// 基于 Howard Hinnant 的 civil_from_days 算法，无需引入额外日期库。
fn format_iso8601(unix_secs: i64, offset_minutes: i32) -> String {
    let offset_secs = offset_minutes as i64 * 60;
    let local_secs = unix_secs + offset_secs;
    let days = local_secs.div_euclid(86_400);
    let secs_of_day = local_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    let sign = if offset_minutes >= 0 { '+' } else { '-' };
    let abs_off = offset_minutes.unsigned_abs();
    let off_h = abs_off / 60;
    let off_m = abs_off % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{sign}{off_h:02}:{off_m:02}")
}

fn current_server_time_iso(offset_minutes: i32) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_iso8601(secs, offset_minutes)
}

async fn sleep_cancelable_async(cancel: &Arc<std::sync::atomic::AtomicBool>, ms: u64) -> Result<(), HostError> {
    let started = tokio::time::Instant::now();
    let total = Duration::from_millis(ms);
    loop {
        if cancel.load(Ordering::Acquire) {
            bgi_input::release_all_keys();
            return Err(HostError::Cancelled);
        }
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
    }
}

impl CoreHostKernel {
    fn resolve_frame_locked<'a>(
        guard: &'a std::collections::HashMap<u64, super::vision::ResourceEntry>,
        frame_id: u64,
    ) -> Result<(&'a CvImage, PixelRect, bool), HostError> {
        match guard.get(&frame_id).map(|e| &e.value) {
            Some(ResourceValue::Mat(mat)) => Ok((
                mat,
                PixelRect::new(0, 0, mat.cols().max(0) as u32, mat.rows().max(0) as u32),
                false,
            )),
            Some(ResourceValue::MatRoi { parent_id, rect }) => {
                let Some(super::vision::ResourceEntry {
                    value: ResourceValue::Mat(parent_mat),
                    ..
                }) = guard.get(parent_id)
                else {
                    return Err(HostError::Runtime("Mat".into(), "父 Mat 句柄已释放".into()));
                };
                Ok((parent_mat, *rect, true))
            }
            Some(_) => Err(HostError::InvalidArgs(
                "frameId".into(),
                "句柄不是图像帧".into(),
            )),
            None => Err(HostError::Runtime("frame".into(), "帧句柄已释放".into())),
        }
    }

    fn sync_op_impl(&self, op: NativeSyncOp) -> Result<HostValue, HostError> {
        // 日志、取消查询、释放按键、清理触发器在取消态下仍允许执行。
        let allow_when_cancelled = matches!(
            op,
            NativeSyncOp::LogWrite(_)
                | NativeSyncOp::SignalCheck
                | NativeSyncOp::InputReleaseAllKeys
                | NativeSyncOp::TasksClearTriggers
        );
        if !allow_when_cancelled && self.cancel.load(Ordering::Acquire) {
            return Err(HostError::Cancelled);
        }

        match op {
            NativeSyncOp::LogWrite(args) => {
                let level = match args.level {
                    ScriptLogLevel::Debug => LogLevel::Debug,
                    ScriptLogLevel::Info => LogLevel::Info,
                    ScriptLogLevel::Warn => LogLevel::Warn,
                    ScriptLogLevel::Error => LogLevel::Error,
                };
                self.log_pub.emit(level, "Script", args.message);
                Ok(Value::Null)
            }
            NativeSyncOp::SignalCheck => {
                let aborted = self.cancel.load(Ordering::Acquire);
                Ok(json!({
                    "aborted": aborted,
                    "reason": if aborted { Value::String("Cancelled".into()) } else { Value::Null },
                }))
            }
            NativeSyncOp::GameGetVersion => Ok(json!(env!("CARGO_PKG_VERSION"))),
            NativeSyncOp::GameGetMetrics => {
                if let Some(rt) = &self.runtime {
                    let m = *rt.metrics.lock().unwrap();
                    Ok(json!({ "width": m.width, "height": m.height, "dpiScale": m.dpi }))
                } else {
                    Ok(json!({ "width": 1920, "height": 1080, "dpiScale": 1.0 }))
                }
            }
            NativeSyncOp::GameSetMetrics(args) => {
                let runtime = self.runtime()?;
                let mut metrics = runtime.metrics.lock().unwrap();
                metrics.width = args.width.clamp(1, 16_384);
                metrics.height = args.height.clamp(1, 16_384);
                if let Some(dpi) = args.dpi_scale
                    && dpi.is_finite()
                    && dpi > 0.0
                {
                    metrics.dpi = dpi;
                }
                Ok(Value::Null)
            }
            NativeSyncOp::GameGetAvatars => {
                let names = self.runtime()?.avatar_names(self.cancel.clone())?;
                Ok(serde_json::to_value(names).unwrap_or_else(|_| json!([])))
            }
            NativeSyncOp::GameGetCameraOrientation => Ok(json!(self.minimap()?.camera_angle)),
            NativeSyncOp::GameGetServerTime => {
                let offset_minutes = self.notification_cfg.lock().unwrap().server_time_offset_minutes;
                Ok(Value::String(current_server_time_iso(offset_minutes)))
            }
            NativeSyncOp::CvCapture => {
                let mat = self.runtime()?.capture_mat(&self.cancel)?;
                let (w, h) = (mat.cols(), mat.rows());
                let id = self.alloc_resource("Mat", ResourceValue::Mat(mat));
                Ok(frame_meta_json(id, w, h, 0, 0))
            }
            NativeSyncOp::CvFrameCrop(args) => {
                let req = roi_to_rect(Some(args.roi))?;
                let (cropped, rect) = {
                    let guard = self.handles.lock().unwrap();
                    let (source, base, _is_roi) = Self::resolve_frame_locked(&guard, args.frame_id)?;
                    let clamped =
                        clamp_roi(base.width as i32, base.height as i32, req)?.ok_or_else(|| {
                            HostError::InvalidArgs("cv.frame.crop".into(), "裁剪区域无效".into())
                        })?;
                    let abs_rect = PixelRect::new(
                        base.x + clamped.x,
                        base.y + clamped.y,
                        clamped.width,
                        clamped.height,
                    );
                    let cropped = source.crop_clone(abs_rect).map_err(cv_runtime)?;
                    (cropped, clamped)
                };
                let id = self.alloc_resource("Mat", ResourceValue::Mat(cropped));
                Ok(frame_meta_json(
                    id,
                    rect.width as i32,
                    rect.height as i32,
                    rect.x as i32,
                    rect.y as i32,
                ))
            }
            NativeSyncOp::CvFrameOcr(args) => {
                let req = roi_to_rect(args.roi)?;
                let (roi_img, rel_rect) = {
                    let guard = self.handles.lock().unwrap();
                    let (source, base, _is_roi) = Self::resolve_frame_locked(&guard, args.frame_id)?;
                    let rel_rect = clamp_roi(base.width as i32, base.height as i32, req)?
                        .unwrap_or_else(|| PixelRect::new(0, 0, base.width, base.height));
                    let abs_rect = PixelRect::new(
                        base.x + rel_rect.x,
                        base.y + rel_rect.y,
                        rel_rect.width,
                        rel_rect.height,
                    );
                    // 仅深拷贝 OCR 目标 ROI 以释放 handles 锁。
                    let cropped = source.crop_clone(abs_rect).map_err(cv_runtime)?;
                    (cropped, rel_rect)
                };
                let mut result = self
                    .runtime()?
                    .cv_ocr
                    .ocr_script_mat(&roi_img, None)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                for item in &mut result.regions {
                    item.x += rel_rect.x as f32;
                    item.y += rel_rect.y as f32;
                }
                Ok(Value::Array(ocr_regions_to_json(result)))
            }
            NativeSyncOp::CvFrameFindTemplate(args) => {
                let runtime = self.runtime()?;
                // 先在 handles 锁外加载模板，避免跨锁顺序依赖。
                let template = load_template_cached(runtime, &self.project_dir, &args.template_path)?;
                let req = roi_to_rect(args.roi)?;
                let guard = self.handles.lock().unwrap();
                let (source, base, is_roi) = Self::resolve_frame_locked(&guard, args.frame_id)?;
                let rel_roi = clamp_roi(base.width as i32, base.height as i32, req)?;
                let abs_roi = if is_roi {
                    let rel = rel_roi.unwrap_or_else(|| PixelRect::new(0, 0, base.width, base.height));
                    Some(PixelRect::new(
                        base.x + rel.x,
                        base.y + rel.y,
                        rel.width,
                        rel.height,
                    ))
                } else {
                    rel_roi
                };
                let matched = match_template_with_loaded(
                    source,
                    &template,
                    abs_roi,
                    args.threshold,
                    (base.width as i32, base.height as i32),
                )?;
                let matched = translate_roi_match(matched, base, is_roi);
                drop(guard);
                Ok(template_match_to_json(&matched))
            }
            NativeSyncOp::CvOcr(args) => {
                let runtime = self.runtime()?;
                let source = runtime.capture_mat(&self.cancel)?;
                let roi = clamp_roi(source.cols(), source.rows(), roi_to_rect(args.roi)?)?;
                let result = runtime
                    .cv_ocr
                    .ocr_script_mat(&source, roi)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                Ok(Value::Array(ocr_regions_to_json(result)))
            }
            NativeSyncOp::CvFindText(args) => {
                let runtime = self.runtime()?;
                let source = runtime.capture_mat(&self.cancel)?;
                let roi = clamp_roi(source.cols(), source.rows(), roi_to_rect(args.roi)?)?;
                let result = runtime
                    .cv_ocr
                    .ocr_script_mat(&source, roi)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                let exact = args.exact.unwrap_or(false);
                let hits: Vec<Value> = result
                    .regions
                    .into_iter()
                    .filter(|item| {
                        if exact {
                            item.text.trim() == args.text.trim()
                        } else {
                            item.text.contains(&args.text)
                        }
                    })
                    .map(|item| {
                        json!({
                            "text": item.text,
                            "confidence": item.score as f64,
                            "bounds": {
                                "x": item.x.round() as i32,
                                "y": item.y.round() as i32,
                                "width": item.width.round() as i32,
                                "height": item.height.round() as i32,
                            },
                        })
                    })
                    .collect();
                Ok(Value::Array(hits))
            }
            NativeSyncOp::CvFindTemplate(args) => {
                let runtime = self.runtime()?;
                let source = runtime.capture_mat(&self.cancel)?;
                let matched = match_template_on_mat(
                    runtime,
                    &self.project_dir,
                    &source,
                    &args.template_path,
                    args.roi,
                    args.threshold,
                )?;
                Ok(template_match_to_json(&matched))
            }
            NativeSyncOp::InputKeyDown(args) => {
                let vk = parse_vk(&Value::String(args.key))?;
                bgi_input::key_down(vk);
                Ok(Value::Null)
            }
            NativeSyncOp::InputKeyUp(args) => {
                let vk = parse_vk(&Value::String(args.key))?;
                bgi_input::key_up(vk);
                Ok(Value::Null)
            }
            NativeSyncOp::InputKeyPress(args) => {
                let vk = parse_vk(&Value::String(args.key))?;
                bgi_input::key_tap(vk, 25);
                Ok(Value::Null)
            }
            NativeSyncOp::InputText(args) => {
                bgi_input::input_text(&args.text)
                    .map_err(|e| HostError::Runtime("input.inputText".into(), e))?;
                Ok(Value::Null)
            }
            NativeSyncOp::InputMoveMouseTo(args) => {
                let runtime = self.runtime()?;
                bgi_input::mouse_move_to_client(runtime.hwnd, args.x, args.y);
                Ok(Value::Null)
            }
            NativeSyncOp::InputMoveMouseBy(args) => {
                bgi_input::mouse_move_rel(args.dx, args.dy);
                Ok(Value::Null)
            }
            NativeSyncOp::InputClick(args) => {
                if let (Some(x), Some(y)) = (args.x, args.y) {
                    let runtime = self.runtime()?;
                    bgi_input::mouse_move_to_client(runtime.hwnd, x, y);
                }
                match args.button.unwrap_or(ScriptMouseButton::Left) {
                    ScriptMouseButton::Left => bgi_input::mouse_left_click(),
                    ScriptMouseButton::Right => bgi_input::mouse_right_click(),
                    ScriptMouseButton::Middle => {
                        bgi_input::mouse_middle_down();
                        bgi_input::mouse_middle_up();
                    }
                }
                Ok(Value::Null)
            }
            NativeSyncOp::InputMouseDown(args) => {
                match args.button.unwrap_or(ScriptMouseButton::Left) {
                    ScriptMouseButton::Left => bgi_input::mouse_left_down(),
                    ScriptMouseButton::Right => bgi_input::mouse_right_down(),
                    ScriptMouseButton::Middle => bgi_input::mouse_middle_down(),
                }
                Ok(Value::Null)
            }
            NativeSyncOp::InputMouseUp(args) => {
                match args.button.unwrap_or(ScriptMouseButton::Left) {
                    ScriptMouseButton::Left => bgi_input::mouse_left_up(),
                    ScriptMouseButton::Right => bgi_input::mouse_right_up(),
                    ScriptMouseButton::Middle => bgi_input::mouse_middle_up(),
                }
                Ok(Value::Null)
            }
            NativeSyncOp::InputScroll(args) => {
                bgi_input::mouse_wheel(args.delta);
                Ok(Value::Null)
            }
            NativeSyncOp::InputReleaseAllKeys => {
                bgi_input::release_all_keys();
                Ok(Value::Null)
            }
            NativeSyncOp::FsReadText(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                Ok(Value::String(text))
            }
            NativeSyncOp::FsWriteText(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                write_text(path, args.content)?;
                Ok(Value::Null)
            }
            NativeSyncOp::FsReadJson(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                let value: Value = serde_json::from_str(&text)
                    .map_err(|e| HostError::Io(format!("JSON 解析失败 {}: {e}", path.display())))?;
                Ok(value)
            }
            NativeSyncOp::FsWriteJson(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                let text = serde_json::to_string_pretty(&args.data)
                    .map_err(|e| HostError::InvalidArgs("fs.writeJson".into(), e.to_string()))?;
                write_text(path, text)?;
                Ok(Value::Null)
            }
            NativeSyncOp::FsExists(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                Ok(Value::Bool(path.exists()))
            }
            NativeSyncOp::FsListDir(args) => {
                let path = if args.path.is_empty() || args.path == "." {
                    std::fs::canonicalize(&self.project_dir)
                        .unwrap_or_else(|_| self.project_dir.clone())
                } else {
                    resolve_under_canonical(&self.project_dir, &args.path)?
                };
                if !path.is_dir() {
                    return Ok(Value::Array(Vec::new()));
                }
                let mut out = Vec::new();
                collect_dir_entries(
                    &self.project_dir,
                    &path,
                    args.recursive.unwrap_or(false),
                    &mut out,
                )?;
                Ok(Value::Array(out))
            }
            NativeSyncOp::FsRemove(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                if !path.exists() {
                    return Ok(Value::Bool(false));
                }
                if path.is_dir() {
                    if args.recursive.unwrap_or(false) {
                        std::fs::remove_dir_all(&path)
                    } else {
                        std::fs::remove_dir(&path)
                    }
                } else {
                    std::fs::remove_file(&path)
                }
                .map_err(|e| HostError::Io(format!("删除失败 {}: {e}", path.display())))?;
                Ok(Value::Bool(true))
            }
            NativeSyncOp::FsMkdir(args) => {
                let path = resolve_under_canonical(&self.project_dir, &args.path)?;
                std::fs::create_dir_all(&path)
                    .map_err(|e| HostError::Io(format!("创建目录失败 {}: {e}", path.display())))?;
                Ok(Value::Null)
            }
            NativeSyncOp::TasksSetTrigger(args) => {
                let canonical = canonical_trigger_name(&args.name)?;
                let mut map = self.native_triggers.lock().unwrap();
                if args.enabled {
                    if !map.contains_key(canonical) {
                        let lease = self
                            .runtime()?
                            .trigger_leases
                            .lease(canonical, Value::Null)
                            .map_err(|e| {
                                HostError::Runtime("tasks.setTrigger".into(), e.to_string())
                            })?;
                        map.insert(canonical.to_string(), lease);
                    }
                } else {
                    map.remove(canonical);
                }
                Ok(Value::Null)
            }
            NativeSyncOp::TasksClearTriggers => {
                self.native_triggers.lock().unwrap().clear();
                self.timers.lock().unwrap().clear();
                Ok(Value::Null)
            }
        }
    }

    fn async_op_impl(&self, op: NativeAsyncOp) -> HostFuture {
        let cancel = self.cancel.clone();
        let project_dir = self.project_dir.clone();
        let runtime = self.runtime.clone();
        let log_pub = self.log_pub.clone();
        let next_task_id = self.next_handle.fetch_add(1, Ordering::Relaxed);

        Box::pin(async move {
            if cancel.load(Ordering::Acquire) {
                bgi_input::release_all_keys();
                return Err(HostError::Cancelled);
            }

            match op {
                NativeAsyncOp::Sleep(args) => {
                    if let Some(rt) = runtime.as_ref() {
                        Self::ensure_game_focus(rt, &log_pub, &cancel).await?;
                    }
                    sleep_cancelable_async(&cancel, args.ms).await?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameGetUid => {
                    let rt = required_runtime(runtime)?;
                    let uid = run_blocking(move || Self::read_uid(rt, cancel)).await?;
                    Ok(if uid == 0 {
                        Value::Null
                    } else {
                        Value::String(uid.to_string())
                    })
                }
                NativeAsyncOp::GameReturnMainUi => {
                    let rt = required_runtime(runtime)?;
                    let res = run_blocking(move || Self::return_main_ui(rt, cancel)).await;
                    bgi_input::release_all_keys();
                    res?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameTeleport(args) => {
                    let rt = required_runtime(runtime)?;
                    run_blocking(move || {
                        let mut host = rt.pathing_host(next_task_id, cancel);
                        bgi_pathing::PathingHost::set_active_map(&mut host, "Teyvat");
                        let res = TpTask::teleport(&mut host, args.x, args.y);
                        bgi_input::release_all_keys();
                        res.map_err(|e| HostError::Runtime("game.teleport".into(), e))
                    })
                    .await?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameTeleportToStatue => {
                    let rt = required_runtime(runtime)?;
                    let res = run_blocking(move || Self::tp_to_statue(rt, cancel)).await;
                    bgi_input::release_all_keys();
                    res?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameSwitchParty(args) => {
                    let rt = required_runtime(runtime)?;
                    let res =
                        run_blocking(move || Self::switch_party(rt, cancel, args.name)).await;
                    bgi_input::release_all_keys();
                    Ok(Value::Bool(res?))
                }
                NativeAsyncOp::GameSwitchCharacter(args) => {
                    if !(1..=4).contains(&args.index) {
                        return Err(HostError::InvalidArgs(
                            "index".into(),
                            "角色序号必须为 1..4".into(),
                        ));
                    }
                    bgi_input::key_tap(0x30 + args.index as u16, 25);
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameSetBigMapZoomLevel(args) => {
                    let rt = required_runtime(runtime)?;
                    let res = run_blocking(move || {
                        Self::set_big_map_zoom_level(rt, cancel, args.level)
                    })
                    .await;
                    bgi_input::release_all_keys();
                    res?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameClickMapPoint(args) => {
                    let rt = required_runtime(runtime)?;
                    let res =
                        run_blocking(move || Self::click_map_point(rt, cancel, args.x, args.y))
                            .await;
                    bgi_input::release_all_keys();
                    res?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::GameRelogin => {
                    let rt = required_runtime(runtime)?;
                    let res = run_blocking(move || Self::relogin(rt, cancel)).await;
                    bgi_input::release_all_keys();
                    res?;
                    Ok(Value::Null)
                }
                NativeAsyncOp::CvWaitText(args) => {
                    let rt = required_runtime(runtime)?;
                    let timeout_ms = args.timeout_ms.unwrap_or(10_000);
                    let interval_ms = args.interval_ms.unwrap_or(200).max(20);
                    let retry_interval_ms = args.retry_interval_ms.unwrap_or(1_000).max(100);
                    let retry_vk = match args.retry_key.as_deref() {
                        Some(k) if !k.trim().is_empty() => {
                            Some(parse_vk(&Value::String(k.to_string()))?)
                        }
                        _ => None,
                    };
                    let exact = args.exact.unwrap_or(false);
                    let started = tokio::time::Instant::now();
                    let mut last_retry: Option<tokio::time::Instant> = None;

                    loop {
                        if cancel.load(Ordering::Acquire) {
                            bgi_input::release_all_keys();
                            return Err(HostError::Cancelled);
                        }
                        let rt_c = rt.clone();
                        let cancel_c = cancel.clone();
                        let roi = args.roi;
                        let target = args.text.clone();
                        let found = run_blocking(move || {
                            let source = rt_c.capture_mat(&cancel_c)?;
                            let clamped =
                                clamp_roi(source.cols(), source.rows(), roi_to_rect(roi)?)?;
                            let ocr = rt_c
                                .cv_ocr
                                .ocr_script_mat(&source, clamped)
                                .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                            let hit = ocr.regions.into_iter().find(|item| {
                                if exact {
                                    item.text.trim() == target.trim()
                                } else {
                                    item.text.contains(&target)
                                }
                            });
                            Ok(hit.map(|item| {
                                json!({
                                    "text": item.text,
                                    "confidence": item.score as f64,
                                    "bounds": {
                                        "x": item.x.round() as i32,
                                        "y": item.y.round() as i32,
                                        "width": item.width.round() as i32,
                                        "height": item.height.round() as i32,
                                    },
                                })
                            }))
                        })
                        .await?;

                        if let Some(hit) = found {
                            return Ok(hit);
                        }
                        if started.elapsed() >= Duration::from_millis(timeout_ms) {
                            return Err(HostError::Timeout);
                        }
                        if let Some(vk) = retry_vk {
                            let should_press = last_retry
                                .map(|t| t.elapsed() >= Duration::from_millis(retry_interval_ms))
                                .unwrap_or(true);
                            if should_press {
                                bgi_input::key_tap(vk, 25);
                                last_retry = Some(tokio::time::Instant::now());
                            }
                        }
                        sleep_cancelable_async(&cancel, interval_ms).await?;
                    }
                }
                NativeAsyncOp::CvWaitTemplate(args) => {
                    let rt = required_runtime(runtime)?;
                    let timeout_ms = args.timeout_ms.unwrap_or(10_000);
                    let interval_ms = args.interval_ms.unwrap_or(200).max(20);
                    let retry_interval_ms = args.retry_interval_ms.unwrap_or(1_000).max(100);
                    let retry_vk = match args.retry_key.as_deref() {
                        Some(k) if !k.trim().is_empty() => {
                            Some(parse_vk(&Value::String(k.to_string()))?)
                        }
                        _ => None,
                    };
                    let started = tokio::time::Instant::now();
                    let mut last_retry: Option<tokio::time::Instant> = None;

                    loop {
                        if cancel.load(Ordering::Acquire) {
                            bgi_input::release_all_keys();
                            return Err(HostError::Cancelled);
                        }
                        let rt_c = rt.clone();
                        let cancel_c = cancel.clone();
                        let project_c = project_dir.clone();
                        let tpl_path = args.template_path.clone();
                        let roi = args.roi;
                        let threshold = args.threshold;
                        let matched = run_blocking(move || {
                            let source = rt_c.capture_mat(&cancel_c)?;
                            let res = match_template_on_mat(
                                &rt_c,
                                &project_c,
                                &source,
                                &tpl_path,
                                roi,
                                threshold,
                            )?;
                            Ok(if res.exists {
                                Some(template_match_to_json(&res))
                            } else {
                                None
                            })
                        })
                        .await?;

                        if let Some(hit) = matched {
                            return Ok(hit);
                        }
                        if started.elapsed() >= Duration::from_millis(timeout_ms) {
                            return Err(HostError::Timeout);
                        }
                        if let Some(vk) = retry_vk {
                            let should_press = last_retry
                                .map(|t| t.elapsed() >= Duration::from_millis(retry_interval_ms))
                                .unwrap_or(true);
                            if should_press {
                                bgi_input::key_tap(vk, 25);
                                last_retry = Some(tokio::time::Instant::now());
                            }
                        }
                        sleep_cancelable_async(&cancel, interval_ms).await?;
                    }
                }
                NativeAsyncOp::PathingRunFile(args) => {
                    let path = resolve_under_canonical(&project_dir, &args.path)?;
                    let rt = required_runtime(runtime)?;
                    run_blocking(move || {
                        let (_, task) = bgi_pathing::load_path_file(&path)
                            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                        let total = task.positions.len();
                        let name = path.display().to_string();
                        let mut host = rt.pathing_host(next_task_id, cancel);
                        let res = PathExecutor::run(&mut host, &name, &task);
                        bgi_input::release_all_keys();
                        match res {
                            Ok(()) => Ok(json!({
                                "completed": true,
                                "reachedIndex": total,
                                "totalPositions": total,
                            })),
                            Err(e) => Err(HostError::Runtime("pathing.runFile".into(), e)),
                        }
                    })
                    .await
                }
                NativeAsyncOp::PathingRunData(args) => {
                    let task: PathingTaskFile = serde_json::from_value(args.data)
                        .map_err(|e| HostError::InvalidArgs("pathing.runData".into(), e.to_string()))?;
                    let rt = required_runtime(runtime)?;
                    run_blocking(move || {
                        let total = task.positions.len();
                        let mut host = rt.pathing_host(next_task_id, cancel);
                        let res = PathExecutor::run(&mut host, "JS v2 pathing.runData", &task);
                        bgi_input::release_all_keys();
                        match res {
                            Ok(()) => Ok(json!({
                                "completed": true,
                                "reachedIndex": total,
                                "totalPositions": total,
                            })),
                            Err(e) => Err(HostError::Runtime("pathing.runData".into(), e)),
                        }
                    })
                    .await
                }
                NativeAsyncOp::TasksRun(args) => {
                    let rt = required_runtime(runtime)?;
                    let cfg_val = args.options.unwrap_or(Value::Null);
                    let log_pub_clone = log_pub.clone();
                    match args.name.as_str() {
                        "autoFight" | "AutoFight" => {
                            let strategy = cfg_val
                                .get("strategyPath")
                                .or_else(|| cfg_val.get("CombatStrategyPath"))
                                .or_else(|| cfg_val.get("strategy"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let timeout_secs = cfg_val
                                .get("timeoutSecs")
                                .or_else(|| cfg_val.get("timeout"))
                                .and_then(Value::as_u64)
                                .unwrap_or(120);
                            run_blocking(move || {
                                bgi_input::focus_window(rt.hwnd);
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res = crate::fight_host::run_standalone_fight(
                                    &mut host,
                                    &strategy,
                                    timeout_secs,
                                );
                                bgi_input::release_all_keys();
                                res.map_err(|e| HostError::Runtime("tasks.run(autoFight)".into(), e))?;
                                Ok(json!({ "completed": true }))
                            })
                            .await
                        }
                        "autoDomain" | "AutoDomain" => {
                            let cfg = bgi_control::AutoDomainConfig {
                                domain_name: cfg_val
                                    .get("domainName")
                                    .or_else(|| cfg_val.get("DomainName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("rounds")
                                    .or_else(|| cfg_val.get("DomainRoundNum"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                party_name: cfg_val
                                    .get("partyName")
                                    .or_else(|| cfg_val.get("PartyName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                strategy: cfg_val
                                    .get("strategy")
                                    .or_else(|| cfg_val.get("CombatStrategyPath"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                prefer_condensed: cfg_val
                                    .get("preferCondensed")
                                    .or_else(|| cfg_val.get("SpecifyResinUse"))
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                                ..Default::default()
                            };
                            run_blocking(move || {
                                let assets_dir = rt.assets_dir.clone();
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res = crate::domain_leyline::run_auto_domain(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                );
                                bgi_input::release_all_keys();
                                let done = res.map_err(|e| {
                                    HostError::Runtime("tasks.run(autoDomain)".into(), e)
                                })?;
                                Ok(json!({ "completed": true, "data": done }))
                            })
                            .await
                        }
                        "autoLeyLineOutcrop" | "AutoLeyLineOutcrop" => {
                            let cfg = bgi_control::AutoLeyLineConfig {
                                country: cfg_val
                                    .get("country")
                                    .or_else(|| cfg_val.get("Country"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("蒙德")
                                    .to_string(),
                                ley_line_type: cfg_val
                                    .get("type")
                                    .or_else(|| cfg_val.get("LeyLineOutcropType"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("启示之花")
                                    .to_string(),
                                count: cfg_val
                                    .get("count")
                                    .or_else(|| cfg_val.get("Count"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                strategy: cfg_val
                                    .get("strategy")
                                    .or_else(|| cfg_val.get("StrategyName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                timeout_secs: 120,
                                prefer_condensed: true,
                            };
                            run_blocking(move || {
                                let assets_dir = rt.assets_dir.clone();
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res = crate::domain_leyline::run_auto_ley_line(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                );
                                bgi_input::release_all_keys();
                                let done = res.map_err(|e| {
                                    HostError::Runtime("tasks.run(autoLeyLineOutcrop)".into(), e)
                                })?;
                                Ok(json!({ "completed": true, "data": done }))
                            })
                            .await
                        }
                        "autoBoss" | "AutoBoss" => {
                            let cfg = bgi_control::AutoBossConfig {
                                boss_name: cfg_val
                                    .get("bossName")
                                    .or_else(|| cfg_val.get("BossName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("急冻树")
                                    .to_string(),
                                strategy: cfg_val
                                    .get("strategy")
                                    .or_else(|| cfg_val.get("StrategyName"))
                                    .or_else(|| cfg_val.get("CombatStrategyPath"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("rounds")
                                    .or_else(|| cfg_val.get("RunCount"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                ..Default::default()
                            };
                            run_blocking(move || {
                                let assets_dir = rt.assets_dir.clone();
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res = crate::daily_suite::run_auto_boss(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                );
                                bgi_input::release_all_keys();
                                let done = res.map_err(|e| {
                                    HostError::Runtime("tasks.run(autoBoss)".into(), e)
                                })?;
                                Ok(json!({ "completed": true, "data": done }))
                            })
                            .await
                        }
                        "autoStygianOnslaught" | "AutoStygianOnslaught" => {
                            let cfg = bgi_control::AutoStygianConfig {
                                strategy: cfg_val
                                    .get("strategy")
                                    .or_else(|| cfg_val.get("CombatStrategyPath"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("rounds")
                                    .or_else(|| cfg_val.get("Rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                prefer_condensed: cfg_val
                                    .get("preferCondensed")
                                    .or_else(|| cfg_val.get("PreferCondensed"))
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                            };
                            run_blocking(move || {
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res = crate::daily_suite::run_auto_stygian(&mut host, &cfg);
                                bgi_input::release_all_keys();
                                let done = res.map_err(|e| {
                                    HostError::Runtime("tasks.run(autoStygianOnslaught)".into(), e)
                                })?;
                                Ok(json!({ "completed": true, "data": done }))
                            })
                            .await
                        }
                        "autoMusicGame" | "AutoMusicGame" => {
                            let cfg = bgi_control::AutoMusicGameConfig::default();
                            run_blocking(move || {
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res =
                                    crate::daily_suite::run_auto_music_game(&mut host, &cfg);
                                bgi_input::release_all_keys();
                                res.map_err(|e| {
                                    HostError::Runtime("tasks.run(autoMusicGame)".into(), e)
                                })?;
                                Ok(json!({ "completed": true }))
                            })
                            .await
                        }
                        "useRedemptionCode" | "UseRedemptionCode" => {
                            let codes_text = if let Some(s) = cfg_val.as_str() {
                                s.to_string()
                            } else if let Some(arr) = cfg_val.as_array() {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            } else {
                                cfg_val
                                    .get("codes")
                                    .or_else(|| cfg_val.get("Codes"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string()
                            };
                            let cfg = bgi_control::UseRedeemCodeConfig { codes_text };
                            run_blocking(move || {
                                let mut host = rt.pathing_host(next_task_id, cancel);
                                let res =
                                    crate::daily_suite::run_use_redeem_code(&mut host, &cfg);
                                bgi_input::release_all_keys();
                                let done = res.map_err(|e| {
                                    HostError::Runtime("tasks.run(useRedemptionCode)".into(), e)
                                })?;
                                Ok(json!({ "completed": true, "data": done }))
                            })
                            .await
                        }
                        "autoArtifactSalvage" | "AutoArtifactSalvage" => {
                            let max_star = cfg_val
                                .get("star")
                                .or_else(|| cfg_val.get("Star"))
                                .and_then(Value::as_u64)
                                .unwrap_or(4)
                                .clamp(1, 4) as u8;
                            run_blocking(move || {
                                let res = crate::quick_tasks::run_artifact_salvage_execute(
                                    rt.hwnd,
                                    rt.mode,
                                    &rt.capturer,
                                    &rt.pool,
                                    &rt.cv_ocr,
                                    &cancel,
                                    max_star,
                                    &log_pub_clone,
                                );
                                bgi_input::release_all_keys();
                                res.map_err(|e| {
                                    HostError::Runtime("tasks.run(autoArtifactSalvage)".into(), e)
                                })?;
                                Ok(json!({ "completed": true }))
                            })
                            .await
                        }
                        "quickSereniteaPot" | "QuickSereniteaPot" => {
                            run_blocking(move || {
                                let res = crate::quick_tasks::run_quick_serenitea_pot(
                                    rt.hwnd,
                                    rt.mode,
                                    &rt.capturer,
                                    &rt.pool,
                                    &rt.cv_ocr,
                                    &cancel,
                                    &log_pub_clone,
                                );
                                bgi_input::release_all_keys();
                                res.map_err(|e| {
                                    HostError::Runtime("tasks.run(quickSereniteaPot)".into(), e)
                                })?;
                                Ok(json!({ "completed": true }))
                            })
                            .await
                        }
                        "autoGeniusInvokation" | "AutoGeniusInvokation" | "autoWood"
                        | "AutoWood" => Err(HostError::Runtime(
                            format!("tasks.run({})", args.name),
                            "该独立任务执行器尚未接入 CoreHostKernel".into(),
                        )),
                        other => Err(HostError::InvalidArgs(
                            "tasks.run".into(),
                            format!("未知任务名称: {other}"),
                        )),
                    }
                }
            }
        })
    }
}

impl NativeHostKernel for CoreHostKernel {
    fn sync_op(&self, op: NativeSyncOp) -> Result<HostValue, HostError> {
        self.sync_op_impl(op)
    }

    fn async_op(&self, op: NativeAsyncOp) -> HostFuture {
        self.async_op_impl(op)
    }

    fn drop_handle(&self, handle: HostHandle) {
        self.handles.lock().unwrap().remove(&handle.id);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}
