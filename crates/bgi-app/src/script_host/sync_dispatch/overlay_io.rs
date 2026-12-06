//! 日志、通知、服务器时区与遮罩层同步 API。

#[allow(unused_imports)]
use super::super::*;

impl CoreHostKernel {
    pub(super) fn dispatch_overlay_io(
        &self,
        method: &str,
        name: &str,
        args: &[HostValue],
    ) -> Result<HostValue, HostError> {
        match name {
            "log.info" | "log.warn" | "log.error" | "log.debug" => {
                let message = Self::arg_str(args, 0)?;
                let level = match name {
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
                let title = Self::arg_str(args, 0)?;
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
                let group = Self::arg_str(args, 0)?;
                let x = Self::arg_f64(args, 1)? as f32;
                let y = Self::arg_f64(args, 2)? as f32;
                let text = Self::arg_str(args, 3)?;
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
                let group = Self::arg_str(args, 0)?;
                let x = Self::arg_f64(args, 1)? as f32;
                let y = Self::arg_f64(args, 2)? as f32;
                let w = Self::arg_f64(args, 3)? as f32;
                let h = Self::arg_f64(args, 4)? as f32;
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
                let group = Self::arg_str(args, 0)?;
                let x = Self::arg_f64(args, 1)? as f32;
                let y = Self::arg_f64(args, 2)? as f32;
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
                let group = Self::arg_str(args, 0)?;
                let x1 = Self::arg_f64(args, 1)? as f32;
                let y1 = Self::arg_f64(args, 2)? as f32;
                let x2 = Self::arg_f64(args, 3)? as f32;
                let y2 = Self::arg_f64(args, 4)? as f32;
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
                let group = Self::arg_str(args, 0)?;
                let html = Self::arg_str(args, 1)?;
                crate::overlay_features::js_mask_set_html(&group, &html);
                Ok(Value::Null)
            }
            "mask.clear" => {
                let group = Self::arg_str(args, 0)?;
                crate::overlay_features::js_mask_clear(&group);
                Ok(Value::Null)
            }
            "htmlMask.show" => {
                let url_or_path = Self::arg_str(args, 0)?;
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
                let id = Self::arg_str(args, 0)?;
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
                let id = Self::arg_str(args, 0)?;
                Ok(Value::Bool(crate::html_mask_host::exists(&id)))
            }
            "htmlMask.setClickThrough" => {
                let id = Self::arg_str(args, 0)?;
                let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(true);
                crate::html_mask_host::set_click_through(&id, enabled)
                    .map_err(|e| HostError::Runtime("htmlMask.setClickThrough".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.getClickThrough" => {
                let id = Self::arg_str(args, 0)?;
                Ok(Value::Bool(crate::html_mask_host::get_click_through(&id)))
            }
            "htmlMask.toggleClickThrough" => {
                let id = Self::arg_str(args, 0)?;
                let state = crate::html_mask_host::toggle_click_through(&id)
                    .map_err(|e| HostError::Runtime("htmlMask.toggleClickThrough".into(), e))?;
                Ok(Value::Bool(state))
            }
            "htmlMask.send" => {
                let id = Self::arg_str(args, 0)?;
                let url = Self::arg_str(args, 1)?;
                let data = args.get(2).and_then(Value::as_str).unwrap_or("{}");
                crate::html_mask_host::send_to_html(&id, &url, data)
                    .map_err(|e| HostError::Runtime("htmlMask.send".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.respond" => {
                let id = Self::arg_str(args, 0)?;
                let request_id = Self::arg_str(args, 1)?;
                let data = args.get(2).and_then(Value::as_str).unwrap_or("{}");
                crate::html_mask_host::respond_to_html(&id, &request_id, data)
                    .map_err(|e| HostError::Runtime("htmlMask.respond".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.poll" => {
                let id = Self::arg_str(args, 0)?;
                Ok(match crate::html_mask_host::poll_from_html(&id) {
                    Some(msg) => Value::String(msg),
                    None => Value::Null,
                })
            }
            "htmlMask.pollAll" => {
                let id = Self::arg_str(args, 0)?;
                Ok(Value::String(crate::html_mask_host::poll_all_from_html(&id)))
            }
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }
}
