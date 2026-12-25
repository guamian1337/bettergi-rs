//! 高频日常套件与一条龙调度（Milestone 5）：
//! - `AutoMusicGame`: 1920x1080 基准 6 键音符像素 B 通道管线识别与长按/短按（`A/S/D/J/K/L`）。
//! - `UseRedeemCode`: 自动前往 设置 -> 账户 -> 兑换码，粘贴并提交批量兑换码，支持成功确认与失败清除。
//! - `AutoBoss`: 支持 C# `AutoBossData` 全部国家/Boss，通过本地路线 `GameTask/AutoBoss/Assets/Pathing` 或 `tp.json` 寻路讨伐与领取征讨之花。
//! - `AutoStygianOnslaught`: 幽境危战挑战循环（开始挑战 -> `AutoFight` -> 地脉花领奖 -> 下一轮/退出）。
//! - `OneDragon`: 可排序、可断点续跑的一条龙调度器（邮件/浓缩树脂/派遣/秘境/首领/危战/地脉/每日奖励/尘歌壶/配置组），可选完成后推送通知。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bgi_control::{
    AutoBossConfig, AutoDomainConfig, AutoLeyLineConfig, AutoMusicGameConfig, AutoStygianConfig,
    LogLevel, LogPublisher, NotificationConfig, OneDragonConfig, OneDragonStepKind,
    UseRedeemCodeConfig,
};
use bgi_pathing::{PathExecutor, PathingHost, TpTask};

use crate::domain_leyline::{
    ocr_find_text, resolve_game_task_dir, run_auto_domain, run_auto_ley_line,
    walk_until_interact_prompt,
};
use crate::pathing_host::CorePathingHost;
use crate::script_group::{ProjectType, ScriptGroup};

const VK_F: u16 = 0x46;
const VK_F1: u16 = 0x70;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;

/// 对齐 C# `AutoBossData.CountryToBosses`。
#[allow(dead_code)]
pub fn supported_boss_groups() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        ("蒙德", &["急冻树", "无相之雷", "守望者·堕天"]),
        (
            "璃月",
            &[
                "爆炎树",
                "纯水精灵",
                "古岩龙蜥",
                "无相之岩",
                "遗迹巨蛇",
                "隐山猊兽",
            ],
        ),
        (
            "稻妻",
            &["无相之火", "恒常机关阵列", "雷音权现", "魔偶剑鬼", "无相之水"],
        ),
        (
            "须弥",
            &[
                "掣电树",
                "半永恒统辖矩阵",
                "翠翎恐蕈",
                "风蚀沙虫",
                "无相之草",
                "深罪浸礼者",
                "兆载永劫龙兽",
            ],
        ),
        (
            "枫丹",
            &[
                "歌裴莉娅的葬送",
                "科培琉司的劫罚",
                "实验性场力发生装置",
                "魔像督军",
                "千年珍珠骏麟",
                "水形幻人",
                "铁甲熔火帝皇",
            ],
        ),
        (
            "纳塔",
            &[
                "金焰绒翼龙暴君",
                "灵觉隐修的迷者",
                "秘源机兵·构型械",
                "秘源机兵·统御械",
                "熔岩辉龙像",
                "深邃摹结株",
                "贪食匿叶龙山王",
            ],
        ),
        (
            "挪德卡莱",
            &[
                "蕴光月守宫",
                "深黯魇语之主",
                "超重型陆巡舰·机动战垒",
                "霜夜巡天灵主",
                "蕴光月幻蝶",
                "重拳出击鸭",
            ],
        ),
        (
            "至冬",
            &["不灭衍生造物", "嵌合翼骏狮", "游雪的护刃", "浪涛锚定者"],
        ),
    ]
}

/// 解析用户输入的兑换码列表（支持换行/空格/中英文逗号/分号分隔）。
pub fn parse_redeem_codes(raw: &str) -> Vec<String> {
    raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；'))
        .map(str::trim)
        .filter(|s| s.len() >= 4)
        .map(ToString::to_string)
        .collect()
}

/// 将 1080p 绝对坐标按当前抓图分辨率缩放。
fn scale_xy(x1080: i32, y1080: i32, width: u32, height: u32) -> (i32, i32) {
    let sx = width.max(1) as f64 / 1920.0;
    let sy = height.max(1) as f64 / 1080.0;
    ((x1080 as f64 * sx).round() as i32, (y1080 as f64 * sy).round() as i32)
}

/// 向 Windows 剪贴板写入 UTF-16 文本（对齐 C# `Clipboard.SetDataObject`）。
fn set_clipboard_text(text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes_len = utf16.len() * std::mem::size_of::<u16>();

    unsafe {
        OpenClipboard(None).map_err(|e| format!("打开剪贴板失败: {e}"))?;
        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("清空剪贴板失败: {e}"))?;
            let hmem: HGLOBAL =
                GlobalAlloc(GMEM_MOVEABLE, bytes_len).map_err(|e| format!("分配剪贴板内存失败: {e}"))?;
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                return Err("GlobalLock 返回空指针".to_string());
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0)))
                .map_err(|e| format!("设置剪贴板数据失败: {e}"))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

/// 清空 Windows 剪贴板。
fn clear_clipboard() {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

/// 自动音游（6 键管线：A/S/D/J/K/L，基于 1920x1080 轨底线 y=921 的 B 通道阈值 < 220）。
pub(crate) fn run_auto_music_game(
    host: &mut CorePathingHost,
    cfg: &AutoMusicGameConfig,
) -> Result<(), String> {
    const MUSIC_KEYS: [(u16, i32); 6] = [
        (0x41, 417),  // A
        (0x53, 628),  // S
        (0x44, 844),  // D
        (0x4A, 1061), // J
        (0x4B, 1277), // K
        (0x4C, 1493), // L
    ];
    const KEY_Y_1080P: i32 = 921;

    host.on_log(
        LogLevel::Info,
        format!(
            "AutoMusicGame: 已启动 6 键自动演奏（管线={}, 最短按住={}ms），按 F9 或点停止退出",
            cfg.use_capture_pipeline, cfg.hold_min_ms
        ),
    );
    let min_hold = Duration::from_millis(cfg.hold_min_ms.max(80));
    let mut pressed = [false; 6];
    let mut pressed_at = [Instant::now(); 6];
    let mut cached_client_size: Option<(u32, u32)> = None;

    loop {
        if host.is_cancelled() {
            break;
        }

        // 先探测一次客户区尺寸，随后只抓 6 键水平窄带 ROI（~26KB/帧，替代 6.2MB/帧全屏回读）。
        let (full_w, full_h) = match cached_client_size {
            Some(sz) => sz,
            None => {
                let Some(init_frame) = host.capture_raw_frame()? else {
                    host.sleep_ms(5);
                    continue;
                };
                if init_frame.width == 0 || init_frame.height == 0 {
                    host.sleep_ms(5);
                    continue;
                }
                let sz = (init_frame.width, init_frame.height);
                cached_client_size = Some(sz);
                sz
            }
        };

        let (x_min, y_min) = scale_xy(412, KEY_Y_1080P - 3, full_w, full_h);
        let (x_max, y_max) = scale_xy(1500, KEY_Y_1080P + 4, full_w, full_h);
        let rx = x_min.max(0) as u32;
        let ry = y_min.max(0) as u32;
        let rw = ((x_max - x_min).max(16) as u32).min(full_w.saturating_sub(rx).max(1));
        let rh = ((y_max - y_min).max(4) as u32).min(full_h.saturating_sub(ry).max(1));

        let Some(frame) = host.capture_raw_roi(rx, ry, rw, rh)? else {
            host.sleep_ms(5);
            continue;
        };
        let w = frame.width as i32;
        let h = frame.height as i32;
        let bpp = if frame.format.is_bgr24() { 3usize } else { 4usize };
        let stride_bytes = (frame.width as usize) * bpp;
        let bytes = frame.data.as_slice();
        if w <= 0 || h <= 0 || bytes.len() < stride_bytes * (frame.height as usize) {
            cached_client_size = None;
            host.sleep_ms(5);
            continue;
        }

        for (idx, (vk, x1080)) in MUSIC_KEYS.iter().enumerate() {
            let (abs_x, abs_y) = scale_xy(*x1080, KEY_Y_1080P, full_w, full_h);
            let px = abs_x - rx as i32;
            let py = abs_y - ry as i32;
            if px < 0 || px >= w || py < 0 || py >= h {
                continue;
            }
            let offset = (py as usize) * stride_bytes + (px as usize) * bpp;
            if offset >= bytes.len() {
                continue;
            }
            // Capture 格式为 BGRA32 / BGR24，首个字节即 B 通道。
            let blue = bytes[offset];
            if pressed[idx] {
                if blue >= 220 && pressed_at[idx].elapsed() >= min_hold {
                    pressed[idx] = false;
                    host.key_up(*vk);
                }
            } else if blue < 220 {
                pressed[idx] = true;
                pressed_at[idx] = Instant::now();
                host.key_down(*vk);
            }
        }
        host.sleep_ms(5);
    }

    for (idx, (vk, _)) in MUSIC_KEYS.iter().enumerate() {
        if pressed[idx] {
            host.key_up(*vk);
        }
    }
    bgi_input::release_all_keys();
    Ok(())
}

/// 自动批量使用兑换码（对齐 C# `UseRedemptionCodeTask`）。
pub(crate) fn run_use_redeem_code(
    host: &mut CorePathingHost,
    cfg: &UseRedeemCodeConfig,
) -> Result<u32, String> {
    let codes = parse_redeem_codes(&cfg.codes_text);
    if codes.is_empty() {
        return Err("请输入至少一个有效的兑换码".to_string());
    }
    host.ensure_focus()?;
    host.on_log(
        LogLevel::Info,
        format!("UseRedeemCode: 准备使用 {} 个兑换码", codes.len()),
    );

    // 打开 ESC 菜单 -> 点击设置图标 (45, 825)
    host.key_tap(VK_ESCAPE, 50);
    host.sleep_ms(1100);
    if let Some(frame) = host.capture_raw_frame()? {
        let (sx, sy) = scale_xy(45, 825, frame.width, frame.height);
        host.mouse_left_click_client(sx, sy);
    } else {
        host.mouse_left_click_client(45, 825);
    }
    host.sleep_ms(1100);

    // 点击“账户” -> “前往兑换”
    if let Some((_, x, y)) = ocr_find_text(host, [0.02, 0.10, 0.25, 0.85], &["账户"])? {
        host.mouse_left_click_client(x, y);
        host.sleep_ms(400);
    } else {
        return Err("未能识别设置页面中的“账户”选项，请确认停留在主界面再运行".to_string());
    }

    if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.15, 0.96, 0.85], &["前往兑换"])? {
        host.mouse_left_click_client(x, y);
        host.sleep_ms(900);
    } else {
        return Err("未能识别“前往兑换”按钮".to_string());
    }

    if ocr_find_text(host, [0.25, 0.20, 0.75, 0.55], &["兑换奖励", "兑换码"])?.is_none() {
        return Err("未检测到兑换码输入框页面".to_string());
    }

    let mut redeemed = 0u32;
    for code in &codes {
        if host.is_cancelled() {
            clear_clipboard();
            return Err("使用兑换码已取消".to_string());
        }
        host.on_log(LogLevel::Info, format!("UseRedeemCode: 输入 {code}"));
        set_clipboard_text(code)?;
        host.sleep_ms(100);

        if let Some((_, px, py)) = ocr_find_text(host, [0.45, 0.35, 0.85, 0.72], &["粘贴"])? {
            host.mouse_left_click_client(px, py);
            host.sleep_ms(220);
        }
        if let Some((_, cx, cy)) =
            ocr_find_text(host, [0.45, 0.52, 0.85, 0.82], &["兑换"])?
        {
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(1000);
        }

        if ocr_find_text(host, [0.25, 0.25, 0.75, 0.75], &["兑换成功"])?.is_some() {
            host.on_log(LogLevel::Info, format!("UseRedeemCode: {code} 兑换成功"));
            if let Some((_, kx, ky)) =
                ocr_find_text(host, [0.30, 0.50, 0.75, 0.85], &["确认"])?
            {
                host.mouse_left_click_client(kx, ky);
            }
            redeemed += 1;
            host.sleep_ms(5100);
        } else {
            host.on_log(
                LogLevel::Warn,
                format!("UseRedeemCode: {code} 兑换未成功，执行清除"),
            );
            if let Some((_, rx, ry)) =
                ocr_find_text(host, [0.35, 0.35, 0.85, 0.78], &["清除"])?
            {
                host.mouse_left_click_client(rx, ry);
            }
            host.sleep_ms(500);
        }
    }

    clear_clipboard();
    for _ in 0..3 {
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(400);
    }
    Ok(redeemed)
}

/// 定位 `AutoBoss` 路径文件（对齐 C# `AutoBoss/Assets/Pathing` 平铺布局：`<boss_name>前往.json`，
/// 特殊 Boss 回退 `<boss_name>强制传送.json`；跳过 `*键鼠前往.json` 宏文件；兼容旧式子目录）。
fn find_boss_path_files(assets_dir: &Path, boss_name: &str) -> Vec<PathBuf> {
    let boss_name = boss_name.trim();
    if boss_name.is_empty() {
        return Vec::new();
    }
    let base = resolve_game_task_dir(assets_dir)
        .join("AutoBoss")
        .join("Assets")
        .join("Pathing");

    let primary = base.join(format!("{boss_name}前往.json"));
    if primary.is_file() {
        return vec![primary];
    }
    let force_tp = base.join(format!("{boss_name}强制传送.json"));
    if force_tp.is_file() {
        return vec![force_tp];
    }

    let dir = base.join(boss_name);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| !n.contains("键鼠"))
        })
        .collect();
    files.sort();
    files
}

/// 从征讨之花弹窗或 Boss 战后原地领取奖励（返回 false 表示原粹树脂不足以继续）。
fn claim_boss_reward(host: &mut CorePathingHost) -> Result<bool, String> {
    if !walk_until_interact_prompt(host, 12, &["征讨之花", "接触", "花"])? {
        host.on_log(LogLevel::Warn, "AutoBoss: 未检测到征讨之花交互提示，跳过本轮领奖".into());
        return Ok(true);
    }
    host.key_tap(VK_F, 50);
    host.sleep_ms(900);

    if ocr_find_text(host, [0.25, 0.25, 0.75, 0.75], &["补充", "不足"])?.is_some() {
        host.on_log(LogLevel::Info, "AutoBoss: 原粹树脂不足，停止讨伐".into());
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(400);
        return Ok(false);
    }
    if let Some((_, ux, uy)) =
        ocr_find_text(host, [0.25, 0.35, 0.85, 0.82], &["使用", "浓缩", "原粹"])?
    {
        host.mouse_left_click_client(ux, uy);
        host.sleep_ms(1200);
    }
    Ok(true)
}

/// 自动首领讨伐（对齐 C# `AutoBossTask` 核心循环）。
pub(crate) fn run_auto_boss(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoBossConfig,
) -> Result<u32, String> {
    let target_rounds = if cfg.specify_run_count {
        cfg.rounds.max(1)
    } else {
        20
    };
    let boss_paths = find_boss_path_files(assets_dir, &cfg.boss_name);
    let strategy = if cfg.strategy.trim().is_empty() {
        None
    } else {
        Some(cfg.strategy.as_str())
    };
    host.ensure_focus()?;
    host.on_log(
        LogLevel::Info,
        format!(
            "AutoBoss: 开始讨伐 {}（{} 轮，本地路线={} 个）",
            cfg.boss_name,
            target_rounds,
            boss_paths.len()
        ),
    );

    let mut completed = 0u32;
    let mut need_nav = !boss_paths.is_empty();

    for round in 0..target_rounds {
        if host.is_cancelled() {
            return Err("自动首领讨伐已取消".to_string());
        }
        host.on_log(
            LogLevel::Info,
            format!("AutoBoss: 第 {}/{} 轮 -> {}", round + 1, target_rounds, cfg.boss_name),
        );

        if need_nav && let Some(path_file) = boss_paths.first() {
            let (_, script) = bgi_pathing::load_path_file(path_file)
                .map_err(|e| format!("读取 Boss 路线失败 {}: {e}", path_file.display()))?;
            if let Err(e) = PathExecutor::run(host, &path_file.display().to_string(), &script) {
                host.on_log(LogLevel::Warn, format!("AutoBoss 路线导航警告: {e}"));
            }
        }

        // 部分 Boss（歌裴莉娅/纯水精灵/重拳出击鸭）需先与机关对话开启战斗。
        if matches!(
            cfg.boss_name.as_str(),
            "歌裴莉娅的葬送" | "科培琉司的劫罚" | "纯水精灵" | "重拳出击鸭"
        ) && walk_until_interact_prompt(host, 6, &["挑战", "对话", "启动", "开始"])?
        {
            host.key_tap(VK_F, 50);
            host.sleep_ms(1200);
        }

        crate::fight_host::run_fight_action(host, strategy)?;
        host.sleep_ms(1200);

        let can_continue = claim_boss_reward(host)?;
        if !can_continue {
            break;
        }
        completed += 1;

        if cfg.return_to_statue_after_each && round + 1 < target_rounds {
            // 返回最近神像需地图上有锚点，此处按传送重进并重新跑图。
            need_nav = !boss_paths.is_empty();
            host.sleep_ms(3000);
        } else {
            need_nav = matches!(cfg.boss_name.as_str(), "不灭衍生造物");
            host.sleep_ms(4000);
        }
    }

    Ok(completed)
}

/// 幽境危战循环（对齐 C# `AutoStygianOnslaughtTask` 战斗与领奖流）。
pub(crate) fn run_auto_stygian(
    host: &mut CorePathingHost,
    cfg: &AutoStygianConfig,
) -> Result<u32, String> {
    let target = cfg.rounds.max(1);
    let strategy = if cfg.strategy.trim().is_empty() {
        None
    } else {
        Some(cfg.strategy.as_str())
    };
    host.ensure_focus()?;
    host.on_log(
        LogLevel::Info,
        format!("AutoStygian: 启动幽境危战循环（目标 {target} 轮）"),
    );

    let mut completed = 0u32;
    for round in 0..target {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        host.on_log(
            LogLevel::Info,
            format!("AutoStygian: 第 {}/{} 轮挑战", round + 1, target),
        );

        // 若在大厅提示“开启挑战”或界面中有“单人挑战”/“继续挑战”按钮，自动触发。
        if let Some((_, x, y)) =
            ocr_find_text(host, [0.55, 0.72, 0.96, 0.96], &["继续挑战", "单人挑战", "开始挑战"])?
        {
            host.mouse_left_click_client(x, y);
            host.sleep_ms(1500);
        } else if ocr_find_text(host, [0.54, 0.35, 0.86, 0.72], &["开启", "挑战"])?.is_some() {
            host.key_tap(VK_F, 50);
            host.sleep_ms(1200);
        }

        crate::fight_host::run_fight_action(host, strategy)?;
        host.sleep_ms(1200);

        if walk_until_interact_prompt(host, 10, &["地脉", "之花", "接触"])? {
            host.key_tap(VK_F, 50);
            host.sleep_ms(900);
            if ocr_find_text(host, [0.25, 0.25, 0.75, 0.75], &["补充", "不足"])?.is_some() {
                host.on_log(LogLevel::Info, "AutoStygian: 树脂不足，退出循环".into());
                break;
            }
            let kws = if cfg.prefer_condensed {
                &["浓缩", "原粹", "使用"][..]
            } else {
                &["原粹", "浓缩", "使用"][..]
            };
            let hits = host.capture_ocr_roi(0.20, 0.25, 0.82, 0.80).unwrap_or_default();
            for kw in kws {
                if let Some(rh) = hits.iter().find(|h| h.text.contains(kw))
                    && let Some(use_btn) = hits
                        .iter()
                        .find(|h| h.text.contains("使用") && (h.center_y - rh.center_y).abs() < 80)
                {
                    host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                    break;
                }
            }
        }

        completed += 1;
        host.sleep_ms(1000);
        if round + 1 < target
            && let Some((_, cx, cy)) =
                ocr_find_text(host, [0.45, 0.68, 0.85, 0.94], &["继续", "再次"])?
        {
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(1500);
        }
    }

    if let Some((_, ex, ey)) = ocr_find_text(host, [0.20, 0.68, 0.65, 0.94], &["退出"])? {
        host.mouse_left_click_client(ex, ey);
    }
    Ok(completed)
}

/// 领取邮件（Esc -> 邮件入口 (45, 580) -> 全部领取 -> Esc）。
fn step_claim_mail(host: &mut CorePathingHost) -> Result<(), String> {
    host.ensure_focus()?;
    host.key_tap(VK_ESCAPE, 50);
    host.sleep_ms(1000);
    if let Some(frame) = host.capture_raw_frame()? {
        let (mx, my) = scale_xy(45, 580, frame.width, frame.height);
        host.mouse_left_click_client(mx, my);
        host.sleep_ms(1000);
    }
    if let Some((_, ax, ay)) = ocr_find_text(host, [0.05, 0.78, 0.45, 0.96], &["全部领取"])? {
        host.mouse_left_click_client(ax, ay);
        host.sleep_ms(1000);
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(400);
    }
    host.key_tap(VK_ESCAPE, 50);
    host.sleep_ms(400);
    host.key_tap(VK_ESCAPE, 50);
    Ok(())
}

/// 合成浓缩树脂（当前合成台交互 F 或主界面检测 -> 浓缩树脂 -> 合成）。
fn step_craft_condensed_resin(host: &mut CorePathingHost) -> Result<(), String> {
    host.ensure_focus()?;
    if ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], &["合成"])?.is_some() {
        host.key_tap(VK_F, 50);
        host.sleep_ms(900);
    }
    if let Some((_, rx, ry)) = ocr_find_text(host, [0.05, 0.12, 0.55, 0.88], &["浓缩树脂"])? {
        host.mouse_left_click_client(rx, ry);
        host.sleep_ms(400);
        if let Some((_, cx, cy)) =
            ocr_find_text(host, [0.58, 0.82, 0.96, 0.96], &["合成"])?
        {
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(800);
            if let Some((_, kx, ky)) =
                ocr_find_text(host, [0.35, 0.50, 0.75, 0.85], &["确认"])?
            {
                host.mouse_left_click_client(kx, ky);
                host.sleep_ms(500);
            }
        }
        host.key_tap(VK_ESCAPE, 50);
    }
    Ok(())
}

/// 传送并走到冒险家协会（凯瑟琳）旁；若当前视野内已可直接与凯瑟琳交互则跳过传送。
fn go_to_katheryne(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    country: &str,
) -> Result<(), String> {
    if ocr_find_text(
        host,
        [0.54, 0.35, 0.84, 0.72],
        &["凯瑟琳", "探索派遣", "每日委托"],
    )?
    .is_some()
    {
        return Ok(());
    }

    let json_dir = resolve_game_task_dir(assets_dir).join("Common/Element/Assets/Json");
    let preferred = json_dir.join(format!("冒险家协会_{country}.json"));
    let fallback = json_dir.join("冒险家协会_蒙德.json");
    let path = if preferred.is_file() {
        preferred
    } else if fallback.is_file() {
        fallback
    } else {
        return Err(format!(
            "未找到冒险家协会路线文件: {}",
            preferred.display()
        ));
    };

    host.on_log(
        LogLevel::Info,
        format!("前往冒险家协会（{}）：{}", country, path.display()),
    );
    let (_, ps) = bgi_pathing::load_path_file(&path)
        .map_err(|e| format!("加载冒险家协会路线失败: {e}"))?;
    PathExecutor::run(host, &path.display().to_string(), &ps)?;
    host.sleep_ms(600);
    Ok(())
}

/// 与凯瑟琳交互并推进开场白，直到右侧对话选项出现。
fn open_katheryne_dialog(host: &mut CorePathingHost) -> Result<bool, String> {
    const OPTIONS: &[&str] = &["领取「每日委托」", "每日委托", "探索派遣", "再见"];
    let mut interacted = false;
    for _ in 0..3 {
        if ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], OPTIONS)?.is_some() {
            return Ok(true);
        }
        if ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], &["凯瑟琳", "探索派遣"])?.is_some() {
            host.key_tap(VK_F, 50);
            host.sleep_ms(700);
            interacted = true;
            break;
        }
        host.key_tap(VK_F, 50);
        host.sleep_ms(500);
    }
    if !interacted
        && ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], OPTIONS)?.is_some()
    {
        return Ok(true);
    }
    for _ in 0..8 {
        if ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], OPTIONS)?.is_some() {
            return Ok(true);
        }
        host.key_tap(VK_SPACE, 50);
        host.sleep_ms(350);
    }
    Ok(ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], OPTIONS)?.is_some())
}

/// 关闭凯瑟琳对话选项页并回到主界面。
fn close_katheryne_dialog(host: &mut CorePathingHost) -> Result<(), String> {
    host.key_tap(VK_ESCAPE, 50);
    host.sleep_ms(500);
    if let Some((_, bx, by)) = ocr_find_text(host, [0.55, 0.30, 0.90, 0.88], &["再见"])? {
        host.mouse_left_click_client(bx, by);
        host.sleep_ms(500);
    }
    Ok(())
}

/// 探索派遣（前往凯瑟琳旁 -> 按 F -> 点击“探索派遣”->“全部领取”->“再次派遣”-> 退出对话）。
fn step_expedition(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    country: &str,
) -> Result<(), String> {
    host.ensure_focus()?;
    go_to_katheryne(host, assets_dir, country)?;
    let _pause = host.pauses.pause().map_err(|e| e.to_string())?;
    if open_katheryne_dialog(host)?
        && let Some((_, ex, ey)) = ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], &["探索派遣"])?
    {
        host.mouse_left_click_client(ex, ey);
        host.sleep_ms(1000);
    }
    if let Some((_, cx, cy)) = ocr_find_text(host, [0.05, 0.80, 0.55, 0.96], &["全部领取"])? {
        host.mouse_left_click_client(cx, cy);
        host.sleep_ms(900);
    }
    if let Some((_, ax, ay)) = ocr_find_text(host, [0.05, 0.80, 0.55, 0.96], &["再次派遣"])? {
        host.mouse_left_click_client(ax, ay);
        host.sleep_ms(600);
    }
    close_katheryne_dialog(host)
}

/// 对齐 C# `GoToAdventurersGuildTask`：
/// 1. F1 领取历练点奖励；
/// 2. 传送并走到冒险家协会凯瑟琳旁；
/// 3. 按 F 对话 -> 点击「领取『每日委托』奖励」-> 处理确认弹窗并退出对话。
fn step_claim_daily_rewards(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    country: &str,
) -> Result<(), String> {
    host.ensure_focus()?;
    // 1. F1 领取历练点奖励
    host.key_tap(VK_F1, 50);
    host.sleep_ms(1100);
    if let Some((_, wx, wy)) = ocr_find_text(host, [0.08, 0.12, 0.30, 0.65], &["委托"])? {
        host.mouse_left_click_client(wx, wy);
        host.sleep_ms(700);
        if let Some((_, gx, gy)) =
            ocr_find_text(host, [0.60, 0.72, 0.92, 0.94], &["领取", "历练"])?
        {
            host.mouse_left_click_client(gx, gy);
            host.sleep_ms(700);
        }
    }
    host.key_tap(VK_ESCAPE, 50);
    host.sleep_ms(500);

    // 2. 传送并前往冒险家协会凯瑟琳
    go_to_katheryne(host, assets_dir, country)?;

    // 3. 按 F 与凯瑟琳对话并跳过开场白，等待右侧选项出现（全程暂停 AutoSkip/AutoPick 防抢点）
    let _pause = host.pauses.pause().map_err(|e| e.to_string())?;
    if open_katheryne_dialog(host)?
        && let Some((_, dx, dy)) =
            ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], &["领取「每日委托」", "每日委托"])?
    {
        host.on_log(LogLevel::Info, "ClaimDailyRewards: 点击领取「每日委托」奖励".into());
        host.mouse_left_click_client(dx, dy);
        host.sleep_ms(800);
        // 6.2 每日提示确认弹窗
        if let Some((_, cx, cy)) =
            ocr_find_text(host, [0.35, 0.50, 0.80, 0.85], &["确认", "确定"])?
        {
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(600);
        }
        // 快进对话与奖励结算，回到主界面
        for _ in 0..6 {
            host.click_1080p(960, 540);
            host.sleep_ms(350);
        }
        close_katheryne_dialog(host)?;
    }
    Ok(())
}

/// 执行单个内置日常任务步骤（供「配置组/一条龙」统一调度）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_builtin_step(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    kind: &OneDragonStepKind,
    domain_cfg: &AutoDomainConfig,
    boss_cfg: &AutoBossConfig,
    stygian_cfg: &AutoStygianConfig,
    ley_line_cfg: &AutoLeyLineConfig,
    guild_country: &str,
    log_pub: &LogPublisher,
) -> Result<(), String> {
    match kind {
        OneDragonStepKind::ClaimMail => step_claim_mail(host),
        OneDragonStepKind::CraftCondensedResin => step_craft_condensed_resin(host),
        OneDragonStepKind::Expedition => step_expedition(host, assets_dir, guild_country),
        OneDragonStepKind::AutoDomain => run_auto_domain(host, assets_dir, domain_cfg).map(|_| ()),
        OneDragonStepKind::AutoBoss => run_auto_boss(host, assets_dir, boss_cfg).map(|_| ()),
        OneDragonStepKind::AutoStygian => run_auto_stygian(host, stygian_cfg).map(|_| ()),
        OneDragonStepKind::AutoLeyLine => {
            run_auto_ley_line(host, assets_dir, ley_line_cfg).map(|_| ())
        }
        OneDragonStepKind::ClaimDailyRewards => {
            step_claim_daily_rewards(host, assets_dir, guild_country)
        }
        OneDragonStepKind::SereniteaPot => crate::quick_tasks::run_quick_serenitea_pot(
            host.hwnd,
            host.mode,
            &host.capturer,
            &host.pool,
            &host.cv_ocr,
            &host.cancel,
            log_pub,
        ),
        OneDragonStepKind::ScriptGroup(_) => Ok(()),
    }
}

const MAX_SCRIPT_GROUP_DEPTH: usize = 4;

fn run_one_dragon_shell(folder_name: &str, name: &str) -> Result<(), String> {
    let program = if folder_name.trim().is_empty() {
        name.trim()
    } else {
        folder_name.trim()
    };
    if program.is_empty() {
        return Err("Shell 项目命令为空".to_string());
    }
    let extra_arg = if folder_name.trim().is_empty() {
        ""
    } else {
        name.trim()
    };
    let reject_meta = |s: &str| {
        s.chars()
            .any(|c| matches!(c, '&' | '|' | ';' | '>' | '<' | '`' | '\r' | '\n'))
    };
    if reject_meta(program) || reject_meta(extra_arg) {
        return Err(format!("Shell 项目包含不安全控制字符: {program} {extra_arg}"));
    }
    let prog_path = Path::new(program);
    let is_batch = prog_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"));
    let mut cmd = if is_batch {
        let mut c = std::process::Command::new("cmd");
        c.args(["/D", "/C", program]);
        if !extra_arg.is_empty() {
            c.arg(extra_arg);
        }
        c
    } else {
        let mut c = std::process::Command::new(program);
        if !extra_arg.is_empty() {
            c.arg(extra_arg);
        }
        c
    };
    let status = cmd
        .status()
        .map_err(|e| format!("Shell 执行失败 ({program}): {e}"))?;
    if !status.success() {
        return Err(format!("Shell 返回非零状态: {status}"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_one_dragon_script_group(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    user_dir: &Path,
    group_name: &str,
    domain_cfg: &AutoDomainConfig,
    boss_cfg: &AutoBossConfig,
    stygian_cfg: &AutoStygianConfig,
    ley_line_cfg: &AutoLeyLineConfig,
    guild_country: &str,
    log_pub: &LogPublisher,
    depth: usize,
) -> Result<u32, String> {
    if depth >= MAX_SCRIPT_GROUP_DEPTH {
        return Err(format!(
            "配置组「{group_name}」嵌套层级超过上限 ({MAX_SCRIPT_GROUP_DEPTH})"
        ));
    }
    let path = user_dir.join("ScriptGroup").join(format!("{group_name}.json"));
    host.on_log(
        LogLevel::Info,
        format!("OneDragon: 运行配置组 {group_name} ({})", path.display()),
    );
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取配置组「{group_name}」失败 ({}): {e}", path.display()))?;
    let group = serde_json::from_str::<ScriptGroup>(&raw)
        .map_err(|e| format!("解析配置组「{group_name}」JSON 失败 ({}): {e}", path.display()))?;

    let mut sub_executed = 0u32;
    for proj in group.projects {
        if host.is_cancelled() {
            return Err("一条龙已取消".to_string());
        }
        if !proj.is_enabled() {
            continue;
        }
        match proj.project_type {
            ProjectType::Pathing => {
                let p = user_dir
                    .join("AutoPathing")
                    .join(&proj.folder_name)
                    .join(&proj.name);
                let (_, ps) = bgi_pathing::load_path_file(&p).map_err(|e| {
                    format!("加载路径「{}」失败 ({}): {e}", proj.name, p.display())
                })?;
                PathExecutor::run(host, &p.display().to_string(), &ps).map_err(|e| {
                    format!("执行路径「{}」失败: {e}", proj.name)
                })?;
                sub_executed += 1;
            }
            ProjectType::KeyMouse => {
                let p = user_dir.join("KeyMouseScript").join(&proj.name);
                let km = std::fs::read_to_string(&p).map_err(|e| {
                    format!("读取键鼠脚本「{}」失败 ({}): {e}", proj.name, p.display())
                })?;
                crate::script_host::play_key_mouse_standalone(host.hwnd, &host.cancel, &km)?;
                sub_executed += 1;
            }
            ProjectType::Shell => {
                if !proj.folder_name.trim().is_empty() || !proj.name.trim().is_empty() {
                    run_one_dragon_shell(&proj.folder_name, &proj.name)?;
                    sub_executed += 1;
                }
            }
            ProjectType::Builtin => {
                let Some(kind) = OneDragonStepKind::from_builtin_key(&proj.folder_name) else {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "OneDragon: 跳过未知内置步骤 {} (key={})",
                            proj.name, proj.folder_name
                        ),
                    );
                    continue;
                };
                run_builtin_step(
                    host,
                    assets_dir,
                    &kind,
                    domain_cfg,
                    boss_cfg,
                    stygian_cfg,
                    ley_line_cfg,
                    guild_country,
                    log_pub,
                )?;
                sub_executed += 1;
            }
            ProjectType::ScriptGroup => {
                let nested_name = if proj.name.trim().is_empty() {
                    proj.folder_name.trim()
                } else {
                    proj.name.trim()
                };
                sub_executed += run_one_dragon_script_group(
                    host,
                    assets_dir,
                    user_dir,
                    nested_name,
                    domain_cfg,
                    boss_cfg,
                    stygian_cfg,
                    ley_line_cfg,
                    guild_country,
                    log_pub,
                    depth + 1,
                )?;
            }
            ProjectType::Javascript => {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "OneDragon: 暂不在一条龙内直接执行 JS 项目「{}」，请前往配置组页串联运行",
                        proj.name
                    ),
                );
            }
            ProjectType::Unknown(ref kind) => {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "OneDragon: 跳过未知类型项目「{}」(type={kind})",
                        proj.name
                    ),
                );
            }
        }
    }
    Ok(sub_executed)
}

/// 一条龙有序调度入口（对齐 C# `OneDragonFlowViewModel.OnOneKeyExecute`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_one_dragon(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    user_dir: &Path,
    cfg: &OneDragonConfig,
    domain_cfg: &AutoDomainConfig,
    boss_cfg: &AutoBossConfig,
    stygian_cfg: &AutoStygianConfig,
    ley_line_cfg: &AutoLeyLineConfig,
    notif_cfg: &NotificationConfig,
    log_pub: &LogPublisher,
) -> Result<u32, String> {
    let mut started_from_resume = cfg.resume_from_id.trim().is_empty();
    let mut executed = 0u32;

    host.on_log(
        LogLevel::Info,
        format!("OneDragon: 启动配置「{}」", cfg.profile_name),
    );

    for step in &cfg.steps {
        if host.is_cancelled() {
            return Err("一条龙已取消".to_string());
        }
        if !started_from_resume {
            if step.id == cfg.resume_from_id {
                started_from_resume = true;
            } else {
                continue;
            }
        }
        if !step.enabled {
            continue;
        }
        host.on_log(LogLevel::Info, format!("OneDragon: 执行步骤 [{}]", step.name));
        let step_ran = match &step.kind {
            OneDragonStepKind::ScriptGroup(group_name) => {
                let sub = run_one_dragon_script_group(
                    host,
                    assets_dir,
                    user_dir,
                    group_name,
                    domain_cfg,
                    boss_cfg,
                    stygian_cfg,
                    ley_line_cfg,
                    "蒙德",
                    log_pub,
                    0,
                )?;
                sub > 0
            }
            builtin_kind => {
                run_builtin_step(
                    host,
                    assets_dir,
                    builtin_kind,
                    domain_cfg,
                    boss_cfg,
                    stygian_cfg,
                    ley_line_cfg,
                    "蒙德",
                    log_pub,
                )?;
                true
            }
        };
        if step_ran {
            executed += 1;
        } else {
            host.on_log(
                LogLevel::Warn,
                format!("OneDragon: 步骤 [{}] 未执行任何有效子项，未计入完成数", step.name),
            );
        }
        host.sleep_ms(600);
    }

    if cfg.notify_on_complete {
        crate::notifier::notify_async(
            notif_cfg.clone(),
            log_pub.clone(),
            crate::notifier::NotificationPayload::new(
                "OneDragonComplete",
                "Success",
                format!("配置「{}」已完成 {} 个启用的日常步骤", cfg.profile_name, executed),
            ),
        );
    }

    let _ = std::any::type_name::<TpTask>();
    Ok(executed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_redeem_codes_splits_and_filters() {
        let codes = parse_redeem_codes("GENSHINGIFT, 123\nABCD1234EFGH；WXYZ9876\t ");
        assert_eq!(codes, vec!["GENSHINGIFT", "ABCD1234EFGH", "WXYZ9876"]);
    }

    #[test]
    fn boss_groups_match_non_empty_regions() {
        let groups = supported_boss_groups();
        assert!(groups.len() >= 8);
        assert!(groups.iter().all(|(country, bosses)| !country.is_empty() && !bosses.is_empty()));
    }

    #[test]
    fn one_dragon_shell_rejects_empty_and_control_chars() {
        assert!(run_one_dragon_shell("", "").is_err());
        assert!(run_one_dragon_shell("cmd.exe", "echo hi & whoami").is_err());
        assert!(run_one_dragon_shell("foo|bar", "").is_err());
        assert!(run_one_dragon_shell("foo\nbar", "").is_err());
    }

    #[test]
    fn find_boss_path_files_matches_builtin_flat_assets() {
        let assets_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for boss in [
            "急冻树",
            "无相之火",
            "兆载永劫龙兽",
            "纯水精灵",
            "超重型陆巡舰·机动战垒",
            "蕴光月守宫",
        ] {
            let paths = find_boss_path_files(&assets_dir, boss);
            assert!(
                !paths.is_empty(),
                "未找到 Boss「{boss}」的内置路线文件"
            );
            let name = paths[0].file_name().and_then(|s| s.to_str()).unwrap_or("");
            assert!(
                !name.contains("键鼠"),
                "不得将键鼠宏作为寻路 JSON 返回: {name}"
            );
            bgi_pathing::load_path_file(&paths[0])
                .unwrap_or_else(|e| panic!("解析 Boss 路线失败 {}: {e}", paths[0].display()));
        }
        assert!(find_boss_path_files(&assets_dir, "").is_empty());
        assert!(find_boss_path_files(&assets_dir, "不存在的Boss").is_empty());
    }
}
