//! `file` 扩展宿主模块：补齐 `file.mkdir` 等别名方法，限定在脚本项目目录内。

use std::path::PathBuf;

use bgi_script::{HostError, HostModule, HostValue, MethodSpec};
use serde_json::Value;

use super::strategy_file::resolve_confined_path;

pub(crate) struct FileExtModule {
    project_dir: PathBuf,
}

impl FileExtModule {
    pub(crate) fn new(project_dir: PathBuf) -> Self {
        Self { project_dir }
    }
}

const METHODS: &[MethodSpec] = &[MethodSpec::sync("mkdir")];

impl HostModule for FileExtModule {
    fn namespace(&self) -> &'static str {
        "file"
    }

    fn methods(&self) -> &'static [MethodSpec] {
        METHODS
    }

    fn call_sync(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        match method {
            "mkdir" => {
                let raw = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| HostError::InvalidArgs("file.mkdir".into(), "缺少路径参数".into()))?;
                let path = resolve_confined_path(&self.project_dir, raw)?;
                std::fs::create_dir_all(&path).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            _ => Err(HostError::Unimplemented(format!("file.{method}"))),
        }
    }
}
