#[allow(unused_imports)]
use super::*;


pub(super) fn load_standalone_js_user_settings(project_dir: &Path) -> Option<Value> {
    let path = project_dir.join(STANDALONE_JS_SETTINGS_FILE);
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 保存独立运行 JS 脚本的参数配置到 `User/JsScript/<folder>/settings.user.json`。
pub fn save_standalone_js_settings(
    user_dir: &Path,
    folder_name: &str,
    settings: &Value,
) -> Result<(), String> {
    let folder = folder_name.trim();
    if folder.is_empty() || folder.contains(['/', '\\']) || folder.contains("..") {
        return Err(format!("非法 JS 脚本目录名: {folder_name}"));
    }
    let project_dir = user_dir.join("JsScript").join(folder);
    if !project_dir.join("manifest.json").is_file() {
        return Err(format!("找不到 JS 脚本项目: {}", project_dir.display()));
    }
    let encoded = serde_json::to_vec_pretty(settings)
        .map_err(|e| format!("序列化 JS 设置失败: {e}"))?;
    fs::write(project_dir.join(STANDALONE_JS_SETTINGS_FILE), encoded)
        .map_err(|e| format!("保存 JS 设置失败: {e}"))
}

/// 扫描 `User/JsScript` 下的独立 JS 脚本项目列表与诊断错误。
pub fn list_js_scripts_with_diagnostics(
    user_dir: &Path,
) -> (
    Vec<bgi_control::JsScriptSummary>,
    Vec<bgi_control::InvalidJsScriptSummary>,
) {
    let root = user_dir.join("JsScript");
    let Ok(entries) = fs::read_dir(&root) else {
        return (Vec::new(), Vec::new());
    };
    let mut out = Vec::new();
    let mut invalid = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let folder_name = entry.file_name().to_string_lossy().to_string();
        let manifest_path = dir.join("manifest.json");
        if !manifest_path.is_file() {
            continue;
        }
        let text = match fs::read_to_string(&manifest_path) {
            Ok(t) => t,
            Err(e) => {
                invalid.push(bgi_control::InvalidJsScriptSummary {
                    folder_name,
                    error: format!("读取 manifest.json 失败: {e}"),
                });
                continue;
            }
        };
        let manifest = match bgi_script::Manifest::parse(&text) {
            Ok(m) => m,
            Err(e) => {
                invalid.push(bgi_control::InvalidJsScriptSummary {
                    folder_name,
                    error: format!("解析 manifest.json 失败: {e}"),
                });
                continue;
            }
        };
        let mut controls_summary = Vec::new();
        let mut defaults = std::collections::BTreeMap::new();
        let mut has_settings = false;
        if let Some(settings_ui) = manifest.settings_ui.as_deref()
            && !settings_ui.trim().is_empty()
        {
            has_settings = true;
            let Some(settings_path) = bgi_script::safe_join(&dir, settings_ui) else {
                invalid.push(bgi_control::InvalidJsScriptSummary {
                    folder_name,
                    error: format!("settings_ui 路径非法: {settings_ui}"),
                });
                continue;
            };
            let settings_text = match fs::read_to_string(&settings_path) {
                Ok(t) => t,
                Err(e) => {
                    invalid.push(bgi_control::InvalidJsScriptSummary {
                        folder_name,
                        error: format!("读取 {settings_ui} 失败: {e}"),
                    });
                    continue;
                }
            };
            match bgi_script::parse_settings_ui(&settings_text) {
                Ok(controls) => {
                    defaults = bgi_script::settings_defaults(&controls);
                    controls_summary = controls
                        .into_iter()
                        .map(|c| bgi_control::JsSettingControlSummary {
                            name: c.name,
                            control_type: c.control_type,
                            label: c.label,
                            default: c.default,
                            options: c.options,
                        })
                        .collect();
                }
                Err(e) => {
                    invalid.push(bgi_control::InvalidJsScriptSummary {
                        folder_name,
                        error: format!("解析 {settings_ui} 失败: {e}"),
                    });
                    continue;
                }
            }
        }
        let saved = load_standalone_js_user_settings(&dir);
        let merged = bgi_script::merge_settings(&defaults, saved.as_ref());
        let user_settings = serde_json::to_value(merged).unwrap_or(Value::Object(Default::default()));
        let name = if manifest.name.trim().is_empty() {
            folder_name.clone()
        } else {
            manifest.name
        };
        out.push(bgi_control::JsScriptSummary {
            folder_name,
            name,
            version: manifest.version,
            description: manifest.description,
            has_settings,
            controls: controls_summary,
            user_settings,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    invalid.sort_by(|a, b| a.folder_name.cmp(&b.folder_name));
    (out, invalid)
}

/// 导入一个或多个 `.json` 路线文件或路线文件夹到 `dest_root`。
pub fn import_pathing_files(dest_root: &Path, inputs: &[String]) -> Result<usize, String> {
    if inputs.is_empty() {
        return Ok(0);
    }
    fs::create_dir_all(dest_root)
        .map_err(|e| format!("创建路径目标目录失败 ({}): {e}", dest_root.display()))?;
    let mut imported = 0usize;
    for raw in inputs {
        let src = Path::new(raw);
        if src.is_file() {
            if !src
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            let _ = bgi_pathing::load_path_file(src)
                .map_err(|e| format!("路线文件 {} 格式无效: {e}", src.display()))?;
            let file_name = src
                .file_name()
                .ok_or_else(|| format!("无效文件名: {}", src.display()))?;
            let dest = dest_root.join(file_name);
            if src != dest {
                fs::copy(src, &dest)
                    .map_err(|e| format!("复制路线 {} 失败: {e}", src.display()))?;
            }
            imported += 1;
        } else if src.is_dir() {
            let folder_name = src
                .file_name()
                .ok_or_else(|| format!("无效目录名: {}", src.display()))?;
            let target_base = dest_root.join(folder_name);
            imported += copy_json_tree(src, &target_base)?;
        }
    }
    Ok(imported)
}

pub(super) fn copy_json_tree(src_dir: &Path, dest_dir: &Path) -> Result<usize, String> {
    let mut count = 0usize;
    let entries = fs::read_dir(src_dir)
        .map_err(|e| format!("读取目录 {} 失败: {e}", src_dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            count += copy_json_tree(&path, &dest_dir.join(entry.file_name()))?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            if bgi_pathing::load_path_file(&path).is_err() {
                continue;
            }
            fs::create_dir_all(dest_dir)
                .map_err(|e| format!("创建子目录 {} 失败: {e}", dest_dir.display()))?;
            let dest = dest_dir.join(entry.file_name());
            if path != dest {
                fs::copy(&path, &dest)
                    .map_err(|e| format!("复制路线 {} 失败: {e}", path.display()))?;
            }
            count += 1;
        }
    }
    Ok(count)
}

/// 导入包含 `manifest.json` 的 JS 脚本目录到 `User/JsScript`。
pub fn import_js_script_dirs(user_dir: &Path, inputs: &[String]) -> Result<Vec<String>, String> {
    let js_root = user_dir.join("JsScript");
    fs::create_dir_all(&js_root)
        .map_err(|e| format!("创建 JsScript 目录失败 ({}): {e}", js_root.display()))?;
    let mut candidate_dirs = Vec::new();
    for raw in inputs {
        let path = PathBuf::from(raw);
        if !path.is_dir() {
            continue;
        }
        if path.join("manifest.json").is_file() {
            candidate_dirs.push(path);
        } else if let Ok(entries) = fs::read_dir(&path) {
            for entry in entries.flatten() {
                let sub = entry.path();
                if sub.is_dir() && sub.join("manifest.json").is_file() {
                    candidate_dirs.push(sub);
                }
            }
        }
    }
    if candidate_dirs.is_empty() {
        return Err("所选目录中未发现包含 manifest.json 的 JS 脚本项目".into());
    }
    let mut imported = Vec::new();
    for src_dir in candidate_dirs {
        let Some(folder_name) = src_dir.file_name().map(|n| n.to_string_lossy().to_string())
        else {
            continue;
        };
        let manifest_text = fs::read_to_string(src_dir.join("manifest.json"))
            .map_err(|e| format!("读取 {} manifest.json 失败: {e}", src_dir.display()))?;
        bgi_script::Manifest::parse(&manifest_text)
            .map_err(|e| format!("解析 {} manifest.json 失败: {e}", src_dir.display()))?;
        let dest_dir = js_root.join(&folder_name);
        if src_dir != dest_dir {
            copy_dir_recursive(&src_dir, &dest_dir)?;
        }
        imported.push(folder_name);
    }
    Ok(imported)
}

pub(super) fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest)
        .map_err(|e| format!("创建目录 {} 失败: {e}", dest.display()))?;
    let entries =
        fs::read_dir(src).map_err(|e| format!("读取目录 {} 失败: {e}", src.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if path.is_file() {
            fs::copy(&path, &target)
                .map_err(|e| format!("复制文件 {} 失败: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// 加载单个独立 JS 脚本的入口与已保存设置。
pub fn load_standalone_js(user_dir: &Path, folder_name: &str) -> Result<(PathBuf, String, Value), String> {
    let project_dir = user_dir.join("JsScript").join(folder_name);
    let manifest_path = project_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(format!("找不到 JS 脚本项目: {}", project_dir.display()));
    }
    let manifest_text =
        fs::read_to_string(&manifest_path).map_err(|e| format!("读取 manifest 失败: {e}"))?;
    let manifest = bgi_script::Manifest::parse(&manifest_text)
        .map_err(|e| format!("解析 manifest 失败: {e}"))?;
    let mut defaults = std::collections::BTreeMap::new();
    if let Some(settings_ui) = manifest.settings_ui.as_deref()
        && !settings_ui.trim().is_empty()
    {
        let settings_path = bgi_script::safe_join(&project_dir, settings_ui)
            .ok_or_else(|| format!("settings_ui 路径非法: {settings_ui}"))?;
        let settings_text = fs::read_to_string(&settings_path)
            .map_err(|e| format!("读取 settings_ui 失败: {e}"))?;
        let controls = bgi_script::parse_settings_ui(&settings_text)
            .map_err(|e| format!("解析 settings_ui 失败: {e}"))?;
        defaults = bgi_script::settings_defaults(&controls);
    }
    let saved = load_standalone_js_user_settings(&project_dir);
    let settings = bgi_script::merge_settings(&defaults, saved.as_ref());
    Ok((
        project_dir,
        manifest.main,
        serde_json::to_value(settings).map_err(|e| e.to_string())?,
    ))
}

fn safe_key_mouse_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\', ':', '\0'])
        || trimmed.contains("..")
        || trimmed == "."
    {
        return Err(format!("非法键鼠脚本文件名: {raw}"));
    }
    Ok(trimmed.to_string())
}

/// 重命名 `User/KeyMouseScript/` 下的键鼠宏文件（防路径穿越与覆盖），返回最终文件名。
pub fn rename_key_mouse_script(
    user_dir: &Path,
    old_name: &str,
    new_name: &str,
) -> Result<String, String> {
    let old_safe = safe_key_mouse_name(old_name)?;
    let mut new_safe = safe_key_mouse_name(new_name)?;
    if old_safe.to_ascii_lowercase().ends_with(".json")
        && !new_safe.to_ascii_lowercase().ends_with(".json")
    {
        new_safe.push_str(".json");
    }
    if old_safe == new_safe {
        return Ok(new_safe);
    }
    let root = user_dir.join("KeyMouseScript");
    let old_path = root.join(&old_safe);
    if !old_path.is_file() {
        return Err(format!("找不到键鼠脚本: {old_safe}"));
    }
    let new_path = root.join(&new_safe);
    if new_path.exists() {
        return Err(format!("目标键鼠脚本已存在: {new_safe}"));
    }
    fs::rename(&old_path, &new_path)
        .map_err(|e| format!("重命名键鼠脚本失败 ({old_safe} -> {new_safe}): {e}"))?;
    Ok(new_safe)
}

/// 删除 `User/KeyMouseScript/` 下的键鼠宏文件（防路径穿越）。
pub fn delete_key_mouse_script(user_dir: &Path, name: &str) -> Result<(), String> {
    let safe = safe_key_mouse_name(name)?;
    let path = user_dir.join("KeyMouseScript").join(&safe);
    if !path.is_file() {
        return Err(format!("找不到键鼠脚本: {safe}"));
    }
    fs::remove_file(&path).map_err(|e| format!("删除键鼠脚本失败 ({safe}): {e}"))
}

/// 扫描 `User/KeyMouseScript` 下的键鼠宏 JSON 文件列表。
pub fn list_key_mouse_scripts(user_dir: &Path) -> Vec<String> {
    let root = user_dir.join("KeyMouseScript");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            out.push(entry.file_name().to_string_lossy().to_string());
        }
    }
    out.sort();
    out
}

/// 解析 UI 传入的项目类型字符串（大小写不敏感），未知类型拒绝。
pub(super) fn parse_project_type(raw: &str) -> Result<ProjectType, String> {
    let matched = match raw.trim().to_ascii_lowercase().as_str() {
        "javascript" | "js" => ProjectType::Javascript,
        "keymouse" | "键鼠" => ProjectType::KeyMouse,
        "pathing" | "地图追踪" | "寻路" => ProjectType::Pathing,
        "shell" => ProjectType::Shell,
        "builtin" | "内置日常" => ProjectType::Builtin,
        "scriptgroup" | "group" | "配置组" | "子配置组" => ProjectType::ScriptGroup,
        other => {
            return Err(format!(
                "未知项目类型「{other}」，可选 Javascript/KeyMouse/Pathing/Shell/Builtin/ScriptGroup"
            ));
        }
    };
    Ok(matched)
}

pub(super) fn find_file_recursive(root: &Path, name: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 || !root.is_dir() {
        return None;
    }
    let mut dirs = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.file_name().and_then(|s| s.to_str()) == Some(name) {
                return Some(path);
            }
            if path.is_dir() {
                dirs.push(path);
            }
        }
    }
    for dir in dirs {
        if let Some(found) = find_file_recursive(&dir, name, max_depth - 1) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod key_mouse_manage_tests {
    use super::*;

    #[test]
    fn rename_and_delete_key_mouse_script_enforces_safety_and_preserves_json_ext() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgi-km-manage-{}-{nonce}", std::process::id()));
        let km_dir = root.join("KeyMouseScript");
        let outside = root.join("outside.json");
        fs::create_dir_all(&km_dir).unwrap();
        fs::write(&outside, "{}").unwrap();
        fs::write(km_dir.join("old.json"), "[]").unwrap();
        fs::write(km_dir.join("exists.json"), "[]").unwrap();

        assert!(rename_key_mouse_script(&root, "../outside.json", "x.json").is_err());
        assert!(rename_key_mouse_script(&root, "old.json", "../escape").is_err());
        assert!(rename_key_mouse_script(&root, "old.json", "exists").is_err());
        assert!(delete_key_mouse_script(&root, "../outside.json").is_err());
        assert!(outside.is_file());

        let renamed = rename_key_mouse_script(&root, "old.json", "renamed").unwrap();
        assert_eq!(renamed, "renamed.json");
        assert!(!km_dir.join("old.json").exists());
        assert!(km_dir.join("renamed.json").is_file());

        delete_key_mouse_script(&root, "renamed.json").unwrap();
        assert!(!km_dir.join("renamed.json").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
