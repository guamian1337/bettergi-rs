#[allow(unused_imports)]
use super::*;

pub(super) fn load_manifest_policy(project_dir: &Path) -> (bool, Vec<String>) {
    let path = project_dir.join("manifest.json");
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(manifest) = bgi_script::Manifest::parse(&text)
    {
        return (manifest.allow_js_notification, manifest.http_allowed_urls);
    }
    (true, Vec::new())
}

pub(super) fn check_js_http_permission(url: &str, cfg: &NotificationConfig, allowed_urls: &[String]) -> Result<(), HostError> {
    if !cfg.allow_js_http {
        return Err(HostError::Runtime(
            "http".into(),
            "当前 JS 脚本不允许使用 HTTP 请求，请在系统设置中开启“JS HTTP 权限”".into(),
        ));
    }
    if allowed_urls.is_empty() {
        return Err(HostError::Runtime(
            "http".into(),
            "当前 JS 脚本未在 manifest.json 中配置 http_allowed_urls".into(),
        ));
    }
    for pattern in allowed_urls {
        let escaped = regex::escape(pattern).replace("\\*", ".*");
        let full = format!("^{escaped}$");
        if let Ok(re) = regex::Regex::new(&full)
            && re.is_match(url)
        {
            return Ok(());
        }
    }
    Err(HostError::Runtime(
        "http".into(),
        format!(
            "当前 JS 脚本不允许请求此 URL: {url}，允许列表: [{}]",
            allowed_urls.join(", ")
        ),
    ))
}


pub(super) struct WindowsActionSink<'a> {
    hwnd: isize,
    camera: &'a mut dyn FnMut() -> Result<i32, String>,
}

impl ActionSink for WindowsActionSink<'_> {
    fn window_size(&self) -> Result<(u32, u32), String> {
        bgi_input::window_client_size(self.hwnd).ok_or_else(|| "无法读取游戏客户区尺寸".to_string())
    }

    fn dpi_scale(&self) -> f32 {
        bgi_input::window_dpi_scale(self.hwnd)
    }

    fn focus(&mut self) {
        bgi_input::focus_window(self.hwnd);
    }

    fn key_down(&mut self, vk: u16) {
        bgi_input::key_down(vk);
    }

    fn key_up(&mut self, vk: u16) {
        bgi_input::key_up(vk);
    }

    fn mouse_move_to(&mut self, x: i32, y: i32) {
        bgi_input::mouse_move_to_client(self.hwnd, x, y);
    }

    fn mouse_move_by(&mut self, dx: i32, dy: i32) {
        bgi_input::mouse_move_rel(dx, dy);
    }

    fn mouse_down(&mut self, button: MouseButton) {
        match button {
            MouseButton::Left => bgi_input::mouse_left_down(),
            MouseButton::Right => bgi_input::mouse_right_down(),
            MouseButton::Middle => bgi_input::mouse_middle_down(),
        }
    }

    fn mouse_up(&mut self, button: MouseButton) {
        match button {
            MouseButton::Left => bgi_input::mouse_left_up(),
            MouseButton::Right => bgi_input::mouse_right_up(),
            MouseButton::Middle => bgi_input::mouse_middle_up(),
        }
    }

    fn mouse_wheel(&mut self, notches: i32) {
        bgi_input::mouse_wheel(notches);
    }

    fn camera_orientation(&mut self) -> Result<i32, String> {
        (self.camera)()
    }
}

pub(super) fn macro_sink<'a>(
    hwnd: isize,
    camera: &'a mut dyn FnMut() -> Result<i32, String>,
) -> WindowsActionSink<'a> {
    WindowsActionSink { hwnd, camera }
}

pub(super) fn macro_closures(
    runtime: &Arc<ScriptHostRuntime>,
    cancel: &Arc<AtomicBool>,
) -> impl FnMut() -> Result<i32, String> {
    let camera_runtime = runtime.clone();
    let camera_cancel = cancel.clone();
    move || {
        camera_runtime
            .camera_orientation(&camera_cancel)
            .map_err(|error| error.to_string())
    }
}

pub(super) fn run_key_mouse_task(
    runtime: Arc<ScriptHostRuntime>,
    cancel: Arc<AtomicBool>,
    json: String,
) -> Result<(), HostError> {
    let mut camera = macro_closures(&runtime, &cancel);
    let mut sink = macro_sink(runtime.hwnd, &mut camera);
    let result = play_key_mouse(&json, &cancel, &mut sink)
        .map_err(|e| HostError::Runtime("keyMouseScript".into(), e));
    bgi_input::release_all_keys();
    result
}

pub(crate) fn play_key_mouse_standalone(
    hwnd: isize,
    cancel: &AtomicBool,
    json: &str,
) -> Result<(), String> {
    let mut no_camera = || Err("键鼠独立回放未连接小地图视角".to_string());
    let mut sink = macro_sink(hwnd, &mut no_camera);
    let res = play_key_mouse(json, cancel, &mut sink);
    bgi_input::release_all_keys();
    res
}

pub(super) fn run_combat_task(
    runtime: Arc<ScriptHostRuntime>,
    cancel: Arc<AtomicBool>,
    task_id: u64,
    script: String,
    avatar: Option<String>,
) -> Result<(), HostError> {
    bgi_input::focus_window(runtime.hwnd);
    let mut host = runtime.pathing_host(task_id, cancel);
    let result = crate::fight_host::run_combat_script_action(&mut host, &script, avatar.as_deref())
        .map_err(|error| HostError::Runtime("combatScript".into(), error));
    bgi_input::release_all_keys();
    result
}

pub(super) fn job_sleep(cancel: &AtomicBool, ms: u64) -> Result<(), HostError> {
    crate::script_macro::sleep_cancelable(ms, cancel).map_err(|_| HostError::Cancelled)
}

pub(super) fn click_actual(runtime: &ScriptHostRuntime, x: i32, y: i32) -> Result<(), HostError> {
    let _pause = runtime.pauses.pause();
    if bgi_input::mouse_left_click_client_checked(runtime.hwnd, x, y) {
        Ok(())
    } else {
        Err(HostError::Runtime(
            "input".into(),
            "游戏窗口不在前台，点击已取消".into(),
        ))
    }
}

pub(super) fn click_logical(runtime: &ScriptHostRuntime, x: f64, y: f64) -> Result<(), HostError> {
    let (width, height) = bgi_input::window_client_size(runtime.hwnd)
        .ok_or_else(|| HostError::Runtime("input".into(), "无法读取客户区尺寸".into()))?;
    click_actual(
        runtime,
        (x * width as f64 / 1920.0).round() as i32,
        (y * height as f64 / 1080.0).round() as i32,
    )
}

pub(super) fn click_result(runtime: &ScriptHostRuntime, result: &RegionResult) -> Result<(), HostError> {
    if !result.exists {
        return Err(HostError::Runtime("click".into(), "目标区域不存在".into()));
    }
    click_actual(
        runtime,
        (result.x + result.width / 2.0).round() as i32,
        (result.y + result.height / 2.0).round() as i32,
    )
}

pub(super) fn asset_scale(source: &CvImage) -> f64 {
    (source.cols() as f64 / 1920.0).min(source.rows() as f64 / 1080.0)
}

pub(super) fn party_choose_roi(source: &CvImage, scale: f64) -> PixelRect {
    let h = (120.0 * scale).max(1.0) as i32;
    let y = (source.rows() - h).max(0);
    let w = (source.cols() / 7).max(1);
    PixelRect::new(0, y as u32, w as u32, h.min(source.rows() - y).max(1) as u32)
}

pub(super) fn required_runtime(
    runtime: Option<Arc<ScriptHostRuntime>>,
) -> Result<Arc<ScriptHostRuntime>, HostError> {
    runtime.ok_or_else(|| HostError::Runtime("game".into(), "尚未选择目标游戏窗口".into()))
}

pub(super) async fn run_blocking<T>(
    f: impl FnOnce() -> Result<T, HostError> + Send + 'static,
) -> Result<T, HostError>
where
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| HostError::Runtime("worker".into(), e.to_string()))?
}

pub(super) fn resolve_under(root: &Path, raw: &str) -> Result<PathBuf, HostError> {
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
    // 目标尚不存在（如 file.writeText 新文件）：规范化最近存在的祖先目录，防止父目录 symlink/junction 逃逸。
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

pub(super) fn write_text(path: PathBuf, text: String) -> Result<(), HostError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| HostError::Io(format!("创建目录失败: {e}")))?;
    }
    std::fs::write(&path, text).map_err(|e| HostError::Io(format!("写入失败: {e}")))
}

pub(super) fn value_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn value_f64(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

pub(crate) fn parse_vk_public(value: &Value) -> Result<u16, HostError> {
    parse_vk(value)
}

pub(super) fn parse_vk(value: &Value) -> Result<u16, HostError> {
    if let Some(vk) = value.as_u64().and_then(|v| u16::try_from(v).ok()) {
        if vk > 0 {
            return Ok(vk);
        }
    }
    let raw = value.as_str().ok_or_else(|| {
        HostError::InvalidArgs(
            "vk".into(),
            "应为 VK 数值或键名，例如 F2、VK_ESCAPE、B".into(),
        )
    })?;
    let upper = raw.trim().to_ascii_uppercase();
    let key = upper.strip_prefix("VK_").unwrap_or(&upper);
    if key.len() == 1 {
        let byte = key.as_bytes()[0];
        if byte.is_ascii_alphanumeric() {
            return Ok(byte as u16);
        }
    }
    if let Some(number) = key.strip_prefix('F')
        && let Ok(number) = number.parse::<u16>()
        && (1..=24).contains(&number)
    {
        return Ok(0x70 + number - 1);
    }
    let vk = match key {
        "ESCAPE" | "ESC" => 0x1B,
        "ENTER" | "RETURN" => 0x0D,
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "BACK" | "BACKSPACE" => 0x08,
        "SHIFT" => 0x10,
        "CONTROL" | "CTRL" => 0x11,
        "MENU" | "ALT" => 0x12,
        "LSHIFT" => 0xA0,
        "RSHIFT" => 0xA1,
        "LCONTROL" | "LCTRL" => 0xA2,
        "RCONTROL" | "RCTRL" => 0xA3,
        "LMENU" | "LALT" => 0xA4,
        "RMENU" | "RALT" => 0xA5,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "INSERT" => 0x2D,
        "DELETE" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PRIOR" | "PAGEUP" => 0x21,
        "NEXT" | "PAGEDOWN" => 0x22,
        "CAPITAL" | "CAPSLOCK" => 0x14,
        "LWIN" => 0x5B,
        "RWIN" => 0x5C,
        "OEM_1" => 0xBA,
        "OEM_PLUS" => 0xBB,
        "OEM_COMMA" => 0xBC,
        "OEM_MINUS" => 0xBD,
        "OEM_PERIOD" => 0xBE,
        "OEM_2" => 0xBF,
        "OEM_3" => 0xC0,
        "OEM_4" => 0xDB,
        "OEM_5" => 0xDC,
        "OEM_6" => 0xDD,
        "OEM_7" => 0xDE,
        _ => {
            return Err(HostError::InvalidArgs(
                "vk".into(),
                format!("未知键名: {raw}"),
            ));
        }
    };
    Ok(vk)
}

pub(super) fn link_cts_cancel(
    global_cancel: Arc<AtomicBool>,
    cts_flag: Option<Arc<AtomicBool>>,
) -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let done = Arc::new(AtomicBool::new(false));
    let Some(cts) = cts_flag else {
        return (global_cancel, done);
    };
    let combined = Arc::new(AtomicBool::new(
        global_cancel.load(Ordering::Acquire) || cts.load(Ordering::Acquire),
    ));
    let combined_bg = combined.clone();
    let done_bg = done.clone();
    tokio::spawn(async move {
        while !done_bg.load(Ordering::Acquire) {
            if global_cancel.load(Ordering::Acquire) || cts.load(Ordering::Acquire) {
                combined_bg.store(true, Ordering::Release);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });
    (combined, done)
}

#[cfg(test)]
mod path_sandbox_tests {
    use super::*;

    #[test]
    fn resolve_under_allows_new_files_and_blocks_traversal_and_junction_escape() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("bgi-sandbox-{}-{nonce}", std::process::id()));
        let root = base.join("project");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "top-secret").unwrap();

        assert!(resolve_under(&root, "../outside/secret.txt").is_err());
        assert!(resolve_under(&root, "C:/Windows/win.ini").is_err());
        let new_file = resolve_under(&root, "records/sub/out.json").unwrap();
        assert!(new_file.ends_with(Path::new("records").join("sub").join("out.json")));

        #[cfg(windows)]
        {
            let link = root.join("escape_link");
            let status = std::process::Command::new("cmd")
                .args([
                    "/c",
                    "mklink",
                    "/J",
                    &link.to_string_lossy(),
                    &outside.to_string_lossy(),
                ])
                .status();
            if status.is_ok_and(|s| s.success()) {
                assert!(resolve_under(&root, "escape_link/secret.txt").is_err());
                assert!(resolve_under(&root, "escape_link/new_dir/out.json").is_err());
                let _ = std::fs::remove_dir(&link);
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

