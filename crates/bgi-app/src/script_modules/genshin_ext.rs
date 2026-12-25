//! `genshin` 扩展宿主模块：高内聚实现 `chooseTalkOption`、`teleportToStatue`、`clearPartyCache`、
//! `moveMapTo`、`setTime`、`blessingOfTheWelkinMoon`、`goToAdventurersGuild`。
//!
//! 严格对齐 C# `Dependence/Genshin.cs` 与对应 Job 类。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use bgi_pathing::{PathExecutor, PathingTaskFile};
use bgi_script::{HostError, HostFuture, HostModule, HostValue, MethodSpec};
use serde_json::Value;

use crate::script_host::{CoreHostKernel, ScriptHostRuntime};

pub(crate) struct GenshinExtModule {
    runtime: Option<Arc<ScriptHostRuntime>>,
    cancel: Arc<AtomicBool>,
    next_handle: Arc<AtomicU64>,
}

impl GenshinExtModule {
    pub(crate) fn new(
        runtime: Option<Arc<ScriptHostRuntime>>,
        cancel: Arc<AtomicBool>,
        next_handle: Arc<AtomicU64>,
    ) -> Self {
        Self {
            runtime,
            cancel,
            next_handle,
        }
    }
}

const METHODS: &[MethodSpec] = &[
    MethodSpec::sync("clearPartyCache"),
    MethodSpec::async_("teleportToStatue"),
    MethodSpec::async_("chooseTalkOption"),
    MethodSpec::async_("moveMapTo"),
    MethodSpec::async_("setTime"),
    MethodSpec::async_("blessingOfTheWelkinMoon"),
    MethodSpec::async_("goToAdventurersGuild"),
];

impl HostModule for GenshinExtModule {
    fn namespace(&self) -> &'static str {
        "genshin"
    }

    fn methods(&self) -> &'static [MethodSpec] {
        METHODS
    }

    fn call_sync(&self, method: &str, _args: Vec<HostValue>) -> Result<HostValue, HostError> {
        match method {
            // Rust 侧队伍识别不做跨脚本的静态名称缓存，调用为安全 no-op。
            "clearPartyCache" => Ok(Value::Null),
            _ => Err(HostError::Unimplemented(format!("genshin.{method}"))),
        }
    }

    fn call_async(&self, method: &str, args: Vec<HostValue>) -> HostFuture {
        let runtime = self.runtime.clone();
        let cancel = self.cancel.clone();
        let task_id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        let method = method.to_string();
        Box::pin(async move {
            let Some(runtime) = runtime else {
                return Err(HostError::Runtime(
                    format!("genshin.{method}"),
                    "未绑定游戏运行环境".into(),
                ));
            };
            match method.as_str() {
                "teleportToStatue" => {
                    let _ = task_id;
                    tokio::task::spawn_blocking(move || {
                        CoreHostKernel::tp_to_statue(runtime, cancel)?;
                        Ok(Value::Null)
                    })
                    .await
                    .map_err(|e| {
                        HostError::Runtime("genshin.teleportToStatue".into(), e.to_string())
                    })?
                }
                "chooseTalkOption" => {
                    let option = args
                        .first()
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if option.is_empty() {
                        return Err(HostError::InvalidArgs(
                            "genshin.chooseTalkOption".into(),
                            "选项文本不能为空".into(),
                        ));
                    }
                    let skip_times = args
                        .get(1)
                        .and_then(Value::as_u64)
                        .unwrap_or(10)
                        .clamp(1, 50) as usize;
                    tokio::task::spawn_blocking(move || {
                        choose_talk_option_blocking(&runtime, &cancel, &option, skip_times)
                    })
                    .await
                    .map_err(|e| {
                        HostError::Runtime("genshin.chooseTalkOption".into(), e.to_string())
                    })?
                }
                "moveMapTo" => {
                    let x = parse_f64_arg(&args, 0, "genshin.moveMapTo")?;
                    let y = parse_f64_arg(&args, 1, "genshin.moveMapTo")?;
                    tokio::task::spawn_blocking(move || {
                        move_map_to_blocking(&runtime, &cancel, x, y)?;
                        Ok(Value::Null)
                    })
                    .await
                    .map_err(|e| HostError::Runtime("genshin.moveMapTo".into(), e.to_string()))?
                }
                "setTime" => {
                    let hour = parse_int_or_str(&args, 0, "genshin.setTime")?;
                    let minute = parse_int_or_str(&args, 1, "genshin.setTime")?;
                    if !(0..=24).contains(&hour) || !(0..=59).contains(&minute) {
                        return Err(HostError::InvalidArgs(
                            "genshin.setTime".into(),
                            format!("时间越界: {hour}:{minute}"),
                        ));
                    }
                    let time_str = format!("{hour:02}:{minute:02}");
                    tokio::task::spawn_blocking(move || {
                        let mut host = runtime.pathing_host(task_id, cancel);
                        crate::pathing_actions::run_set_time(&mut host, Some(&time_str))
                            .map_err(|e| HostError::Runtime("genshin.setTime".into(), e))?;
                        Ok(Value::Null)
                    })
                    .await
                    .map_err(|e| HostError::Runtime("genshin.setTime".into(), e.to_string()))?
                }
                "blessingOfTheWelkinMoon" => {
                    tokio::task::spawn_blocking(move || {
                        blessing_of_welkin_moon_blocking(&runtime, &cancel)?;
                        Ok(Value::Null)
                    })
                    .await
                    .map_err(|e| {
                        HostError::Runtime(
                            "genshin.blessingOfTheWelkinMoon".into(),
                            e.to_string(),
                        )
                    })?
                }
                "goToAdventurersGuild" => {
                    let country = args
                        .first()
                        .and_then(Value::as_str)
                        .unwrap_or("蒙德")
                        .trim()
                        .to_string();
                    tokio::task::spawn_blocking(move || {
                        go_to_adventurers_guild_blocking(&runtime, cancel, task_id, &country)?;
                        Ok(Value::Null)
                    })
                    .await
                    .map_err(|e| {
                        HostError::Runtime("genshin.goToAdventurersGuild".into(), e.to_string())
                    })?
                }
                _ => Err(HostError::Unimplemented(format!("genshin.{method}"))),
            }
        })
    }
}

fn parse_f64_arg(args: &[HostValue], idx: usize, ctx: &str) -> Result<f64, HostError> {
    args.get(idx)
        .and_then(|v| v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()))
        .ok_or_else(|| HostError::InvalidArgs(ctx.into(), format!("缺少有效数字参数 #{idx}")))
}

fn parse_int_or_str(args: &[HostValue], idx: usize, ctx: &str) -> Result<i64, HostError> {
    args.get(idx)
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
        .ok_or_else(|| HostError::InvalidArgs(ctx.into(), format!("缺少有效整数参数 #{idx}")))
}

/// 对齐 C# `ChooseTalkOptionTask.SingleSelectText`：
/// 在右侧对话选项区域 OCR 识别选项文字；未出现选项时按空格推进并等待 500ms；
/// 首次识别到文字后等待 1000ms 重新截图确认文本展示完整，命中后点击对应选项中心。
fn choose_talk_option_blocking(
    runtime: &ScriptHostRuntime,
    cancel: &AtomicBool,
    option: &str,
    skip_times: usize,
) -> Result<HostValue, HostError> {
    let mut first_ocr_option = true;
    for _ in 0..skip_times {
        if cancel.load(Ordering::Acquire) {
            return Err(HostError::Cancelled);
        }
        let frame = runtime.capture_frame(cancel)?;
        let ocr_hits = runtime
            .cv_ocr
            .ocr_roi_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                0.62,
                0.12,
                0.98,
                0.90,
            )
            .map_err(|e| HostError::Runtime("genshin.chooseTalkOption".into(), e))?;

        let non_empty: Vec<_> = ocr_hits
            .iter()
            .filter(|r| !r.text.trim().is_empty())
            .collect();
        if non_empty.is_empty() {
            let _pause = runtime.pauses.pause();
            bgi_input::key_tap(0x20, 50); // VK_SPACE
            crate::script_macro::sleep_cancelable(500, cancel)
                .map_err(|_| HostError::Cancelled)?;
            continue;
        }
        if first_ocr_option {
            first_ocr_option = false;
            crate::script_macro::sleep_cancelable(1000, cancel)
                .map_err(|_| HostError::Cancelled)?;
            continue;
        }
        if let Some(hit) = non_empty.iter().find(|r| r.text.contains(option)) {
            let _pause = runtime.pauses.pause();
            bgi_input::mouse_left_click_client_checked(runtime.hwnd, hit.center_x, hit.center_y);
            crate::script_macro::sleep_cancelable(300, cancel)
                .map_err(|_| HostError::Cancelled)?;
            return Ok(Value::Bool(true));
        }
        let _pause = runtime.pauses.pause();
        bgi_input::key_tap(0x20, 50);
        crate::script_macro::sleep_cancelable(500, cancel).map_err(|_| HostError::Cancelled)?;
    }
    Ok(Value::Bool(false))
}

/// 对齐 C# `Genshin.MoveMapTo`：通过大地图 SIFT 定位循环拖拽，将 `(target_x, target_y)` 移入视口安全区。
fn move_map_to_blocking(
    runtime: &ScriptHostRuntime,
    cancel: &AtomicBool,
    target_x: f64,
    target_y: f64,
) -> Result<(), HostError> {
    for _ in 0..16 {
        if cancel.load(Ordering::Acquire) {
            return Err(HostError::Cancelled);
        }
        let frame = runtime.capture_frame(cancel)?;
        let proj = runtime
            .cv_ocr
            .locate_bigmap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map_err(|e| HostError::Runtime("genshin.moveMapTo".into(), e))?;
        let Some((p, _)) = proj else {
            return Err(HostError::Runtime(
                "genshin.moveMapTo".into(),
                "当前未处于大地图或无法定位大地图".into(),
            ));
        };
        let w = frame.width as f64;
        let h = frame.height as f64;
        let sx = ((p.game_tl_x as f64 - target_x) / (p.game_tl_x as f64 - p.game_br_x as f64)) * w;
        let sy = ((p.game_tl_y as f64 - target_y) / (p.game_tl_y as f64 - p.game_br_y as f64)) * h;
        if sx >= 160.0 && sx <= w - 160.0 && sy >= 120.0 && sy <= h - 120.0 {
            return Ok(());
        }
        let dx = ((w * 0.5 - sx).clamp(-w * 0.38, w * 0.38)).round() as i32;
        let dy = ((h * 0.5 - sy).clamp(-h * 0.38, h * 0.38)).round() as i32;
        let cx = (w * 0.5).round() as i32;
        let cy = (h * 0.5).round() as i32;
        {
            let _pause = runtime.pauses.pause();
            bgi_input::mouse_drag_client(runtime.hwnd, cx, cy, cx + dx, cy + dy);
        }
        crate::script_macro::sleep_cancelable(350, cancel).map_err(|_| HostError::Cancelled)?;
    }
    Err(HostError::Runtime(
        "genshin.moveMapTo".into(),
        format!("拖拽多次仍未将 ({target_x:.1}, {target_y:.1}) 移入大地图可视区"),
    ))
}

/// 对齐 C# `BlessingOfTheWelkinMoonTask`：检测空月祝福/原石弹窗，连续双击跳过直至连续 3 帧消失。
fn blessing_of_welkin_moon_blocking(
    runtime: &ScriptHostRuntime,
    cancel: &AtomicBool,
) -> Result<(), HostError> {
    let is_welkin_frame = |frame: &bgi_capture::CapturedFrame| -> Result<bool, HostError> {
        let hits = runtime
            .cv_ocr
            .ocr_roi_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                0.25,
                0.08,
                0.75,
                0.92,
            )
            .map_err(|e| HostError::Runtime("genshin.blessingOfTheWelkinMoon".into(), e))?;
        Ok(hits.iter().any(|h| {
            h.text.contains("空月祝福")
                || h.text.contains("点击屏幕")
                || h.text.contains("原石")
        }))
    };

    let first = runtime.capture_frame(cancel)?;
    if !is_welkin_frame(&first)? {
        return Ok(());
    }
    let click_x = ((100.0 / 1920.0) * first.width as f64).round() as i32;
    let click_y = ((100.0 / 1080.0) * first.height as f64).round() as i32;
    let mut clear_streak = 0u32;
    for _ in 0..20 {
        if cancel.load(Ordering::Acquire) {
            return Err(HostError::Cancelled);
        }
        if clear_streak == 0 {
            let _pause = runtime.pauses.pause();
            bgi_input::mouse_left_click_client_checked(runtime.hwnd, click_x, click_y);
            crate::script_macro::sleep_cancelable(100, cancel).map_err(|_| HostError::Cancelled)?;
            bgi_input::mouse_left_click_client_checked(runtime.hwnd, click_x, click_y);
        }
        crate::script_macro::sleep_cancelable(500, cancel).map_err(|_| HostError::Cancelled)?;
        let frame = runtime.capture_frame(cancel)?;
        if is_welkin_frame(&frame)? {
            clear_streak = 0;
        } else {
            clear_streak += 1;
            if clear_streak >= 3 {
                break;
            }
        }
    }
    Ok(())
}

fn resolve_adventurers_guild_path(
    assets_dir: &std::path::Path,
    pathing_dir: &std::path::Path,
    country: &str,
) -> Option<std::path::PathBuf> {
    let candidates = [
        assets_dir
            .join("GameTask")
            .join("Common")
            .join("Element")
            .join("Assets")
            .join("Json")
            .join(format!("冒险家协会_{country}.json")),
        assets_dir
            .join("AutoPathing")
            .join("冒险家协会")
            .join(format!("{country}.json")),
        assets_dir
            .join("AutoPathing")
            .join(format!("冒险家协会-{country}.json")),
        pathing_dir
            .join("冒险家协会")
            .join(format!("{country}.json")),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn parse_guild_task_json(text: &str) -> Result<PathingTaskFile, serde_json::Error> {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(trimmed)
}

/// 对齐 C# `GoToAdventurersGuildTask`：查找内置冒险家协会寻路 JSON 并通过 `PathExecutor` 执行。
fn go_to_adventurers_guild_blocking(
    runtime: &ScriptHostRuntime,
    cancel: Arc<AtomicBool>,
    task_id: u64,
    country: &str,
) -> Result<(), HostError> {
    let Some(path) =
        resolve_adventurers_guild_path(&runtime.assets_dir, &runtime.pathing_dir, country)
    else {
        return Err(HostError::Runtime(
            "genshin.goToAdventurersGuild".into(),
            format!("未找到「{country}」冒险家协会寻路路线文件"),
        ));
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|e| HostError::Io(format!("读取冒险家协会路线失败: {e}")))?;
    let task: PathingTaskFile = parse_guild_task_json(&text)
        .map_err(|e| HostError::Runtime("genshin.goToAdventurersGuild".into(), e.to_string()))?;
    let mut host = runtime.pathing_host(task_id, cancel);
    let result = PathExecutor::run(&mut host, &format!("冒险家协会-{country}"), &task);
    bgi_input::release_all_keys();
    result.map_err(|e| HostError::Runtime("genshin.goToAdventurersGuild".into(), e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_adventurers_guild_path_finds_and_parses_builtin_assets() {
        let ws_assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets");
        if !ws_assets.join("GameTask").join("Common").join("Element").join("Assets").join("Json").is_dir() {
            return;
        }
        let empty_pathing = std::path::Path::new("nonexistent-pathing-dir");
        for country in ["蒙德", "璃月", "稻妻", "须弥", "枫丹", "挪德卡莱"] {
            let path = resolve_adventurers_guild_path(&ws_assets, empty_pathing, country)
                .unwrap_or_else(|| panic!("missing adventurers guild json for {country}"));
            let text = std::fs::read_to_string(&path).unwrap();
            let parsed: PathingTaskFile = parse_guild_task_json(&text)
                .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
            assert!(!parsed.positions.is_empty(), "empty route in {}", path.display());
        }
    }
}
