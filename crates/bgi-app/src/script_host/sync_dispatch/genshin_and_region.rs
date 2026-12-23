//! 原神地图、调度器与 Region 识别同步 API。

#[allow(unused_imports)]
use super::super::*;

impl CoreHostKernel {
    pub(super) fn dispatch_genshin_and_region(
        &self,
        method: &str,
        name: &str,
        args: &[HostValue],
    ) -> Result<HostValue, HostError> {
        match name {
            "genshin.getPositionFromMap" => {
                let map_name = args.first().and_then(Value::as_str);
                let position = self.minimap_on_map(map_name, None)?;
                Ok(json!({"x": position.game_x, "y": position.game_y}))
            }
            "genshin.getPositionFromMapWithMatchingMethod" => {
                let map_name = args.first().and_then(Value::as_str);
                let match_method = args.get(1).and_then(Value::as_str);
                let position = self.minimap_on_map(map_name, match_method)?;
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
                let source = Self::arg(args, 0)?;
                let recognition = Self::arg(args, 1)?;
                self.find(source, recognition, name == "region.findMulti")
            }
            "region.isExist" | "region.isEmpty" => {
                let region = self.clone_region(Self::arg(args, 0)?)?;
                Ok(Value::Bool(if name == "region.isExist" {
                    region.exists
                } else {
                    !region.exists
                }))
            }
            "region.click" => {
                let region = self.clone_region(Self::arg(args, 0)?)?;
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
                let source_arg = Self::arg(args, 0)?;
                let source_id = Self::handle_id(source_arg)?;
                let req_roi = parse_roi(args, 1)?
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
                let source_arg = Self::arg(args, 0)?;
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
                let source_id = Self::handle_id(Self::arg(args, 0)?)?;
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
