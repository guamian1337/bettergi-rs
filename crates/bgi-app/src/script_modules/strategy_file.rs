//! `strategyFile` 宿主模块：只读访问 `User\AutoFight` 战斗策略目录（对齐 C# `StrategyFile.cs`）。

use std::path::{Path, PathBuf};

use bgi_script::{HostError, HostModule, HostValue, MethodSpec};
use serde_json::Value;

pub(crate) struct StrategyFileModule;

const METHODS: &[MethodSpec] = &[
    MethodSpec::sync("readPathSync"),
    MethodSpec::sync("isFolder"),
    MethodSpec::sync("isFile"),
    MethodSpec::sync("isExists"),
];

impl HostModule for StrategyFileModule {
    fn namespace(&self) -> &'static str {
        "strategyFile"
    }

    fn methods(&self) -> &'static [MethodSpec] {
        METHODS
    }

    fn call_sync(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        let root = crate::fight_host::resolve_strategy_root();
        match method {
            "readPathSync" => {
                let sub = args.first().and_then(Value::as_str).unwrap_or("./");
                if !root.is_dir() {
                    return Ok(Value::Array(Vec::new()));
                }
                read_dir_relative(&root, sub)
            }
            "isFolder" | "isFile" | "isExists" => {
                if !root.is_dir() {
                    return Ok(Value::Bool(false));
                }
                let raw = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| HostError::InvalidArgs(format!("strategyFile.{method}"), "缺少路径参数".into()))?;
                let path = resolve_confined_path(&root, raw)?;
                let exists = path.exists();
                let matched = match method {
                    "isFolder" => exists && path.is_dir(),
                    "isFile" => exists && path.is_file(),
                    _ => exists,
                };
                Ok(Value::Bool(matched))
            }
            _ => Err(HostError::Unimplemented(format!("strategyFile.{method}"))),
        }
    }
}

pub(crate) fn resolve_confined_path(root: &Path, raw: &str) -> Result<PathBuf, HostError> {
    let trimmed = raw.trim();
    let rel = if trimmed.is_empty() || trimmed == "." || trimmed == "./" || trimmed == ".\\" {
        PathBuf::new()
    } else {
        bgi_script::manifest::safe_relative(trimmed)
            .ok_or_else(|| HostError::Io(format!("非法相对路径: {trimmed}")))?
    };
    Ok(if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    })
}

pub(crate) fn read_dir_relative(root: &Path, sub: &str) -> Result<Value, HostError> {
    let path = resolve_confined_path(root, sub)?;
    if !path.is_dir() {
        return Ok(Value::Array(Vec::new()));
    }
    let mut files: Vec<String> = Vec::new();
    let mut dirs: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|e| HostError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| HostError::Io(e.to_string()))?;
        let full = entry.path();
        let relative = full
            .strip_prefix(root)
            .map_err(|_| HostError::Io(format!("目录项越界: {}", full.display())))?;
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
