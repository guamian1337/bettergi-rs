mod movement;
mod teleport;
#[cfg(test)]
pub(crate) mod tests;

pub use teleport::TpTask;

use std::time::Instant;

use bgi_control::LogLevel;
use serde::{Deserialize, Serialize};

use crate::planner::{
    BigMapProjection, PlannedWaypoint, split_segments_by_teleport, target_orientation_deg,
};
use crate::{PathingTaskFile, Waypoint};

const BIGMAP_CLICK_MAX_ZOOM: f32 = 3.4;
const BIGMAP_ZOOM_OUT_TARGET_ZOOM: f32 = 5.9;

/// 对齐 C# RetryException 语义（PathExecutor.cs:656/:672/:810/:897 + Avatar.cs:151/:224）：
/// 仅「3 次卡死」「单点超时」「神像复活恢复」「战斗游泳恢复」「回血完成后重试」
/// 参与段重试（回到当前段起点传送点重跑）；其余错误（取消、识别失败、传送失败、
/// 恢复本身失败等）直接向调用方传播，与 C# 只捕获 RetryException 的行为一致。
fn is_retryable_error(err: &str) -> bool {
    if err.contains("恢复失败") {
        return false;
    }
    err.contains("3次卡死")
        || err.contains("移动超时")
        || err.contains("检测到复苏界面")
        || err.contains("战斗过程检测到游泳")
        || err.contains("回血完成后重试")
}

/// 对齐 C# `PathExecutor.IsTargetPoint`（PathExecutor.cs:309-327）与
/// `ActionEnum.cs` 中的 `ActionUseWaypointTypeEnum` 映射：
/// - `orientation` 点位或 `up_down_grab_leaf` 动作 -> `false`
/// - `UseWaypointTypeEnum.Target`（四种元素力采集）-> `true`
/// - `UseWaypointTypeEnum.Path`（`fight`）-> `false`
/// - 其余（`Custom` 或无动作）-> `wp.waypoint_type == "target"`
fn is_target_point(wp: &Waypoint) -> bool {
    let action = wp.action.as_deref().map(str::trim);
    if wp.waypoint_type == "orientation" || action == Some("up_down_grab_leaf") {
        return false;
    }
    match action {
        Some("hydro_collect" | "electro_collect" | "anemo_collect" | "pyro_collect") => true,
        Some("fight") => false,
        _ => wp.waypoint_type == "target",
    }
}

pub const VK_W: u16 = 0x57;
pub const VK_A: u16 = 0x41;
pub const VK_S: u16 = 0x53;
pub const VK_D: u16 = 0x44;
pub const VK_F: u16 = 0x46;
pub const VK_X: u16 = 0x58;
pub const VK_M: u16 = 0x4D;
pub const VK_Z: u16 = 0x5A;
pub const VK_SPACE: u16 = 0x20;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_ESCAPE: u16 = 0x1B;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionStatus {
    #[default]
    Normal,
    Fly,
    Climb,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BigMapLayerButtons {
    /// Center `(x, y)` of active cyan layered-map toggle icon (`MapUndergroundSwitchButton`).
    pub underground_switch: Option<(i32, i32)>,
    /// Center `(x, y)` of ground/surface layer button (`MapUndergroundToGroundButton`).
    pub to_ground: Option<(i32, i32)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BigMapIconSnap {
    /// 吸附到的最近可点击图标像素中心（未在误差窗内命中时为 `None`）。
    pub snapped_center: Option<(i32, i32)>,
    /// 目标周围半径内去重后的可点击图标总数；`>= 2` 表示拥挤/可能重叠。
    pub nearby_icon_count: usize,
    /// 拥挤时目标最近图标与其余相邻图标之间的最小 1080p 归一化屏距（用于一步缩放到位）。
    pub min_icon_dist_1080: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
pub struct MinimapObservation {
    pub game_x: f32,
    pub game_y: f32,
    pub confidence: f64,
    pub camera_angle: f32,
    pub camera_confidence: f32,
    pub motion: MotionStatus,
}

#[derive(Debug, Clone, Copy)]
pub struct BigMapObservation {
    pub projection: BigMapProjection,
    pub inliers: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct CookingObservation {
    pub color_count: u32,
    pub scale: f64,
    pub page_visible: bool,
    pub white_confirm: Option<(i32, i32)>,
    pub recover_visible: bool,
}

#[derive(Debug, Clone)]
pub struct OcrHit {
    pub text: String,
    pub center_x: i32,
    pub center_y: i32,
    pub confidence: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathingCheckpoint {
    pub path_fingerprint: u64,
    pub current_index: usize,
}

impl PathingCheckpoint {
    pub fn for_task(task: &PathingTaskFile, current_index: usize) -> Result<Self, String> {
        Self::for_positions(&task.positions, current_index)
    }

    pub fn for_positions(positions: &[Waypoint], current_index: usize) -> Result<Self, String> {
        if current_index >= positions.len() {
            return Err("恢复点位超出路径范围".into());
        }
        let bytes = serde_json::to_vec(positions).map_err(|error| error.to_string())?;
        let mut hash = 0xcbf29ce484222325u64;
        for byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        Ok(Self {
            path_fingerprint: hash,
            current_index,
        })
    }
}

pub trait PathingHost {
    fn is_cancelled(&self) -> bool;
    /// 查询系统实际按键状态（对齐 C# InputHub.IsKeyDown）。
    /// 默认 false：mock 宿主无真实键盘，move_to 每帧会补按 VK_W（对齐 C# :801-804）。
    fn is_key_down(&self, _vk: u16) -> bool {
        false
    }
    /// 动作间隙的焦点门控：前台不是游戏窗口时阻塞等待切回（期间不得发送输入），
    /// 返回 true 表示经历过失焦暂停（调用方应重置脱困监测基准）。Err = 已取消。
    fn ensure_focus(&mut self) -> Result<bool, String> {
        Ok(false)
    }
    fn current_waypoint_index(&self) -> Option<usize> {
        None
    }
    fn detect_loading(&mut self) -> Result<bool, String> {
        Err("加载检测未实现".into())
    }
    fn dpi_scale(&self) -> f32;
    /// 在线标定后的水平视角灵敏度（度/像素）；未校准时返回 `None`，转头回退到分段增益 `turn_mouse_dx`。
    fn camera_deg_per_px(&self) -> Option<f32> {
        None
    }
    fn focus_game_window(&mut self);
    fn capture_minimap(
        &mut self,
        prev_pos: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String>;
    /// 仅在目标坐标局部窗口内匹配小地图（禁用耗时 ~600ms 的全图回退），
    /// 专用于传送加载等待阶段，避免在黑屏/淡入过渡帧上误触发全图跳变。
    fn capture_minimap_local_only(
        &mut self,
        hint: (f32, f32),
    ) -> Result<Option<MinimapObservation>, String> {
        self.capture_minimap(Some(hint))
    }
    /// 原地转向后抓图：跳过转头动作前或尚未生效期间采集的旧 Hub 帧，
    /// 避免在游戏响应输入前重复发送转向输入。默认回退到 `capture_minimap(None)`。
    fn capture_minimap_for_turn(&mut self) -> Result<Option<MinimapObservation>, String> {
        self.capture_minimap(None)
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String>;
    /// 无副作用探测大地图（例如按 M 前判断大地图是否已打开）；未命中时不落盘失败截图。
    fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        self.capture_bigmap()
    }
    fn capture_ocr_roi(
        &mut self,
        norm_x0: f32,
        norm_y0: f32,
        norm_x1: f32,
        norm_y1: f32,
    ) -> Result<Vec<OcrHit>, String>;
    fn capture_auto_pick(&mut self) -> Result<Option<crate::auto_pick::AutoPickFrame>, String> {
        Err("自动拾取正例识别未实现".into())
    }
    fn key_tap_checked(
        &mut self,
        _vk: u16,
        _hold_ms: u64,
        _frame_size: (u32, u32),
        _observed_at: Instant,
    ) -> Result<(), String> {
        Err("自动拾取安全输入未实现".into())
    }
    fn set_minimap_prev_pos(&mut self, x: f32, y: f32);
    fn reset_minimap_prev_pos(&mut self);
    fn set_map_match_method(&mut self, _method: Option<&str>) {}
    /// 在开地图传送之前单线程预加载当前地图定位资源，避免与原神传送读条抢 CPU 或占用传送超时。
    fn prewarm_map(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn sleep_ms(&mut self, ms: u64);
    fn key_down(&mut self, vk: u16);
    fn key_up(&mut self, vk: u16);
    fn key_tap(&mut self, vk: u16, hold_ms: u64);
    fn mouse_move_rel(&mut self, dx: i32, dy: i32);
    fn mouse_move_client(&mut self, _x: i32, _y: i32) {}
    fn mouse_left_click(&mut self);
    fn mouse_left_down(&mut self) {}
    fn mouse_left_up(&mut self) {}
    /// 是否支持按住左键拖拽期间抓帧判停稳（真实宿主返回 true，mock 测试默认 false）。
    fn supports_held_drag(&self) -> bool {
        false
    }
    /// 采样大地图中央区域 8×6=48 点像素（用于零开销判断画布是否开始运动与停稳）。
    fn sample_bigmap_canvas(&mut self) -> Result<Option<Vec<[u8; 3]>>, String> {
        Ok(None)
    }
    /// 直接读取左侧缩放滑块 `◇` 手柄的像素质心（~0.05ms，免疫黑海/孤岛/多语言），
    /// 返回 `[1.0, 6.0]` 缩放倍率；未检测到有效菱形手柄时返回 `Ok(None)`。
    fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> {
        Ok(None)
    }
    fn mouse_right_click(&mut self) {}
    fn mouse_right_down(&mut self) {}
    fn mouse_right_up(&mut self) {}
    /// 中键点击（视角回正；C# MiddleButtonClick）。
    fn mouse_middle_click(&mut self) {}
    fn mouse_left_click_client(&mut self, x: i32, y: i32);
    fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32);
    fn mouse_wheel(&mut self, notches: i32);
    /// 大地图缩放专用滚轮（默认回退到 `mouse_wheel`，宿主可接入可配置的滚轮速度）。
    fn mouse_wheel_zoom(&mut self, notches: i32) {
        self.mouse_wheel(notches);
    }
    fn detect_bigmap_layer_buttons(&mut self) -> Result<BigMapLayerButtons, String> {
        Ok(BigMapLayerButtons::default())
    }
    /// 轻量模板检测右下角「传送」按钮图标（`GoTeleport.png`），跨多语言通用且无需 OCR。
    /// 返回 `Some((x, y))` 表示确认面板已出现，可直接按 `F` 传送。
    fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
        Ok(None)
    }
    /// 点击大地图传送图标前，在投影点 `(cx, cy)` 附近做局部图标模板吸附与拥挤检测。
    fn snap_bigmap_teleport_icon(&mut self, _cx: f32, _cy: f32) -> Result<BigMapIconSnap, String> {
        Ok(BigMapIconSnap::default())
    }
    /// 宽窗吸附入口：仅用于 SIFT 失配后的相似变换直点兜底（覆盖大倍率放大误差）。
    fn snap_bigmap_teleport_icon_wide(&mut self, cx: f32, cy: f32) -> Result<BigMapIconSnap, String> {
        self.snap_bigmap_teleport_icon(cx, cy)
    }
    /// 基于常驻无图标底图局部残差，按顺序查找首个无图标/无文字遮挡的干净拖拽起点。
    /// 返回 `points` 中首个干净点的下标（默认返回 `Some(0)` 不做过滤）。
    fn find_first_clean_bigmap_point(
        &mut self,
        _proj: &BigMapProjection,
        points: &[(i32, i32)],
    ) -> Option<usize> {
        if points.is_empty() { None } else { Some(0) }
    }
    /// 在大地图拖动无变化/卡死时可选保存一帧调试截图（默认 no-op）。
    fn save_bigmap_debug_capture(&mut self, _tag: &str, _reason: &str) {}
    fn detect_motion_status(&mut self) -> Result<MotionStatus, String> {
        Ok(MotionStatus::Normal)
    }
    fn capture_cooking_bar(&mut self) -> Result<Option<CookingObservation>, String> {
        Err("烹饪条识别未实现".into())
    }
    /// 莉奈娅挖矿动作：参数形如 `"3"`、`"3,10"`、`"mines=3,rounds=10"`。
    fn run_linnea_mining(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("莉奈娅挖矿动作需要采矿运行时，当前 host 未接入".into())
    }

    // ---- 完整动作处理（C# AutoPathing/Handler 移植，实现在 bgi-app） ----

    /// combat_script：内联战斗脚本单遍执行（CombatScriptHandler）。
    /// 返回实际执行的指令/动作条数（空脚本或全部跳过时返回 `Ok(0)`）。
    fn run_combat_script(&mut self, _script: &str) -> Result<usize, String> {
        Ok(0)
    }
    /// fight：完整自动战斗（AutoFightHandler / AutoFightTask）。
    fn run_fight(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("fight 需要战斗运行时，当前 host 未接入".into())
    }
    /// mining：预置挖矿动作（MiningHandler）。
    fn run_mining(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("mining 需要战斗运行时，当前 host 未接入".into())
    }
    /// normal_attack：普通攻击（C# 已标记 Obsolete，行为保留）。
    fn run_normal_attack(&mut self) -> Result<(), String> {
        Err("normal_attack 需要战斗运行时，当前 host 未接入".into())
    }
    /// elemental_skill：元素战技（C# 已标记 Obsolete，行为保留）。
    fn run_elemental_skill(&mut self) -> Result<(), String> {
        Err("elemental_skill 需要战斗运行时，当前 host 未接入".into())
    }
    /// set_time：`"HH:MM"` 或 `"HH:MM:skip"`（SetTimeTask 拨盘 UI）。
    fn run_set_time(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("set_time 需要拨盘 UI 运行时，当前 host 未接入".into())
    }
    /// pick_around：小范围绕圈拾取，参数为圈数（PickAroundHandler）。
    fn run_pick_around(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("pick_around 需要拾取运行时，当前 host 未接入".into())
    }
    /// up_down_grab_leaf：须弥四叶印（UpDownGrabLeafHandler，Before 相位）。
    fn run_up_down_grab_leaf(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("up_down_grab_leaf 需要像素检测运行时，当前 host 未接入".into())
    }
    /// fishing：自动钓鱼（FishingHandler）。
    fn run_fishing(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("fishing 需要钓鱼运行时，当前 host 未接入".into())
    }
    /// pick_up_collect：万叶/琴聚怪拾取（PickUpCollectHandler）。
    fn run_pick_up_collect(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("pick_up_collect 需要战斗运行时，当前 host 未接入".into())
    }
    /// nahida_collect：纳西妲长按 E 转圈收集（NahidaCollectHandler）。
    fn run_nahida_collect(&mut self, _params: Option<&str>) -> Result<(), String> {
        Err("nahida_collect 需要战斗运行时，当前 host 未接入".into())
    }
    /// 元素采集：element ∈ Hydro/Electro/Anemo/Pyro（ElementalCollectHandler）。
    fn run_element_collect(&mut self, _element: &str) -> Result<(), String> {
        Err("元素采集需要战斗运行时，当前 host 未接入".into())
    }
    /// exit_and_relogin：退出重登（ExitAndReloginJob）。
    fn run_exit_and_relogin(&mut self) -> Result<(), String> {
        Err("exit_and_relogin 需要模板识别运行时，当前 host 未接入".into())
    }
    /// wonderland_cycle：进出千星奇域（EnterAndExitWonderlandJob）。
    fn run_wonderland_cycle(&mut self) -> Result<(), String> {
        Err("wonderland_cycle 需要模板识别运行时，当前 host 未接入".into())
    }

    /// 暂停实时触发器（如 AutoPick）并返回 RAII 守卫；守卫 Drop 时自动恢复。
    /// 供传送开图与选点阶段防止满仓状态下 AutoPick 连续按 F 触发提示横幅吞掉 M 键。
    fn pause_realtime_triggers(&mut self) -> Option<Box<dyn std::any::Any>> {
        None
    }
    fn release_all_keys(&mut self);
    fn on_progress(&mut self, current_index: usize, total_points: usize);
    fn on_checkpoint(&mut self, _checkpoint: &PathingCheckpoint) {}
    /// 每次到达点位时触发（用于调试保存全屏截图；默认空实现零开销）。
    #[allow(clippy::too_many_arguments)]
    fn on_waypoint_reached(
        &mut self,
        _route_name: &str,
        _index: usize,
        _total: usize,
        _x: f64,
        _y: f64,
        _action: &str,
        _kind: &str,
    ) {
    }
    fn on_log(&mut self, level: LogLevel, message: String);
    /// 当前寻路/传送目标场景地图名（如 `"Teyvat"` / `"Enkanomiya"` / `"TheChasm"` 等）。
    fn active_map_name(&self) -> &str {
        "Teyvat"
    }
    /// 切换当前 CV 定位器所用的场景地图。
    fn set_active_map(&mut self, _map_name: &str) {}
    /// 当前游戏窗口客户区尺寸（用于大地图尚未 SIFT 命中时的地区抽屉点击）。
    fn viewport_size(&self) -> (u32, u32) {
        (1920, 1080)
    }
    /// 支持自定义步数、步间延迟与抬起前停顿的客户区拖拽（默认回退到 mouse_drag_client）。
    #[allow(clippy::too_many_arguments)]
    fn mouse_drag_client_raw(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        _steps: u32,
        _step_delay_ms: u64,
        _hold_before_up_ms: u64,
    ) {
        self.mouse_drag_client(x1, y1, x2, y2);
    }
}

struct KeyReleaseGuard<'a, H: PathingHost + ?Sized> {
    host: &'a mut H,
}

impl<'a, H: PathingHost + ?Sized> KeyReleaseGuard<'a, H> {
    fn new(host: &'a mut H) -> Self {
        Self { host }
    }
}

impl<H: PathingHost + ?Sized> Drop for KeyReleaseGuard<'_, H> {
    fn drop(&mut self) {
        self.host.release_all_keys();
        self.host.set_map_match_method(None);
        // 不在退出时强行切回 Teyvat：下一条路线启动时会按自身的 map_name 切换，
        // 避免子地图路线结束瞬间触发 1.4s 提瓦特模板重载，并干扰紧随其后的 JS 终点校验。
    }
}

pub struct PathExecutor;

impl PathExecutor {
    pub fn run<H: PathingHost + ?Sized>(
        host: &mut H,
        task_name: &str,
        task: &PathingTaskFile,
    ) -> Result<(), String> {
        Self::run_from(host, task_name, task, None)
    }

    pub fn run_from<H: PathingHost + ?Sized>(
        host: &mut H,
        task_name: &str,
        task: &PathingTaskFile,
        checkpoint: Option<&PathingCheckpoint>,
    ) -> Result<(), String> {
        let total = task.positions.len();
        if total == 0 {
            return Err("路径点位为空".into());
        }
        let resume_index = if let Some(checkpoint) = checkpoint {
            let current = PathingCheckpoint::for_task(task, checkpoint.current_index)?;
            if current.path_fingerprint != checkpoint.path_fingerprint {
                return Err("恢复点位与当前路径内容不匹配".into());
            }
            checkpoint.current_index
        } else {
            0
        };
        let path_fingerprint =
            PathingCheckpoint::for_positions(&task.positions, resume_index)?.path_fingerprint;

        host.on_log(
            LogLevel::Info,
            format!("PathExecutor: 开始执行「{task_name}」，共 {total} 个点位"),
        );
        host.focus_game_window();
        host.reset_minimap_prev_pos();
        let guard = KeyReleaseGuard::new(host);
        guard.host.set_active_map(&task.info.map_name);
        guard
            .host
            .set_map_match_method(task.info.map_match_method.as_deref());
        guard.host.prewarm_map()?;
        let segments = split_segments_by_teleport(&task.positions);

        // 执行前汇总未支持动作：让"特殊动作没执行"在日志里一目了然，而不是静默路过。
        let mut skipped_actions: std::collections::BTreeMap<&str, usize> = Default::default();
        for item in segments.iter().flatten() {
            if !item.basic_action_supported
                && let Some(act) = item.waypoint.action.as_deref()
            {
                *skipped_actions.entry(act).or_default() += 1;
            }
        }
        if !skipped_actions.is_empty() {
            let summary = skipped_actions
                .iter()
                .map(|(act, count)| format!("{act}×{count}"))
                .collect::<Vec<_>>()
                .join(", ");
            guard.host.on_log(
                LogLevel::Warn,
                format!("本路线包含未支持动作，对应点位将按仅跑图经过: {summary}"),
            );
        }

        // 对齐 C# Pathing 结构（PathExecutor.cs:171-304）：按传送段尝试，RetryTimes=2。
        // 可重试错误（3 次卡死 / 单点超时）第 1 次失败重试当前段（段首是传送点会
        // 重新传送），第 2 次仍失败跳过该段继续后续段；仅最后一段重试耗尽才向调用方
        // 报错（保持 JS 层能感知路线失败）。其余错误直接传播。
        // in_trap 对齐 C# _inTrap：跨段、跨重试累计，不清零。
        let mut in_trap = 0usize;
        let mut prev_wp_meta: Option<(String, Option<String>)> = None;
        let segment_count = segments.len();
        for (seg_idx, segment) in segments.into_iter().enumerate() {
            let is_last_segment = seg_idx + 1 == segment_count;
            let mut final_error: Option<String> = None;
            for attempt in 0..2 {
                // 第 1 次可按断点跳过已完成点位；段重试时必须从段首（含传送点）重跑，
                // 避免神像复活后跳过段首传送点、直接在神像旁继续走路。
                let seg_resume_index = if attempt == 0 { resume_index } else { 0 };
                let mut seg_prev_meta = prev_wp_meta.clone();
                if let Some(first) = segment.iter().find(|item| item.index >= seg_resume_index)
                    && first.waypoint.waypoint_type != "teleport"
                {
                    guard
                        .host
                        .set_minimap_prev_pos(first.waypoint.x as f32, first.waypoint.y as f32);
                }
                let mut outcome = Ok(());
                for item in &segment {
                    if item.index < seg_resume_index {
                        continue;
                    }
                    if guard.host.is_cancelled() {
                        outcome = Err("已手动停止寻路".to_string());
                        break;
                    }
                    guard.host.on_progress(item.index + 1, total);
                    let checkpoint = PathingCheckpoint {
                        path_fingerprint,
                        current_index: item.index,
                    };
                    guard.host.on_checkpoint(&checkpoint);
                    let wp = &item.waypoint;
                    let wp_span = tracing::debug_span!(
                        target: "bgi::fsm",
                        "pathing.waypoint",
                        fsm = "pathing",
                        seg_idx = seg_idx as u64,
                        attempt = attempt as u64,
                        waypoint_idx = item.index as u64,
                        waypoint_type = wp.waypoint_type.as_str(),
                        move_mode = wp.move_mode.as_str(),
                        action = wp.action.as_deref().unwrap_or(""),
                        x = wp.x,
                        y = wp.y,
                        ok = tracing::field::Empty
                    );
                    let _wp_guard = wp_span.enter();
                    if let Err(err) = Self::execute_waypoint(
                        guard.host,
                        item,
                        total,
                        &mut in_trap,
                        seg_prev_meta.as_ref(),
                    ) {
                        wp_span.record("ok", false);
                        outcome = Err(err);
                        break;
                    }
                    wp_span.record("ok", true);
                    guard.host.on_waypoint_reached(
                        task_name,
                        item.index + 1,
                        total,
                        wp.x,
                        wp.y,
                        wp.action.as_deref().unwrap_or(""),
                        wp.waypoint_type.as_str(),
                    );
                    seg_prev_meta = Some((wp.waypoint_type.clone(), wp.action.clone()));
                }
                match outcome {
                    Ok(()) => {
                        prev_wp_meta = seg_prev_meta;
                        final_error = None;
                        break;
                    }
                    Err(err) if !guard.host.is_cancelled() && is_retryable_error(&err) => {
                        guard.host.release_all_keys();
                        guard.host.reset_minimap_prev_pos();
                        if attempt == 0 {
                            guard
                                .host
                                .on_log(LogLevel::Warn, format!("段执行失败，重试当前段: {err}"));
                        } else {
                            guard
                                .host
                                .on_log(LogLevel::Warn, format!("段重试后仍失败，跳过该段: {err}"));
                            final_error = Some(err);
                            break;
                        }
                    }
                    // 取消/识别失败/传送失败等硬错误：直接传播，不重试
                    Err(err) => {
                        guard.host.on_log(
                            LogLevel::Error,
                            format!("PathExecutor:「{task_name}」段执行中止: {err}"),
                        );
                        return Err(err);
                    }
                }
            }
            if let Some(err) = final_error
                && is_last_segment
            {
                guard.host.on_log(
                    LogLevel::Error,
                    format!("PathExecutor:「{task_name}」最终段失败: {err}"),
                );
                return Err(err);
            }
        }

        // 对齐 C# PathExecutor.cs:193-210 的传送前 1s 拾取缓冲，覆盖任务合集跨路线衔接：
        // 若最后一个点位不是传送点且未执行自带等待的采集/战斗动作，结束前停顿 1s 再切下一条按 M。
        if let Some((last_type, last_action)) = prev_wp_meta.as_ref() {
            let last_act = last_action.as_deref().map(str::trim);
            let skip_delay = last_type == "teleport"
                || matches!(
                    last_act,
                    Some("fight" | "nahida_collect" | "pick_around")
                );
            if !skip_delay && !guard.host.is_cancelled() {
                guard.host.on_log(
                    LogLevel::Debug,
                    "路线收尾等待 1000ms（给末点 AutoPick 留出窗口）".to_string(),
                );
                guard.host.sleep_ms(1000);
            }
        }

        guard.host.on_log(
            LogLevel::Info,
            format!("PathExecutor:「{task_name}」全部执行完成"),
        );
        Ok(())
    }

    fn execute_waypoint<H: PathingHost + ?Sized>(
        host: &mut H,
        item: &PlannedWaypoint,
        total: usize,
        in_trap: &mut usize,
        prev_wp: Option<&(String, Option<String>)>,
    ) -> Result<(), String> {
        let wp = &item.waypoint;
        let idx1 = item.index + 1;
        // 每个点位开始前先做焦点门控：失焦期间不发任何输入（传送/转视角/移动）。
        host.ensure_focus()?;
        if wp.waypoint_type == "teleport" {
            // 对齐 C# PathExecutor.cs:193-210：若上一个点不是传送点且未执行自带等待的采集/战斗动作，
            // 在按 M 开大地图前停顿 1s，给刚弹出的 [F] 拾取提示留出 AutoPick 窗口。
            if let Some((prev_type, prev_action)) = prev_wp {
                let prev_act = prev_action.as_deref().map(str::trim);
                let skip_delay = prev_type == "teleport"
                    || matches!(
                        prev_act,
                        Some("fight" | "nahida_collect" | "pick_around")
                    );
                if !skip_delay {
                    host.on_log(
                        LogLevel::Debug,
                        format!("[{idx1}/{total}] 传送前等待 1000ms（给拾取触发器留出窗口）"),
                    );
                    host.sleep_ms(1000);
                }
            }
            host.on_log(
                LogLevel::Info,
                format!("[{idx1}/{total}] 传送点 ({:.1}, {:.1})", wp.x, wp.y),
            );
            return TpTask::teleport(host, wp.x, wp.y);
        }

        let is_orientation = wp.waypoint_type == "orientation";
        if is_orientation {
            // 方位点：能定位就转向，定位不到（如刚退出大炮/机关无 HUD 过场）直接跳过转向，
            // 照常执行该点位后续动作（log_output / combat_script 等），不中止路线。
            if let Some(obs) = Self::locate_minimap_retry(host, None, 5)? {
                let target_angle =
                    target_orientation_deg(obs.game_x as f64, obs.game_y as f64, wp.x, wp.y);
                if let Err(err) = Self::wait_until_rotated_to(host, target_angle, 3.0, 50) {
                    if host.is_cancelled() || err == "已取消" {
                        return Err(err);
                    }
                    host.on_log(
                        LogLevel::Warn,
                        format!("[{idx1}/{total}] 方位点{err}，继续执行"),
                    );
                }
            } else {
                host.on_log(
                    LogLevel::Warn,
                    format!("[{idx1}/{total}] 方位点未定位到小地图，跳过转向继续执行"),
                );
            }
            if wp.action.as_deref() == Some("log_output")
                && let Some(msg) = wp.action_params.as_deref()
            {
                host.on_log(LogLevel::Info, format!("[{idx1}/{total}] {msg}"));
            }
        } else {
            if !item.basic_action_supported
                && let Some(act) = wp.action.as_deref()
            {
                host.on_log(
                    LogLevel::Warn,
                    format!("[{idx1}/{total}] 复杂动作「{act}」暂未实现，按仅跑图经过"),
                );
            } else if wp.action.as_deref() == Some("log_output")
                && let Some(msg) = wp.action_params.as_deref()
            {
                host.on_log(LogLevel::Info, format!("[{idx1}/{total}] {msg}"));
            }

            // Before 相位：四叶印（C# PathExecutor.BeforeMoveToTarget）：
            // 回正视角 → 朝向目标点 → 上下搜索四叶印并交互
            if wp.action.as_deref() == Some("up_down_grab_leaf") {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 四叶印搜索 (up_down_grab_leaf)"),
                );
                host.mouse_middle_click();
                host.sleep_ms(100);
                if let Some(obs) = Self::locate_minimap_retry(host, None, 5)? {
                    let target_angle =
                        target_orientation_deg(obs.game_x as f64, obs.game_y as f64, wp.x, wp.y);
                    // 对齐 C# WaitUntilRotatedTo：超时不阻断四叶印搜索（取消仍立即返回）。
                    if let Err(err) = Self::wait_until_rotated_to(host, target_angle, 10.0, 50) {
                        if host.is_cancelled() || err == "已取消" {
                            return Err(err);
                        }
                        host.on_log(
                            LogLevel::Warn,
                            format!("[{idx1}/{total}] 四叶印{err}，继续搜索"),
                        );
                    }
                }
                host.run_up_down_grab_leaf(wp.action_params.as_deref())?;
                // 四叶印交互可能跨越大幅距离，清空旧坐标提示避免后续先在起点做无效局部搜索。
                host.reset_minimap_prev_pos();
            }

            Self::move_to(host, item, total, in_trap)?;
        }

        // C# PathExecutor.cs:227-232：target 点先精确接近到 2u 内（MoveCloseTo）
        // 再执行动作处理器；fly+stop_flying 例外——收伞落地后才能精确接近
        // （对应 C# BeforeMoveCloseToTarget）。
        let mut stop_fly_done = false;
        if is_target_point(wp) {
            if wp.move_mode == "fly" && wp.action.as_deref().map(str::trim) == Some("stop_flying") {
                let wait_ms = wp
                    .action_params
                    .as_deref()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .filter(|&ms| ms > 0);
                Self::run_stop_flying(host, idx1, total, wait_ms)?;
                stop_fly_done = true;
            }
            Self::move_close_to(host, wp.x, wp.y, wp.move_mode == "climb")?;
        }

        match wp.action.as_deref().map(str::trim) {
            Some("stop_flying") if !stop_fly_done => {
                let wait_ms = wp
                    .action_params
                    .as_deref()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .filter(|&ms| ms > 0);
                Self::run_stop_flying(host, idx1, total, wait_ms)?;
            }
            Some("use_gadget") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 使用小道具 (按 Z)"),
                );
                host.key_tap(VK_Z, 50);
                host.sleep_ms(250);
            }
            Some("linnea_mining") => {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "[{idx1}/{total}] 莉奈娅挖矿（参数 {}）",
                        wp.action_params.as_deref().unwrap_or("默认")
                    ),
                );
                host.run_linnea_mining(wp.action_params.as_deref())?;
            }
            // After 相位动作处理（C# PathExecutor.AfterMoveToTarget：处理完统一等 1s）
            Some("combat_script") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 执行战斗脚本 (combat_script)"),
                );
                let executed =
                    host.run_combat_script(wp.action_params.as_deref().unwrap_or(""))?;
                // 仅当脚本未实际执行任何指令/动作（空脚本或队伍中无匹配角色全部跳过）时，
                // 跳过坐标提示重置与后置等待；只要执行了任意动作（含极短单键宏），
                // 均对齐 C# AfterMoveToTarget 保留 1000ms 缓冲并重置小地图坐标提示。
                if executed > 0 {
                    // 脚本内可能包含四叶印/角色位移技能，清空旧坐标提示。
                    host.reset_minimap_prev_pos();
                    host.sleep_ms(1000);
                }
            }
            Some("fight") => {
                host.on_log(LogLevel::Info, format!("[{idx1}/{total}] 自动战斗 (fight)"));
                host.run_fight(wp.action_params.as_deref())?;
                host.reset_minimap_prev_pos();
                host.sleep_ms(1000);
            }
            Some("mining") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 挖矿并拾取 (mining)"),
                );
                host.run_mining(wp.action_params.as_deref())?;
                host.sleep_ms(1000);
            }
            Some("normal_attack") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 普通攻击 (normal_attack)"),
                );
                host.run_normal_attack()?;
                host.sleep_ms(1000);
            }
            Some("elemental_skill") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 释放元素战技 (elemental_skill)"),
                );
                host.run_elemental_skill()?;
                host.sleep_ms(1000);
            }
            Some("set_time") => {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "[{idx1}/{total}] 设置时间 (set_time {})",
                        wp.action_params.as_deref().unwrap_or("")
                    ),
                );
                host.run_set_time(wp.action_params.as_deref())?;
                host.sleep_ms(1000);
            }
            Some("pick_around") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 小范围自动拾取 (pick_around)"),
                );
                host.run_pick_around(wp.action_params.as_deref())?;
                host.sleep_ms(1000);
            }
            Some("nahida_collect") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 纳西妲长按E收集 (nahida_collect)"),
                );
                host.run_nahida_collect(wp.action_params.as_deref())?;
                host.sleep_ms(1000);
            }
            Some("fishing") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 自动钓鱼 (fishing)"),
                );
                host.run_fishing(wp.action_params.as_deref())?;
                host.sleep_ms(1000);
            }
            Some("pick_up_collect") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 聚集材料 (pick_up_collect)"),
                );
                host.run_pick_up_collect(wp.action_params.as_deref())?;
                host.sleep_ms(1000);
            }
            Some("exit_and_relogin") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 退出重新登录 (exit_and_relogin)"),
                );
                host.run_exit_and_relogin()?;
                host.sleep_ms(1000);
            }
            Some("wonderland_cycle") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 进出千星奇域 (wonderland_cycle)"),
                );
                host.run_wonderland_cycle()?;
                host.sleep_ms(1000);
            }
            Some("hydro_collect") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 水元素力采集 (hydro_collect)"),
                );
                host.run_element_collect("Hydro")?;
                host.sleep_ms(1000);
            }
            Some("electro_collect") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 雷元素力采集 (electro_collect)"),
                );
                host.run_element_collect("Electro")?;
                host.sleep_ms(1000);
            }
            Some("anemo_collect") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 风元素力采集 (anemo_collect)"),
                );
                host.run_element_collect("Anemo")?;
                host.sleep_ms(1000);
            }
            Some("pyro_collect") => {
                host.on_log(
                    LogLevel::Info,
                    format!("[{idx1}/{total}] 火元素力采集 (pyro_collect)"),
                );
                host.run_element_collect("Pyro")?;
                host.sleep_ms(1000);
            }
            _ => {}
        }

        // 裸目标点不按 F：拾取完全交给实时拾取触发器（对齐现行 C#——
        // PathExecutor 无显式 F 按键，AfterMoveToTarget 只跑显式动作处理器）。
        Ok(())
    }
}
