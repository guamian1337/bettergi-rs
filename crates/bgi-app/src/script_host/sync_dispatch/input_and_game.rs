//! 键鼠模拟、版本与游戏指标同步 API。

#[allow(unused_imports)]
use super::super::*;

impl CoreHostKernel {
    pub(super) fn dispatch_input_and_game(
        &self,
        method: &str,
        name: &str,
        args: &[HostValue],
    ) -> Result<HostValue, HostError> {
        match name {
            "keyDown" | "keyUp" | "keyPress" => {
                let vk = parse_vk(Self::arg(args, 0)?)?;
                match name {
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
                        Self::arg_f64(args, 0)?.round() as i32,
                        Self::arg_f64(args, 1)?.round() as i32,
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
                    Self::arg_f64(args, 0)?.round() as i32,
                    Self::arg_f64(args, 1)?.round() as i32,
                );
                Ok(Value::Null)
            }
            "moveMouseTo" => {
                let runtime = self.runtime()?;
                bgi_input::mouse_move_to_client(
                    runtime.hwnd,
                    Self::arg_f64(args, 0)?.round() as i32,
                    Self::arg_f64(args, 1)?.round() as i32,
                );
                Ok(Value::Null)
            }
            "verticalScroll" => {
                bgi_input::mouse_wheel(Self::arg_f64(args, 0)?.round() as i32);
                Ok(Value::Null)
            }
            "inputText" => {
                let text = Self::arg_str(args, 0)?;
                bgi_input::input_text(&text)
                    .map_err(|e| HostError::Runtime("inputText".into(), e))?;
                Ok(Value::Null)
            }
            "setGameMetrics" => {
                let runtime = self.runtime()?;
                let mut metrics = runtime.metrics.lock().unwrap();
                if args.len() >= 2 {
                    metrics.width = Self::arg_u64(args, 0)?.clamp(1, 16384) as u32;
                    metrics.height = Self::arg_u64(args, 1)?.clamp(1, 16384) as u32;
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
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }
}
