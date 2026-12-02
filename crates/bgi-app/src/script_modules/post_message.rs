//! `postMessage` 宿主模块：对齐 C# `Dependence.Simulator.PostMessage` 基础键鼠输入。

use std::sync::Arc;

use bgi_script::{HostError, HostModule, HostValue, MethodSpec};
use serde_json::Value;

use crate::script_host::{ScriptHostRuntime, parse_vk_public};

pub(crate) struct PostMessageModule {
    runtime: Option<Arc<ScriptHostRuntime>>,
}

impl PostMessageModule {
    pub(crate) fn new(runtime: Option<Arc<ScriptHostRuntime>>) -> Self {
        Self { runtime }
    }
}

const METHODS: &[MethodSpec] = &[
    MethodSpec::sync("keyDown"),
    MethodSpec::sync("keyUp"),
    MethodSpec::sync("keyPress"),
    MethodSpec::sync("leftButtonDown"),
    MethodSpec::sync("leftButtonUp"),
    MethodSpec::sync("leftButtonClick"),
    MethodSpec::sync("rightButtonDown"),
    MethodSpec::sync("rightButtonUp"),
    MethodSpec::sync("rightButtonClick"),
];

impl HostModule for PostMessageModule {
    fn namespace(&self) -> &'static str {
        "postMessage"
    }

    fn methods(&self) -> &'static [MethodSpec] {
        METHODS
    }

    fn call_sync(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        let _pause = self.runtime.as_ref().map(|r| r.pauses.pause());
        match method {
            "keyDown" => {
                let vk = parse_vk_public(args.first().unwrap_or(&Value::Null))?;
                bgi_input::key_down(vk);
                Ok(Value::Null)
            }
            "keyUp" => {
                let vk = parse_vk_public(args.first().unwrap_or(&Value::Null))?;
                bgi_input::key_up(vk);
                Ok(Value::Null)
            }
            "keyPress" => {
                let vk = parse_vk_public(args.first().unwrap_or(&Value::Null))?;
                bgi_input::key_tap(vk, 50);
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
            "leftButtonClick" => {
                bgi_input::mouse_left_click();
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
            "rightButtonClick" => {
                bgi_input::mouse_right_click();
                Ok(Value::Null)
            }
            _ => Err(HostError::Unimplemented(format!("postMessage.{method}"))),
        }
    }
}
