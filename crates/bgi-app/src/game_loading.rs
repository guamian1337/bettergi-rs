//! 原神自动启动与自动进入游戏（开门）（对齐 C# `GenshinStartConfig` / `GenshinHdrRegistryHelper` / `GameLoadingTrigger`）。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use bgi_control::{GenshinStartConfig, LogLevel, LogPublisher};
use bgi_pathing::OcrHit;
use bgi_task::UiCategory;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

use crate::cv_service::CvOcrServices;

const HDR_ENTRY_NAME: &str = "WINDOWS_HDR_ON_h3132281285";
const HDR_PARENT_KEYS: &[&str] = &[
    r"Software\miHoYo\原神",
    r"Software\miHoYo\Genshin Impact",
];

const GAME_LOADING_TICK_INTERVAL: Duration = Duration::from_secs(2);
const GAME_LOADING_TIMEOUT: Duration = Duration::from_secs(5 * 60);

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn read_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let value_w = to_wide_null(value_name);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status.is_err() {
        return None;
    }

    let mut reg_type = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;
    let query_size = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        )
    };
    if query_size.is_err() || byte_len == 0 || reg_type != REG_SZ {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return None;
    }

    let mut buf = vec![0u8; byte_len as usize];
    let query_val = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut byte_len),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if query_val.is_err() {
        return None;
    }

    let wide: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    let text = String::from_utf16_lossy(&wide).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// 在给定安装目录或可执行文件路径中解析出真实的 `YuanShen.exe` / `GenshinImpact.exe`。
pub(crate) fn resolve_genshin_exe_from_path(raw: &Path) -> Option<PathBuf> {
    if raw.is_file() {
        return Some(raw.to_path_buf());
    }
    if !raw.is_dir() {
        return None;
    }
    let candidates = [
        raw.join("YuanShen.exe"),
        raw.join("Genshin Impact Game").join("YuanShen.exe"),
        raw.join("GenshinImpact.exe"),
        raw.join("Genshin Impact Game").join("GenshinImpact.exe"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// 自动探测本机原神安装路径（注册表 Uninstall / 米哈游启动器 HYP / 常见磁盘目录）。
pub(crate) fn detect_genshin_install_path() -> Option<PathBuf> {
    let reg_sources: &[(HKEY, &str, &str)] = &[
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\miHoYo\HYP\1_1\hk4e_cn",
            "GameInstallPath",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\miHoYo\HYP\1_1\hk4e_global",
            "GameInstallPath",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\原神",
            "InstallPath",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Genshin Impact",
            "InstallPath",
        ),
    ];

    for &(root, subkey, value_name) in reg_sources {
        if let Some(dir) = read_reg_sz(root, subkey, value_name)
            && let Some(exe) = resolve_genshin_exe_from_path(Path::new(&dir))
        {
            return Some(exe);
        }
    }

    for drive in ['C', 'D', 'E', 'F'] {
        let probes = [
            format!(r"{drive}:\Program Files\Genshin Impact\Genshin Impact Game\YuanShen.exe"),
            format!(r"{drive}:\Program Files\Genshin Impact\Genshin Impact Game\GenshinImpact.exe"),
            format!(r"{drive}:\Genshin Impact\Genshin Impact Game\YuanShen.exe"),
            format!(r"{drive}:\Genshin Impact\Genshin Impact Game\GenshinImpact.exe"),
        ];
        for p in probes {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }

    None
}

/// 关闭原神 HDR 注册表键（对齐 C# `GenshinHdrRegistryHelper.TryDisableHdr`）。
/// 返回实际被修改的注册表完整路径列表。
pub(crate) fn try_disable_genshin_hdr() -> Vec<String> {
    let mut updated = Vec::new();
    let value_w = to_wide_null(HDR_ENTRY_NAME);

    for &parent in HDR_PARENT_KEYS {
        let subkey_w = to_wide_null(parent);
        let mut hkey = HKEY::default();
        let open = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open.is_err() {
            continue;
        }

        let mut reg_type = REG_VALUE_TYPE::default();
        let mut val_buf = [0u8; 8];
        let mut byte_len = val_buf.len() as u32;
        let query = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(val_buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
        };
        if query.is_ok() && byte_len >= 4 {
            let current = u32::from_le_bytes([val_buf[0], val_buf[1], val_buf[2], val_buf[3]]);
            if current == 1 {
                let zero = 0u32.to_le_bytes();
                let set = unsafe {
                    RegSetValueExW(
                        hkey,
                        PCWSTR(value_w.as_ptr()),
                        Some(0),
                        REG_DWORD,
                        Some(&zero),
                    )
                };
                if set.is_ok() {
                    updated.push(format!(r"HKEY_CURRENT_USER\{parent}\{HDR_ENTRY_NAME}"));
                }
            }
        }
        unsafe {
            let _ = RegCloseKey(hkey);
        }
    }

    updated
}

/// 按命令行规则拆分启动参数（支持双引号包裹含空格参数）。
pub(crate) fn split_launch_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args
}

/// 判断给定原神可执行文件是否为 B 服客户端（`config.ini` 中 `channel=14`）。
pub(crate) fn is_bilibili_client(exe_path: &Path) -> bool {
    let Some(dir) = exe_path.parent() else {
        return false;
    };
    let config_ini = dir.join("config.ini");
    let Ok(content) = std::fs::read_to_string(config_ini) else {
        return false;
    };
    content.lines().any(|line| {
        let kv = line.trim();
        kv.starts_with("channel=") && kv.ends_with("14")
    })
}

/// 解析目标路径并启动原神进程。
pub(crate) fn launch_genshin_process(
    cfg: &GenshinStartConfig,
    log_pub: &LogPublisher,
) -> Result<PathBuf, String> {
    let configured = cfg.install_path.trim();
    let exe_path = if !configured.is_empty() {
        resolve_genshin_exe_from_path(Path::new(configured)).ok_or_else(|| {
            format!("配置的原神路径无效或未找到可执行文件: {configured}")
        })?
    } else {
        detect_genshin_install_path().ok_or_else(|| {
            "未能自动探测到原神安装路径，请在设置中手动选择 YuanShen.exe / GenshinImpact.exe"
                .to_string()
        })?
    };

    if cfg.auto_disable_hdr {
        let disabled = try_disable_genshin_hdr();
        if !disabled.is_empty() {
            log_pub.emit(
                LogLevel::Info,
                "GameLoading",
                format!("启动前已自动关闭原神 HDR: {}", disabled.join(", ")),
            );
        }
    }

    let args = split_launch_args(&cfg.start_args);
    let mut cmd = Command::new(&exe_path);
    if !args.is_empty() {
        cmd.args(&args);
    }
    if let Some(parent) = exe_path.parent() {
        cmd.current_dir(parent);
    }
    cmd.spawn()
        .map_err(|e| format!("启动原神失败 ({}): {e}", exe_path.display()))?;

    log_pub.emit(
        LogLevel::Info,
        "GameLoading",
        format!(
            "已启动原神进程: {}{}",
            exe_path.display(),
            if args.is_empty() {
                String::new()
            } else {
                format!(" {}", args.join(" "))
            }
        ),
    );
    Ok(exe_path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GameLoadingAction {
    ConfirmAgePrompt { x: i32, y: i32 },
    EnterGame { x: i32, y: i32, matched_text: String },
    ClaimWelkinMoon { x: i32, y: i32, matched_text: String },
}

/// 根据全屏 OCR 命中结果判断当前启动加载页需要执行的动作（纯函数，便于单测）。
pub(crate) fn evaluate_game_loading_ocr(
    hits: &[OcrHit],
    width: u32,
    height: u32,
) -> Option<GameLoadingAction> {
    let cx = (width / 2) as i32;
    let cy = (height / 2) as i32;

    // 1. 适龄提示 / 监护弹窗
    let has_age_prompt = hits
        .iter()
        .any(|h| h.text.contains("适龄") || h.text.contains("监护"));
    if has_age_prompt {
        let confirm = hits
            .iter()
            .find(|h| {
                h.text.contains("确认")
                    || h.text.contains("确定")
                    || h.text.contains("我知道了")
                    || h.text.eq_ignore_ascii_case("Confirm")
            })
            .map(|h| (h.center_x, h.center_y))
            .unwrap_or(((width as f32 * 0.5) as i32, (height as f32 * 0.72) as i32));
        return Some(GameLoadingAction::ConfirmAgePrompt {
            x: confirm.0,
            y: confirm.1,
        });
    }

    // 2. 点击进入 / 开门 / 顶号二次确认
    if let Some(hit) = hits.iter().find(|h| {
        let lower = h.text.to_ascii_lowercase();
        h.text.contains("点击进入")
            || h.text.contains("进入游戏")
            || lower.contains("click to begin")
            || lower.contains("start game")
    }) {
        return Some(GameLoadingAction::EnterGame {
            x: hit.center_x,
            y: hit.center_y,
            matched_text: hit.text.clone(),
        });
    }

    // 3. 空月祝福（月卡）领取弹窗
    if let Some(hit) = hits.iter().find(|h| {
        let lower = h.text.to_ascii_lowercase();
        h.text.contains("空月祝福")
            || h.text.contains("点击空白处继续")
            || lower.contains("blessing of the welkin moon")
            || lower.contains("click anywhere to continue")
    }) {
        return Some(GameLoadingAction::ClaimWelkinMoon {
            x: cx,
            y: cy,
            matched_text: hit.text.clone(),
        });
    }

    None
}

/// 自动进入游戏（开门）会话状态机。
pub(crate) struct GameLoadingSession {
    active: bool,
    started_at: Instant,
    last_tick: Option<Instant>,
    bili_client: bool,
    enter_clicked: bool,
}

impl Default for GameLoadingSession {
    fn default() -> Self {
        Self {
            active: false,
            started_at: Instant::now(),
            last_tick: None,
            bili_client: false,
            enter_clicked: false,
        }
    }
}

impl GameLoadingSession {
    pub(crate) fn start(&mut self, enabled: bool, install_path: &str) {
        if !enabled {
            self.active = false;
            return;
        }
        self.active = true;
        self.started_at = Instant::now();
        self.last_tick = None;
        self.enter_clicked = false;
        let path = install_path.trim();
        self.bili_client = if !path.is_empty() {
            is_bilibili_client(Path::new(path))
        } else {
            false
        };
    }

    pub(crate) fn stop(&mut self) {
        self.active = false;
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick(
        &mut self,
        hwnd: isize,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        cv_ocr: &CvOcrServices,
        log_pub: &LogPublisher,
    ) {
        if !self.active {
            return;
        }
        if self.started_at.elapsed() >= GAME_LOADING_TIMEOUT {
            self.active = false;
            log_pub.emit(
                LogLevel::Info,
                "GameLoading",
                "自动开门已达到 5 分钟上限，自动停止",
            );
            return;
        }
        if self
            .last_tick
            .is_some_and(|t| t.elapsed() < GAME_LOADING_TICK_INTERVAL)
        {
            return;
        }
        self.last_tick = Some(Instant::now());

        // 1. 检测是否已进入大世界主界面或秘境/菜单界面
        let category = cv_ocr.classify_ui_step(bytes, width, height, is_bgr24);
        if matches!(category, UiCategory::Gameplay | UiCategory::Menu) {
            self.active = false;
            log_pub.emit(
                LogLevel::Info,
                "GameLoading",
                "自动开门：已检测到进入游戏主界面，停止检测",
            );
            return;
        }

        // 2. 全屏 OCR 检测启动加载/适龄提示/开门/空月祝福（非阻塞 try_lock，避免 OCR 繁忙时阻塞抓图循环）
        let Some(ocr_res) = cv_ocr.try_ocr_roi_step_with_level(
            bytes,
            width,
            height,
            is_bgr24,
            0.0,
            0.0,
            1.0,
            1.0,
            LogLevel::Debug,
        ) else {
            return;
        };
        let hits = match ocr_res {
            Ok(h) => h,
            Err(_) => return,
        };

        if let Some(action) = evaluate_game_loading_ocr(&hits, width, height) {
            match action {
                GameLoadingAction::ConfirmAgePrompt { x, y } => {
                    log_pub.emit(
                        LogLevel::Info,
                        "GameLoading",
                        format!("检测到适龄提示弹窗，点击确认 ({x}, {y})"),
                    );
                    bgi_input::mouse_left_click_client_checked(hwnd, x, y);
                }
                GameLoadingAction::EnterGame {
                    x,
                    y,
                    matched_text,
                } => {
                    log_pub.emit(
                        LogLevel::Info,
                        "GameLoading",
                        format!("检测到「{matched_text}」，自动点击进入游戏 ({x}, {y})"),
                    );
                    bgi_input::mouse_left_click_client_checked(hwnd, x, y);
                    self.enter_clicked = true;
                }
                GameLoadingAction::ClaimWelkinMoon {
                    x,
                    y,
                    matched_text,
                } => {
                    log_pub.emit(
                        LogLevel::Info,
                        "GameLoading",
                        format!("检测到「{matched_text}」，自动点击领取空月祝福 ({x}, {y})"),
                    );
                    bgi_input::mouse_left_click_client_checked(hwnd, x, y);
                }
            }
            return;
        }

        // 3. B 服登录页：尚未点击进入游戏时，识别“登录”或“同意”按钮
        if self.bili_client
            && !self.enter_clicked
            && let Some(hit) = hits
                .iter()
                .find(|h| h.text.contains("登录") || h.text.contains("同意"))
        {
            log_pub.emit(
                LogLevel::Info,
                "GameLoading",
                format!(
                    "B服客户端检测到「{}」，点击 ({}, {})",
                    hit.text, hit.center_x, hit.center_y
                ),
            );
            bgi_input::mouse_left_click_client_checked(hwnd, hit.center_x, hit.center_y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(text: &str, x: i32, y: i32) -> OcrHit {
        OcrHit {
            text: text.to_string(),
            center_x: x,
            center_y: y,
            confidence: 0.99,
        }
    }

    #[test]
    fn splits_quoted_and_plain_launch_args() {
        let args = split_launch_args(
            r#"-popupwindow -screen-width 1920 -screen-height 1080 -logFile "D:\my logs\gi.log""#,
        );
        assert_eq!(
            args,
            vec![
                "-popupwindow",
                "-screen-width",
                "1920",
                "-screen-height",
                "1080",
                "-logFile",
                r"D:\my logs\gi.log"
            ]
        );
    }

    #[test]
    fn evaluates_age_prompt_enter_game_and_welkin_moon() {
        let age = evaluate_game_loading_ocr(
            &[hit("适龄提示", 960, 300), hit("确认", 960, 760)],
            1920,
            1080,
        );
        assert_eq!(
            age,
            Some(GameLoadingAction::ConfirmAgePrompt { x: 960, y: 760 })
        );

        let enter = evaluate_game_loading_ocr(&[hit("点击进入", 960, 920)], 1920, 1080);
        assert_eq!(
            enter,
            Some(GameLoadingAction::EnterGame {
                x: 960,
                y: 920,
                matched_text: "点击进入".to_string()
            })
        );

        let welkin = evaluate_game_loading_ocr(&[hit("空月祝福", 960, 200)], 1920, 1080);
        assert_eq!(
            welkin,
            Some(GameLoadingAction::ClaimWelkinMoon {
                x: 960,
                y: 540,
                matched_text: "空月祝福".to_string()
            })
        );
    }
}
