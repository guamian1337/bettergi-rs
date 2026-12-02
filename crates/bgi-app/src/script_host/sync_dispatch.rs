#[allow(unused_imports)]
use super::*;

impl CoreHostKernel {
    pub(super) fn sync_call_impl(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        let name = canonical_method(method);
        if self.cancel.load(Ordering::Acquire)
            && !matches!(
                name.as_str(),
                "log.info"
                    | "log.warn"
                    | "log.error"
                    | "log.debug"
                    | "htmlMask.close"
                    | "htmlMask.closeAll"
                    | "dispatcher.clearAllTriggers"
                    | "cts.cancel"
                    | "cts.dispose"
            )
        {
            return Err(HostError::Cancelled);
        }
        if let Some(routed) = self.router.dispatch_sync(&name, args.clone()) {
            return routed;
        }
        match name.as_str() {
            "log.info" | "log.warn" | "log.error" | "log.debug" => {
                let message = Self::arg_str(&args, 0)?;
                let level = match name.as_str() {
                    "log.warn" => LogLevel::Warn,
                    "log.error" => LogLevel::Error,
                    "log.debug" => LogLevel::Debug,
                    _ => LogLevel::Info,
                };
                self.log_calls.fetch_add(1, Ordering::Relaxed);
                self.log_pub.emit(level, "Script", message);
                Ok(Value::Null)
            }
            "notification.send" | "notification.error" => {
                let title = Self::arg_str(&args, 0)?;
                let message = args.get(1).and_then(Value::as_str).unwrap_or("");
                let text = if message.is_empty() {
                    title
                } else {
                    format!("{title}: {message}")
                };
                let is_err = name == "notification.error";
                let level = if is_err {
                    LogLevel::Error
                } else {
                    LogLevel::Info
                };
                self.log_pub.emit(level, "Notification", &text);

                let cfg = self.notification_cfg.lock().unwrap().clone();
                if cfg.js_notification_enabled && self.allow_js_notification {
                    let lower = text.to_ascii_lowercase();
                    let bad_content = text.chars().count() > 500
                        || lower.contains("<script>")
                        || lower.contains("http://")
                        || lower.contains("https://");
                    if bad_content {
                        self.log_pub
                            .emit(LogLevel::Warn, "Notification", format!("JS 通知内容被安全拦截: {text}"));
                        return Ok(Value::Bool(false));
                    }
                    let allowed_rate = {
                        let now = Instant::now();
                        let mut q = self.notify_times.lock().unwrap();
                        while q.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
                            q.pop_front();
                        }
                        if q.len() >= 5 {
                            false
                        } else {
                            q.push_back(now);
                            true
                        }
                    };
                    if !allowed_rate {
                        self.log_pub
                            .emit(LogLevel::Warn, "Notification", "JS 通知超过每分钟 5 条限流，已拦截");
                        return Ok(Value::Bool(false));
                    }
                    let event = if is_err { "JsError" } else { "JsCustom" };
                    let result = if is_err { "Error" } else { "Success" };
                    crate::notifier::notify_async(
                        cfg,
                        self.log_pub.clone(),
                        crate::notifier::NotificationPayload::new(event, result, text),
                    );
                }
                Ok(Value::Bool(true))
            }
            "serverTime.getServerTimeZoneOffset" => {
                let offset_ms = self.notification_cfg.lock().unwrap().server_time_offset_minutes as i64 * 60_000;
                Ok(json!(offset_ms))
            }
            "mask.addText" => {
                let group = Self::arg_str(&args, 0)?;
                let x = Self::arg_f64(&args, 1)? as f32;
                let y = Self::arg_f64(&args, 2)? as f32;
                let text = Self::arg_str(&args, 3)?;
                let size = args.get(4).and_then(Value::as_f64).unwrap_or(16.0) as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Text {
                        text,
                        origin: bgi_mask::Pt::new(x, y),
                        style: Some(bgi_mask::TextStyle {
                            fg: Some(bgi_mask::Rgba::WHITE),
                            bg: Some(bgi_mask::Rgba::new(15, 23, 42, 180)),
                            font_size_px: Some(size.max(8.0)),
                            numeric: false,
                        }),
                    },
                );
                Ok(Value::Null)
            }
            "mask.addRect" => {
                let group = Self::arg_str(&args, 0)?;
                let x = Self::arg_f64(&args, 1)? as f32;
                let y = Self::arg_f64(&args, 2)? as f32;
                let w = Self::arg_f64(&args, 3)? as f32;
                let h = Self::arg_f64(&args, 4)? as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Rect {
                        bounds: bgi_mask::RectPx::new(x, y, w, h),
                        stroke: Some(bgi_mask::Stroke::new(
                            bgi_mask::Rgba::new(56, 189, 248, 220),
                            2.0,
                        )),
                    },
                );
                Ok(Value::Null)
            }
            "mask.addCircle" => {
                let group = Self::arg_str(&args, 0)?;
                let x = Self::arg_f64(&args, 1)? as f32;
                let y = Self::arg_f64(&args, 2)? as f32;
                let r = args.get(3).and_then(Value::as_f64).unwrap_or(6.0) as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Circle {
                        center: bgi_mask::Pt::new(x, y),
                        radius_px: r.max(1.0),
                        fill: Some(bgi_mask::Rgba::new(245, 158, 11, 140)),
                        stroke: Some(bgi_mask::Stroke::new(bgi_mask::Rgba::WHITE, 1.5)),
                    },
                );
                Ok(Value::Null)
            }
            "mask.addLine" => {
                let group = Self::arg_str(&args, 0)?;
                let x1 = Self::arg_f64(&args, 1)? as f32;
                let y1 = Self::arg_f64(&args, 2)? as f32;
                let x2 = Self::arg_f64(&args, 3)? as f32;
                let y2 = Self::arg_f64(&args, 4)? as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Line {
                        from: bgi_mask::Pt::new(x1, y1),
                        to: bgi_mask::Pt::new(x2, y2),
                        stroke: Some(bgi_mask::Stroke::new(
                            bgi_mask::Rgba::new(74, 222, 128, 220),
                            2.0,
                        )),
                    },
                );
                Ok(Value::Null)
            }
            "mask.setHtml" => {
                let group = Self::arg_str(&args, 0)?;
                let html = Self::arg_str(&args, 1)?;
                crate::overlay_features::js_mask_set_html(&group, &html);
                Ok(Value::Null)
            }
            "mask.clear" => {
                let group = Self::arg_str(&args, 0)?;
                crate::overlay_features::js_mask_clear(&group);
                Ok(Value::Null)
            }
            "htmlMask.show" => {
                let url_or_path = Self::arg_str(&args, 0)?;
                let requested_id = args
                    .get(1)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let target_hwnd = self.runtime.as_ref().map(|r| r.hwnd).unwrap_or(0);
                let id = crate::html_mask_host::show_window(
                    &url_or_path,
                    requested_id,
                    &self.project_dir,
                    target_hwnd,
                    self.log_pub.clone(),
                )
                .map_err(|e| HostError::Runtime("htmlMask.show".into(), e))?;
                let mut tracked = self.html_windows.lock().unwrap();
                if !tracked.contains(&id) {
                    tracked.push(id.clone());
                }
                Ok(Value::String(id))
            }
            "htmlMask.close" => {
                let id = Self::arg_str(&args, 0)?;
                let closed = crate::html_mask_host::close_window(&id);
                self.html_windows.lock().unwrap().retain(|w| w != &id);
                Ok(Value::Bool(closed))
            }
            "htmlMask.closeAll" => {
                for id in crate::html_mask_host::get_window_ids() {
                    crate::html_mask_host::close_window(&id);
                }
                self.html_windows.lock().unwrap().clear();
                Ok(Value::Null)
            }
            "htmlMask.getWindowIds" => {
                Ok(json!(crate::html_mask_host::get_window_ids()))
            }
            "htmlMask.exists" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(Value::Bool(crate::html_mask_host::exists(&id)))
            }
            "htmlMask.setClickThrough" => {
                let id = Self::arg_str(&args, 0)?;
                let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(true);
                crate::html_mask_host::set_click_through(&id, enabled)
                    .map_err(|e| HostError::Runtime("htmlMask.setClickThrough".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.getClickThrough" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(Value::Bool(crate::html_mask_host::get_click_through(&id)))
            }
            "htmlMask.toggleClickThrough" => {
                let id = Self::arg_str(&args, 0)?;
                let state = crate::html_mask_host::toggle_click_through(&id)
                    .map_err(|e| HostError::Runtime("htmlMask.toggleClickThrough".into(), e))?;
                Ok(Value::Bool(state))
            }
            "htmlMask.send" => {
                let id = Self::arg_str(&args, 0)?;
                let url = Self::arg_str(&args, 1)?;
                let data = args.get(2).and_then(Value::as_str).unwrap_or("{}");
                crate::html_mask_host::send_to_html(&id, &url, data)
                    .map_err(|e| HostError::Runtime("htmlMask.send".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.respond" => {
                let id = Self::arg_str(&args, 0)?;
                let request_id = Self::arg_str(&args, 1)?;
                let data = args.get(2).and_then(Value::as_str).unwrap_or("{}");
                crate::html_mask_host::respond_to_html(&id, &request_id, data)
                    .map_err(|e| HostError::Runtime("htmlMask.respond".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.poll" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(match crate::html_mask_host::poll_from_html(&id) {
                    Some(msg) => Value::String(msg),
                    None => Value::Null,
                })
            }
            "htmlMask.pollAll" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(Value::String(crate::html_mask_host::poll_all_from_html(&id)))
            }
            "keyDown" | "keyUp" | "keyPress" => {
                let vk = parse_vk(Self::arg(&args, 0)?)?;
                match name.as_str() {
                    "keyDown" => bgi_input::key_down(vk),
                    "keyUp" => bgi_input::key_up(vk),
                    _ => {
                        tracing::debug!(target: "bgi::script", vk, "JS keyPress");
                        bgi_input::key_tap(vk, 25);
                    }
                }
                Ok(Value::Null)
            }
            "click" => {
                if args.len() >= 2 && !args[0].is_null() && !args[1].is_null() {
                    self.click_client(
                        Self::arg_i64(&args, 0)? as i32,
                        Self::arg_i64(&args, 1)? as i32,
                    )?;
                } else {
                    bgi_input::mouse_left_click();
                }
                Ok(Value::Null)
            }
            "leftButtonClick" => {
                bgi_input::mouse_left_click();
                Ok(Value::Null)
            }
            "leftButtonDown" => {
                bgi_input::mouse_left_down();
                Ok(Value::Null)
            }
            "leftButtonUp" => {
                bgi_input::mouse_left_up();
                Ok(Value::Null)
            }
            "rightButtonClick" => {
                bgi_input::mouse_right_click();
                Ok(Value::Null)
            }
            "rightButtonDown" => {
                bgi_input::mouse_right_down();
                Ok(Value::Null)
            }
            "rightButtonUp" => {
                bgi_input::mouse_right_up();
                Ok(Value::Null)
            }
            "middleButtonClick" => {
                bgi_input::mouse_middle_down();
                bgi_input::mouse_middle_up();
                Ok(Value::Null)
            }
            "middleButtonDown" => {
                bgi_input::mouse_middle_down();
                Ok(Value::Null)
            }
            "middleButtonUp" => {
                bgi_input::mouse_middle_up();
                Ok(Value::Null)
            }
            "getVersion" => Ok(json!(env!("CARGO_PKG_VERSION"))),
            "moveMouseBy" => {
                bgi_input::mouse_move_rel(
                    Self::arg_i64(&args, 0)? as i32,
                    Self::arg_i64(&args, 1)? as i32,
                );
                Ok(Value::Null)
            }
            "moveMouseTo" => {
                let runtime = self.runtime()?;
                bgi_input::mouse_move_to_client(
                    runtime.hwnd,
                    Self::arg_i64(&args, 0)? as i32,
                    Self::arg_i64(&args, 1)? as i32,
                );
                Ok(Value::Null)
            }
            "verticalScroll" => {
                bgi_input::mouse_wheel(Self::arg_i64(&args, 0)? as i32);
                Ok(Value::Null)
            }
            "inputText" => {
                let text = Self::arg_str(&args, 0)?;
                bgi_input::input_text(&text)
                    .map_err(|e| HostError::Runtime("inputText".into(), e))?;
                Ok(Value::Null)
            }
            "setGameMetrics" => {
                let runtime = self.runtime()?;
                let mut metrics = runtime.metrics.lock().unwrap();
                if args.len() >= 2 {
                    metrics.width = Self::arg_u64(&args, 0)?.clamp(1, 16384) as u32;
                    metrics.height = Self::arg_u64(&args, 1)?.clamp(1, 16384) as u32;
                    metrics.dpi = args.get(2).and_then(value_f64).unwrap_or(1.0);
                } else if let Some(value) = args.first() {
                    metrics.width =
                        value.get("width").and_then(Value::as_u64).unwrap_or(1920) as u32;
                    metrics.height =
                        value.get("height").and_then(Value::as_u64).unwrap_or(1080) as u32;
                    metrics.dpi = value.get("dpi").and_then(value_f64).unwrap_or(1.0);
                }
                Ok(Value::Null)
            }
            "getGameMetrics" => {
                if let Some(rt) = &self.runtime {
                    let metrics = *rt.metrics.lock().unwrap();
                    Ok(json!({"width": metrics.width, "height": metrics.height, "dpi": metrics.dpi}))
                } else {
                    Ok(json!({"width": 1920, "height": 1080, "dpi": 1.0}))
                }
            }
            "getAvatars" => {
                let names = self.runtime()?.avatar_names(self.cancel.clone())?;
                Ok(serde_json::to_value(names).unwrap_or_else(|_| json!([])))
            }
            "file.readTextSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                Ok(Value::String(text))
            }
            "file.writeTextSync" => {
                write_text(
                    self.resolve_path(&Self::arg_str(&args, 0)?)?,
                    Self::arg_str(&args, 1)?,
                )?;
                Ok(Value::Bool(true))
            }
            "file.readPathSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                if !path.is_dir() {
                    return Ok(Value::Array(Vec::new()));
                }
                let mut files: Vec<String> = Vec::new();
                let mut dirs: Vec<String> = Vec::new();
                for entry in std::fs::read_dir(&path).map_err(|e| HostError::Io(e.to_string()))? {
                    let entry = entry.map_err(|e| HostError::Io(e.to_string()))?;
                    let full = entry.path();
                    let relative = full
                        .strip_prefix(&self.project_dir)
                        .map_err(|_| HostError::Io(format!("目录项越界: {}", full.display())))?;
                    // C# LimitedFile.ReadPathSync 用 Path.GetRelativePath（Windows 下反斜杠分隔）
                    // 且先文件后目录；脚本按反斜杠比较路径、split('\\') 取文件名，保持一致。
                    let text = relative.to_string_lossy().to_string();
                    if full.is_dir() {
                        dirs.push(text);
                    } else {
                        files.push(text);
                    }
                }
                files.sort();
                dirs.sort();
                files.extend(dirs);
                Ok(Value::Array(files.into_iter().map(Value::String).collect()))
            }
            "file.isFolder" | "file.isFile" | "file.isExists" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let exists = path.exists();
                let matched = match name.as_str() {
                    "file.isFolder" => exists && path.is_dir(),
                    "file.isFile" => exists && path.is_file(),
                    _ => exists,
                };
                Ok(Value::Bool(matched))
            }
            "file.createDirectory" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                std::fs::create_dir_all(&path).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.deletePathSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                }
                .map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.renamePathSync" => {
                let from = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let to = self.resolve_path(&Self::arg_str(&args, 1)?)?;
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| HostError::Io(e.to_string()))?;
                }
                std::fs::rename(from, to).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.readImageMatSync"
            | "file.readImageMatWithResizeSync"
            | "file.readImageWithResizeSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                // cv::imread 在 Windows 上按 ANSI 代码页解释路径，脚本 assets 里的中文
                // 文件名（如 拾取滚轮.png）会被读成乱码而找不到；C# 版用 File.OpenRead
                // 读字节再 Mat.FromStream 绕开，这里同样自己读字节后 imdecode。
                let bytes = std::fs::read(&path)
                    .map_err(|e| HostError::Io(format!("无法读取图片 {}: {e}", path.display())))?;
                let mut mat = imgcodecs::imdecode(
                    &opencv::core::Vector::<u8>::from_slice(&bytes),
                    imgcodecs::IMREAD_COLOR,
                )
                .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?;
                if mat.empty() {
                    return Err(HostError::Io(format!("无法读取图片: {}", path.display())));
                }
                if name != "file.readImageMatSync" {
                    let width = Self::arg_i64(&args, 1)?.clamp(1, 16384) as i32;
                    let height = Self::arg_i64(&args, 2)?.clamp(1, 16384) as i32;
                    let mut resized = Mat::default();
                    imgproc::resize(
                        &mat,
                        &mut resized,
                        Size::new(width, height),
                        0.0,
                        0.0,
                        imgproc::INTER_AREA,
                    )
                    .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?;
                    mat = resized;
                }
                Ok(self.alloc_mat("Mat", mat))
            }
            "file.writeImageSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let mat = self.clone_mat(Self::arg(&args, 1)?)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| HostError::Io(e.to_string()))?;
                }
                // 与 readImageMatSync 对称：imwrite 同样按 ANSI 代码页解释路径，
                // 先编码到内存缓冲，再用 std::fs（走 CreateFileW，支持中文路径）写盘。
                let ext = path
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_else(|| ".png".to_string());
                let mut buf = opencv::core::Vector::<u8>::new();
                if !imgcodecs::imencode_def(&ext, &mat, &mut buf)
                    .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?
                {
                    return Err(HostError::Runtime(
                        "Mat".into(),
                        format!("图片编码失败: {}", path.display()),
                    ));
                }
                std::fs::write(&path, buf.as_slice())
                    .map_err(|e| HostError::Io(format!("无法写入图片 {}: {e}", path.display())))?;
                Ok(Value::Bool(true))
            }
            "captureGameRegion" => {
                let mat = self.runtime()?.capture_mat(&self.cancel)?;
                Ok(self.alloc_mat("ImageRegion", mat))
            }
            "imageRegion.new" => {
                let mat = self.clone_mat(Self::arg(&args, 0)?)?;
                let x = args.get(1).and_then(value_f64).unwrap_or(0.0).round() as i32;
                let y = args.get(2).and_then(value_f64).unwrap_or(0.0).round() as i32;
                Ok(self.alloc_mat_at("ImageRegion", mat, x, y))
            }
            "mat.new" => {
                if args.is_empty() {
                    return Ok(self.alloc_mat("Mat", Mat::default()));
                }
                let parent_id = Self::handle_id(Self::arg(&args, 0)?)?;
                let rect = parse_roi(&args, 1)?.ok_or_else(|| {
                    HostError::InvalidArgs("Mat.new".into(), "缺少有效 ROI 矩形".into())
                })?;
                let id = self.alloc_resource("Mat", ResourceValue::MatRoi { parent_id, rect });
                Ok(json!({
                    "$handle": id,
                    "$kind": "Mat",
                    "x": rect.x,
                    "y": rect.y,
                    "width": rect.width,
                    "height": rect.height,
                    "cols": rect.width,
                    "rows": rect.height,
                }))
            }
            "mat.setTo" => {
                let target_id = Self::handle_id(Self::arg(&args, 0)?)?;
                let scalar = parse_scalar(Self::arg(&args, 1)?);
                let mut guard = self.handles.lock().unwrap();
                let roi_info = match guard.get(&target_id).map(|e| &e.value) {
                    Some(ResourceValue::MatRoi { parent_id, rect }) => Some((*parent_id, *rect)),
                    Some(ResourceValue::Mat(_)) => None,
                    _ => {
                        return Err(HostError::Runtime(
                            "mat.setTo".into(),
                            "目标句柄不是有效的 Mat".into(),
                        ));
                    }
                };
                if let Some((parent_id, rect)) = roi_info {
                    let Some(ResourceEntry {
                        value: ResourceValue::Mat(parent_mat),
                        ..
                    }) = guard.get_mut(&parent_id)
                    else {
                        return Err(HostError::Runtime(
                            "mat.setTo".into(),
                            "父 Mat 句柄已释放".into(),
                        ));
                    };
                    let mut sub = Mat::roi_mut(parent_mat, rect).map_err(cv_runtime)?;
                    sub.set_to(&scalar, &no_array()).map_err(cv_runtime)?;
                } else if let Some(ResourceEntry {
                    value: ResourceValue::Mat(mat),
                    ..
                }) = guard.get_mut(&target_id)
                {
                    mat.set_to(&scalar, &no_array()).map_err(cv_runtime)?;
                }
                Ok(Value::Null)
            }
            "cv2.cvtColor" => {
                let src = self.clone_mat(Self::arg(&args, 0)?)?;
                let dst_id = Self::handle_id(Self::arg(&args, 1)?)?;
                let code = Self::arg_i64(&args, 2)? as i32;
                let mut dst = Mat::default();
                imgproc::cvt_color(&src, &mut dst, code, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT)
                    .map_err(cv_runtime)?;
                let (cols, rows) = (dst.cols(), dst.rows());
                let mut guard = self.handles.lock().unwrap();
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.inRange" => {
                let src = self.clone_mat(Self::arg(&args, 0)?)?;
                let lower = parse_scalar(Self::arg(&args, 1)?);
                let upper = parse_scalar(Self::arg(&args, 2)?);
                let dst_id = Self::handle_id(Self::arg(&args, 3)?)?;
                let mut dst = Mat::default();
                opencv::core::in_range(&src, &lower, &upper, &mut dst).map_err(cv_runtime)?;
                let (cols, rows) = (dst.cols(), dst.rows());
                let mut guard = self.handles.lock().unwrap();
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.getStructuringElement" => {
                let shape = Self::arg_i64(&args, 0)? as i32;
                let size_val = Self::arg(&args, 1)?;
                let w = size_val
                    .get("width")
                    .or_else(|| size_val.get("Width"))
                    .and_then(value_f64)
                    .unwrap_or(3.0)
                    .round() as i32;
                let h = size_val
                    .get("height")
                    .or_else(|| size_val.get("Height"))
                    .and_then(value_f64)
                    .unwrap_or(3.0)
                    .round() as i32;
                let kernel = imgproc::get_structuring_element(
                    shape,
                    Size::new(w.max(1), h.max(1)),
                    Point::new(-1, -1),
                )
                .map_err(cv_runtime)?;
                Ok(self.alloc_mat("Mat", kernel))
            }
            "cv2.morphologyEx" => {
                let src = self.clone_mat(Self::arg(&args, 0)?)?;
                let dst_id = Self::handle_id(Self::arg(&args, 1)?)?;
                let op = Self::arg_i64(&args, 2)? as i32;
                let kernel = self.clone_mat(Self::arg(&args, 3)?)?;
                let mut dst = Mat::default();
                imgproc::morphology_ex(
                    &src,
                    &mut dst,
                    op,
                    &kernel,
                    Point::new(-1, -1),
                    1,
                    BORDER_CONSTANT,
                    imgproc::morphology_default_border_value().map_err(cv_runtime)?,
                )
                .map_err(cv_runtime)?;
                let (cols, rows) = (dst.cols(), dst.rows());
                let mut guard = self.handles.lock().unwrap();
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.findContours" => {
                let src = self.clone_mat(Self::arg(&args, 0)?)?;
                let mode = args.get(1).and_then(Value::as_i64).unwrap_or(0) as i32;
                let method = args.get(2).and_then(Value::as_i64).unwrap_or(2) as i32;
                let mut contours = Vector::<Vector<Point>>::new();
                let mut hierarchy = Vector::<Vec4i>::new();
                imgproc::find_contours_with_hierarchy(
                    &src,
                    &mut contours,
                    &mut hierarchy,
                    mode,
                    method,
                    Point::new(0, 0),
                )
                .map_err(cv_runtime)?;
                let contours_json: Vec<Vec<[i32; 2]>> = contours
                    .iter()
                    .map(|c| c.iter().map(|p| [p.x, p.y]).collect())
                    .collect();
                let hierarchy_json: Vec<[i32; 4]> =
                    hierarchy.iter().map(|h| [h[0], h[1], h[2], h[3]]).collect();
                Ok(json!({
                    "contours": contours_json,
                    "hierarchy": hierarchy_json,
                }))
            }
            "recognitionObject.templateMatch"
            | "recognitionObject.ocr"
            | "recognitionObject.ocrMatch" => self.create_recognition(&name, &args),
            "genshin.getPositionFromMap" | "genshin.getPositionFromMapWithMatchingMethod" => {
                let position = self.minimap()?;
                Ok(json!({"x": position.game_x, "y": position.game_y}))
            }
            "genshin.getCameraOrientation" => Ok(json!(self.minimap()?.camera_angle)),
            "genshin.getPositionFromBigMap" => {
                let (projection, _) = self.bigmap()?;
                Ok(json!({
                    "x": (projection.game_tl_x + projection.game_br_x) as f64 / 2.0,
                    "y": (projection.game_tl_y + projection.game_br_y) as f64 / 2.0,
                }))
            }
            "genshin.getBigMapZoomLevel" => {
                let (projection, _) = self.bigmap()?;
                Ok(json!(bgi_pathing::planner::estimate_bigmap_zoom_level(
                    &projection
                )))
            }
            "dispatcher.getLinkedCancellationToken" => Ok(json!({
                "isCancellationRequested": self.cancel.load(Ordering::Acquire)
            })),
            "dispatcher.addTimer" | "dispatcher.addTrigger" => {
                let timer = args.first().ok_or_else(|| {
                    HostError::InvalidArgs("timer".into(), "缺少 RealtimeTimer/Trigger".into())
                })?;
                let timer_name = timer
                    .get("name")
                    .or_else(|| timer.get("Name"))
                    .and_then(Value::as_str)
                    .or_else(|| timer.as_str())
                    .unwrap_or("")
                    .to_string();
                if !matches!(
                    timer_name.as_str(),
                    "AutoPick" | "AutoSkip" | "AutoEat" | "AutoFishing"
                ) {
                    return Err(HostError::InvalidArgs(
                        "timer".into(),
                        format!("不支持的 RealtimeTimer: {timer_name}"),
                    ));
                }
                let options = timer
                    .get("config")
                    .or_else(|| timer.get("Config"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut timers = self.timers.lock().unwrap();
                if name == "dispatcher.addTimer" {
                    timers.clear();
                }
                let lease = self
                    .runtime()?
                    .trigger_leases
                    .lease(&timer_name, options)
                    .map_err(|e| HostError::Runtime("dispatcher".into(), e.to_string()))?;
                timers.push(lease);
                Ok(Value::Null)
            }
            "dispatcher.clearAllTriggers" => {
                self.timers.lock().unwrap().clear();
                Ok(Value::Null)
            }
            "region.find" | "region.findMulti" => {
                let source = Self::arg(&args, 0)?;
                let recognition = Self::arg(&args, 1)?;
                self.find(source, recognition, name == "region.findMulti")
            }
            "region.isExist" | "region.isEmpty" => {
                let region = self.clone_region(Self::arg(&args, 0)?)?;
                Ok(Value::Bool(if name == "region.isExist" {
                    region.exists
                } else {
                    !region.exists
                }))
            }
            "region.click" => {
                let region = self.clone_region(Self::arg(&args, 0)?)?;
                if !region.exists {
                    return Ok(Value::Bool(false));
                }
                self.click_client(
                    (region.x + region.width / 2.0).round() as i32,
                    (region.y + region.height / 2.0).round() as i32,
                )?;
                Ok(Value::Bool(true))
            }
            "region.deriveCrop" => {
                let source_arg = Self::arg(&args, 0)?;
                let source_id = Self::handle_id(source_arg)?;
                let req_roi = parse_roi(&args, 1)?
                    .ok_or_else(|| HostError::InvalidArgs("region.deriveCrop".into(), "缺少裁剪区域参数".into()))?;
                let cropped = {
                    let guard = self.handles.lock().unwrap();
                    let source = match guard.get(&source_id).map(|entry| &entry.value) {
                        Some(ResourceValue::Mat(mat)) => mat,
                        _ => {
                            return Err(HostError::InvalidArgs(
                                "handle".into(),
                                "句柄不是图像区域或 Mat".into(),
                            ));
                        }
                    };
                    let rect = clamp_roi(source.cols(), source.rows(), Some(req_roi))?
                        .ok_or_else(|| HostError::InvalidArgs("region.deriveCrop".into(), "裁剪区域无效".into()))?;
                    let mat = Mat::roi(source, rect)
                        .and_then(|v| v.try_clone())
                        .map_err(cv_runtime)?;
                    (mat, rect)
                };
                let (mat, rect) = cropped;
                let base_x = source_arg.get("x").and_then(value_f64).unwrap_or(0.0);
                let base_y = source_arg.get("y").and_then(value_f64).unwrap_or(0.0);
                let id = self.alloc_resource("ImageRegion", ResourceValue::Mat(mat));
                Ok(json!({
                    "$handle": id,
                    "$kind": "ImageRegion",
                    "x": base_x + rect.x as f64,
                    "y": base_y + rect.y as f64,
                    "width": rect.width as f64,
                    "height": rect.height as f64,
                    "exists": true,
                }))
            }
            "region.drawSelf" => {
                let source_arg = Self::arg(&args, 0)?;
                let name = args
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or("script.region");
                let x = source_arg.get("x").and_then(value_f64).unwrap_or(0.0) as f32;
                let y = source_arg.get("y").and_then(value_f64).unwrap_or(0.0) as f32;
                let w = source_arg.get("width").and_then(value_f64).unwrap_or(0.0) as f32;
                let h = source_arg.get("height").and_then(value_f64).unwrap_or(0.0) as f32;
                if w > 0.0 && h > 0.0 {
                    use bgi_mask::MaskSink as _;
                    let pen = args.get(2).and_then(Value::as_object);
                    let width_px = pen
                        .and_then(|p| p.get("width").or_else(|| p.get("Width")))
                        .and_then(value_f64)
                        .unwrap_or(2.0) as f32;
                    let color = pen
                        .and_then(|p| p.get("color").or_else(|| p.get("Color")))
                        .and_then(Value::as_object)
                        .map(|c| {
                            let r = c.get("r").or_else(|| c.get("R")).and_then(value_f64).unwrap_or(255.0) as u8;
                            let g = c.get("g").or_else(|| c.get("G")).and_then(value_f64).unwrap_or(0.0) as u8;
                            let b = c.get("b").or_else(|| c.get("B")).and_then(value_f64).unwrap_or(0.0) as u8;
                            let a = c.get("a").or_else(|| c.get("A")).and_then(value_f64).unwrap_or(255.0) as u8;
                            bgi_mask::Rgba::new(r, g, b, a)
                        })
                        .unwrap_or(bgi_mask::Rgba::RED);
                    crate::combat_vision::global_mask_board().set(
                        bgi_mask::MaskGroup::recognition(format!("script.{name}")),
                        vec![bgi_mask::MaskShape::Rect {
                            bounds: bgi_mask::RectPx::new(x, y, w, h),
                            stroke: Some(bgi_mask::Stroke::new(color, width_px)),
                        }],
                    );
                }
                Ok(Value::Null)
            }
            "region.ocr" => {
                let source_id = Self::handle_id(Self::arg(&args, 0)?)?;
                let guard = self.handles.lock().unwrap();
                let source = match guard.get(&source_id).map(|entry| &entry.value) {
                    Some(ResourceValue::Mat(mat)) => mat,
                    _ => {
                        return Err(HostError::InvalidArgs(
                            "handle".into(),
                            "句柄不是图像区域或 Mat".into(),
                        ));
                    }
                };
                let result = self
                    .runtime()?
                    .cv_ocr
                    .lock()
                    .unwrap()
                    .ocr_script_mat(source, None)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                drop(guard);
                Ok(Value::String(result.text))
            }
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }
}
