//! `bgi-app` 侧的 `HostKernel` 实现：把脚本三原语接到现有游戏能力上。
//!
//! - 文件访问限定在脚本项目目录内。
//! - 截图、Mat、识别配置和识别结果都是真实宿主资源，由引擎统一回收。
//! - 尚未具备底层能力的操作明确报错，不返回假坐标或假成功。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bgi_capture::{CapturedFrame, FrameBufferPool};
use bgi_control::{CaptureMode, LogLevel, LogPublisher, NotificationConfig};
use bgi_cv::{CvImage, ImageFormat, ImageView, PixelRect, color_code};
use bgi_pathing::{PathExecutor, PathingTaskFile, TpTask};
use bgi_script::error::HostError;
use bgi_script::kernel::{HostFuture, HostHandle, HostKernel, HostValue, canonical_method};
use bgi_task::{PauseController, TriggerLease, TriggerLeaseRegistry, UiCategory};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::capture_host::{CaptureService, CaptureTarget};
use crate::combat_vision::CombatVisionState;
use crate::cv_service::CvOcrServices;
use crate::mining_host::MiningActionLimits;
use crate::pathing_host::{CorePathingHost, PathingEvent};
use crate::script_macro::{ActionSink, MouseButton, play_key_mouse};


mod async_dispatch;
mod genshin_ops;
mod helpers;
mod native_v2;
mod sync_dispatch;
mod vision;
#[cfg(test)]
mod tests;

pub(crate) use helpers::{parse_vk_public, play_key_mouse_standalone};
use helpers::*;
use vision::*;

/// 脚本模板字节预算 LRU 缓存上限（32 MiB）与最大条目数上限（256），
/// 避免大图无界占用内存以及满额全清造成的解码抖动。
const MAX_SCRIPT_TEMPLATE_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCRIPT_TEMPLATE_CACHE_ENTRIES: usize = 256;

struct CachedScriptTemplate {
    image: Arc<CvImage>,
    bytes: usize,
}

#[derive(Default)]
struct ScriptTemplateCache {
    entries: HashMap<PathBuf, CachedScriptTemplate>,
    lru: VecDeque<PathBuf>,
    total_bytes: usize,
}

impl ScriptTemplateCache {
    fn touch(&mut self, key: &PathBuf) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back(key.clone());
    }

    fn get(&mut self, key: &PathBuf) -> Option<&Arc<CvImage>> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key).map(|e| &e.image)
    }

    fn insert(&mut self, key: PathBuf, image: Arc<CvImage>) {
        let bytes = (image.cols().max(0) as usize)
            .saturating_mul(image.rows().max(0) as usize)
            .saturating_mul(image.channels().max(1) as usize);
        if bytes > MAX_SCRIPT_TEMPLATE_CACHE_BYTES {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
            if let Some(pos) = self.lru.iter().position(|k| k == &key) {
                self.lru.remove(pos);
            }
        }
        while (self.total_bytes.saturating_add(bytes) > MAX_SCRIPT_TEMPLATE_CACHE_BYTES
            || self.entries.len() >= MAX_SCRIPT_TEMPLATE_CACHE_ENTRIES)
            && let Some(evict_key) = self.lru.pop_front()
        {
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.lru.push_back(key.clone());
        self.entries.insert(key, CachedScriptTemplate { image, bytes });
    }
}

/// 一次 JS 运行共享的游戏侧服务。所有字段均来自 core 的同一组实例，
/// 避免 JS 截图与预览/寻路各自打开互相竞争的抓图会话。
pub(crate) struct ScriptHostRuntime {
    pub hwnd: isize,
    /// 绑定窗口的进程名（含 .exe），供"当前焦点不是原神"按进程名判定。
    pub process_name: String,
    /// 失焦时是否自动激活游戏窗口（false = 软暂停等待切回）。
    pub restore_focus_on_lost: bool,
    pub mode: CaptureMode,
    pub capturer: CaptureService,
    pub pool: Arc<FrameBufferPool>,
    pub cv_ocr: Arc<CvOcrServices>,
    pub assets_dir: PathBuf,
    pub pathing_dir: PathBuf,
    pub pathing_tx: mpsc::UnboundedSender<PathingEvent>,
    pub pauses: PauseController,
    pub trigger_leases: TriggerLeaseRegistry,
    pub mining_limits: MiningActionLimits,
    pub enable_e_skill_classify: bool,
    metrics: Mutex<GameMetrics>,
    template_cache: Mutex<ScriptTemplateCache>,
}

#[derive(Debug, serde::Deserialize)]
struct TpFile {
    data: Vec<TpScene>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TpScene {
    map_name: String,
    #[serde(default)]
    points: Vec<TpPoint>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TpPoint {
    #[serde(rename = "type")]
    point_type: String,
    position: Vec<f64>,
}

impl TpPoint {
    fn xy(&self) -> Option<(f64, f64)> {
        Some((*self.position.get(2)?, *self.position.first()?))
    }
}

#[derive(Debug, Clone, Copy)]
struct GameMetrics {
    width: u32,
    height: u32,
    dpi: f64,
}

impl Default for GameMetrics {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            dpi: 1.0,
        }
    }
}

impl ScriptHostRuntime {
    fn capture_once(&self) -> Result<Option<CapturedFrame>, HostError> {
        let target = CaptureTarget::task(self.hwnd, self.mode);
        self.capturer
            .capture_full(target, &self.pool, false)
            .map_err(|e| HostError::Runtime("capture".into(), e))
    }

    pub(crate) fn capture_frame(&self, cancel: &AtomicBool) -> Result<CapturedFrame, HostError> {
        for _ in 0..200 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            if let Some(frame) = self.capture_once()? {
                return Ok(frame);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(HostError::Runtime(
            "capture".into(),
            "等待游戏画面超时".into(),
        ))
    }

    fn capture_mat(&self, cancel: &AtomicBool) -> Result<CvImage, HostError> {
        let frame = self.capture_frame(cancel)?;
        frame_to_cv_image(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
    }

    fn avatar_names(&self, cancel: Arc<AtomicBool>) -> Result<Vec<String>, HostError> {
        let mut host = self.pathing_host(0, cancel);
        let team = crate::fight_host::recognize_team_with_retry(&mut host)
            .map_err(|error| HostError::Runtime("avatars".into(), error))?;
        if !team.identities_complete {
            return Err(HostError::Runtime(
                "avatars".into(),
                "队伍身份不完整".into(),
            ));
        }
        Ok(team.names())
    }

    fn camera_orientation(&self, cancel: &AtomicBool) -> Result<i32, HostError> {
        let frame = self.capture_frame(cancel)?;
        self.cv_ocr
            .locate_minimap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                None,
            )
            .map_err(|e| HostError::Runtime("camera".into(), e))?
            .map(|observation| observation.camera_angle.round() as i32)
            .ok_or_else(|| HostError::Runtime("camera".into(), "无法识别当前视角".into()))
    }

    fn game_root(&self) -> PathBuf {
        self.assets_dir
            .parent()
            .unwrap_or(self.assets_dir.as_path())
            .to_path_buf()
    }

    fn resolve_asset(&self, relative: &str) -> PathBuf {
        let in_assets = self.assets_dir.join(relative);
        if in_assets.exists() {
            return in_assets;
        }
        self.game_root().join(relative)
    }

    fn template(&self, relative: &str) -> Result<Arc<CvImage>, HostError> {
        let safe_rel = bgi_script::safe_relative(relative)
            .ok_or_else(|| HostError::Io(format!("非法模板相对路径: {relative}")))?;
        let path = self.resolve_asset(&safe_rel.to_string_lossy());
        let mut cache = self.template_cache.lock().unwrap();
        if let Some(mat) = cache.get(&path) {
            return Ok(Arc::clone(mat));
        }
        let (loaded_path, mat) = load_template_mat_from_roots(&self.assets_dir, relative)?;
        let shared = Arc::new(mat);
        cache.insert(loaded_path, Arc::clone(&shared));
        Ok(shared)
    }

    fn find_template(
        &self,
        source: &CvImage,
        relative: &str,
        roi: Option<PixelRect>,
    ) -> Result<RegionResult, HostError> {
        let template = self.template(relative)?;
        let scale = (source.cols() as f64 / 1920.0)
            .min(source.rows() as f64 / 1080.0)
            .max(0.01);
        if (scale - 1.0).abs() > 0.01 {
            let w = (template.cols() as f64 * scale).round().max(1.0) as u32;
            let h = (template.rows() as f64 * scale).round().max(1.0) as u32;
            let resized = template.resize_area(w, h).map_err(cv_runtime)?;
            template_find_one(source, &resized, roi, &json!({"threshold": 0.8}))
        } else {
            template_find_one(source, &template, roi, &json!({"threshold": 0.8}))
        }
    }

    pub(crate) fn pathing_host(&self, task_id: u64, cancel: Arc<AtomicBool>) -> CorePathingHost {
        CorePathingHost {
            task_id,
            hwnd: self.hwnd,
            process_name: self.process_name.clone(),
            restore_focus_on_lost: self.restore_focus_on_lost,
            mode: self.mode,
            cancel,
            capturer: self.capturer.clone(),
            pool: self.pool.clone(),
            latest_frame_hub: crate::pathing_host::live_frame_hub(),
            last_loading_hub_seq: 0,
            last_minimap_hub_seq: 0,
            last_camera_move_at: None,
            last_motion_hub_seq: 0,
            cv_ocr: self.cv_ocr.clone(),
            events_tx: self.pathing_tx.clone(),
            current_index: None,
            pauses: self.pauses.clone(),
            held_keys: Default::default(),
            right_mouse_held: false,
            mining_limits: self.mining_limits,
            combat_vision: CombatVisionState::new(self.enable_e_skill_classify),
            minimap_filter: Default::default(),
            fight_config_override: None,
        }
    }
}

/// 脚本宿主实现。一个实例对应一次脚本运行，句柄作用域在实例内。
pub struct CoreHostKernel {
    log_pub: LogPublisher,
    project_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    runtime: Option<Arc<ScriptHostRuntime>>,
    next_handle: Arc<AtomicU64>,
    handles: Mutex<HashMap<u64, ResourceEntry>>,
    cts_tokens: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    router: bgi_script::ModuleRouter,
    timers: Mutex<Vec<TriggerLease>>,
    native_triggers: Mutex<HashMap<String, TriggerLease>>,
    notification_cfg: Mutex<NotificationConfig>,
    allow_js_notification: bool,
    http_allowed_urls: Vec<String>,
    notify_times: Mutex<VecDeque<Instant>>,
    html_windows: Mutex<Vec<String>>,
}


impl std::fmt::Debug for CoreHostKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreHostKernel")
            .field("project_dir", &self.project_dir)
            .field("cancelled", &self.cancel.load(Ordering::Acquire))
            .field("has_runtime", &self.runtime.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for CoreHostKernel {
    fn drop(&mut self) {
        if let Ok(mut windows) = self.html_windows.lock() {
            for id in windows.drain(..) {
                crate::html_mask_host::close_window(&id);
            }
        }
    }
}

impl CoreHostKernel {
    pub fn new(log_pub: LogPublisher, project_dir: PathBuf, cancel: Arc<AtomicBool>) -> Self {
        let (allow_js_notification, http_allowed_urls) = load_manifest_policy(&project_dir);
        let next_handle = Arc::new(AtomicU64::new(1));
        let cts_tokens = Arc::new(Mutex::new(HashMap::new()));
        let router = crate::script_modules::build_router(
            project_dir.clone(),
            cancel.clone(),
            None,
            next_handle.clone(),
            cts_tokens.clone(),
        );
        Self {
            log_pub,
            project_dir,
            cancel,
            runtime: None,
            next_handle,
            handles: Mutex::new(HashMap::new()),
            cts_tokens,
            router,
            timers: Mutex::new(Vec::new()),
            native_triggers: Mutex::new(HashMap::new()),
            notification_cfg: Mutex::new(NotificationConfig::default()),
            allow_js_notification,
            http_allowed_urls,
            notify_times: Mutex::new(VecDeque::new()),
            html_windows: Mutex::new(Vec::new()),
        }
    }

    pub fn with_notification_config(self, cfg: NotificationConfig) -> Self {
        *self.notification_cfg.lock().unwrap() = cfg;
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_runtime(
        mut self,
        hwnd: isize,
        process_name: String,
        restore_focus_on_lost: bool,
        mode: CaptureMode,
        capturer: CaptureService,
        pool: Arc<FrameBufferPool>,
        cv_ocr: Arc<CvOcrServices>,
        assets_dir: PathBuf,
        pathing_dir: PathBuf,
        pathing_tx: mpsc::UnboundedSender<PathingEvent>,
        pauses: PauseController,
        trigger_leases: TriggerLeaseRegistry,
        mining_limits: MiningActionLimits,
        enable_e_skill_classify: bool,
    ) -> Self {
        let runtime = Arc::new(ScriptHostRuntime {
            hwnd,
            process_name,
            restore_focus_on_lost,
            mode,
            capturer,
            pool,
            cv_ocr,
            assets_dir,
            pathing_dir,
            pathing_tx,
            pauses,
            trigger_leases,
            mining_limits,
            enable_e_skill_classify,
            metrics: Mutex::new(GameMetrics::default()),
            template_cache: Mutex::new(ScriptTemplateCache::default()),
        });
        self.router = crate::script_modules::build_router(
            self.project_dir.clone(),
            self.cancel.clone(),
            Some(runtime.clone()),
            self.next_handle.clone(),
            self.cts_tokens.clone(),
        );
        self.runtime = Some(runtime);
        self
    }

    fn runtime(&self) -> Result<&Arc<ScriptHostRuntime>, HostError> {
        self.runtime
            .as_ref()
            .ok_or_else(|| HostError::Runtime("game".into(), "尚未选择目标游戏窗口".into()))
    }

    /// 对齐 C# TaskControl.CheckAndActivateGameWindow 的焦点检查（在 sleep 边界触发）。
    ///
    /// 判定：前台句柄等于绑定窗口（快速路径），或前台进程名与绑定进程名一致
    /// （游戏重启换句柄的场景，对齐 C# IsGenshinImpactActiveByProcess）。
    /// - `restore_focus_on_lost = false`（默认）：警告后软暂停，每秒重查最多 100 次，
    ///   期间切回则无感继续，超时以「当前获取焦点的窗口不是原神」终止脚本。
    /// - `restore_focus_on_lost = true`：每秒自动激活窗口，10 次失败起每 10 次
    ///   升级为"最小化后激活"，无超时，直到恢复或取消。
    async fn ensure_game_focus(
        runtime: &Arc<ScriptHostRuntime>,
        log_pub: &LogPublisher,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        let hwnd = runtime.hwnd;
        if hwnd == 0 || runtime.process_name.is_empty() {
            return Ok(());
        }
        let is_focused = |foreground: &Option<String>| -> bool {
            if bgi_input::is_foreground_window(hwnd) {
                return true;
            }
            if crate::html_mask_host::is_any_mask_foreground() {
                return true;
            }
            if crate::html_mask_host::has_active_window()
                && foreground.as_deref().is_some_and(|name| {
                    name.eq_ignore_ascii_case("bettergi.exe")
                        || name.eq_ignore_ascii_case("msedgewebview2.exe")
                })
            {
                return true;
            }
            foreground
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&runtime.process_name))
        };
        let display_name = |foreground: &Option<String>| -> String {
            foreground
                .as_deref()
                .and_then(|name| Path::new(name).file_stem())
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "未知".to_string())
        };
        let wait_one_second = async || -> Result<(), HostError> {
            for _ in 0..20 {
                if cancel.load(Ordering::Acquire) {
                    return Err(HostError::Cancelled);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(())
        };

        let foreground = bgi_capture::windows_enum::foreground_process_name();
        if is_focused(&foreground) {
            return Ok(());
        }

        if runtime.restore_focus_on_lost {
            log_pub.emit(
                LogLevel::Warn,
                "Script",
                format!(
                    "当前获取焦点的窗口为: {}，不是原神，尝试恢复窗口",
                    display_name(&foreground)
                ),
            );
            let mut count = 0u32;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(HostError::Cancelled);
                }
                count += 1;
                if count >= 10 && count % 10 == 0 {
                    log_pub.emit(
                        LogLevel::Info,
                        "Script",
                        "多次尝试未恢复，尝试最小化后激活窗口！".to_string(),
                    );
                    bgi_input::minimize_and_activate_window(hwnd);
                } else {
                    bgi_input::focus_window(hwnd);
                }
                wait_one_second().await?;
                let foreground = bgi_capture::windows_enum::foreground_process_name();
                if is_focused(&foreground) {
                    return Ok(());
                }
            }
        }

        log_pub.emit(
            LogLevel::Warn,
            "Script",
            format!(
                "当前获取焦点的窗口为: {}，不是原神，暂停",
                display_name(&foreground)
            ),
        );
        for attempt in 1..=100u32 {
            wait_one_second().await?;
            let foreground = bgi_capture::windows_enum::foreground_process_name();
            if is_focused(&foreground) {
                return Ok(());
            }
            if attempt % 10 == 0 {
                log_pub.emit(
                    LogLevel::Warn,
                    "Script",
                    format!(
                        "当前获取焦点的窗口为: {}，不是原神，暂停",
                        display_name(&foreground)
                    ),
                );
            }
        }
        Err(HostError::Runtime(
            "sleep".into(),
            "当前获取焦点的窗口不是原神".into(),
        ))
    }

    /// 校验路径必须落在脚本项目根目录内。
    fn resolve_path(&self, raw: &str) -> Result<PathBuf, HostError> {
        resolve_under(&self.project_dir, raw)
    }

    fn arg(args: &[Value], index: usize) -> Result<&Value, HostError> {
        args.get(index)
            .ok_or_else(|| HostError::InvalidArgs(format!("参数 {index}"), "缺少参数".into()))
    }

    fn arg_str(args: &[Value], index: usize) -> Result<String, HostError> {
        Self::arg(args, index)?
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| HostError::InvalidArgs(format!("参数 {index}"), "应为字符串".into()))
    }

    fn arg_u64(args: &[Value], index: usize) -> Result<u64, HostError> {
        Self::arg(args, index)?
            .as_u64()
            .ok_or_else(|| HostError::InvalidArgs(format!("参数 {index}"), "应为非负整数".into()))
    }

    fn arg_i64(args: &[Value], index: usize) -> Result<i64, HostError> {
        value_i64(Self::arg(args, index)?)
            .ok_or_else(|| HostError::InvalidArgs(format!("参数 {index}"), "应为整数".into()))
    }

    fn arg_f64(args: &[Value], index: usize) -> Result<f64, HostError> {
        value_f64(Self::arg(args, index)?)
            .filter(|v| v.is_finite())
            .ok_or_else(|| HostError::InvalidArgs(format!("参数 {index}"), "应为有限数值".into()))
    }

}

impl HostKernel for CoreHostKernel {
    fn sync_call(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        self.sync_call_impl(method, args)
    }

    fn async_call(&self, method: &str, args: Vec<HostValue>) -> HostFuture {
        self.async_call_impl(method, args)
    }

    fn drop_handle(&self, handle: HostHandle) {
        self.handles.lock().unwrap().remove(&handle.id);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn api_manifest(&self) -> Vec<bgi_script::ModuleManifest> {
        self.router.api_manifest()
    }
}

fn frame_to_cv_image(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
) -> Result<CvImage, HostError> {
    let format = if is_bgr24 {
        ImageFormat::Bgr24
    } else {
        ImageFormat::Bgra32
    };
    let view = ImageView::from_tight(bytes, width, height, format)
        .map_err(|e| HostError::Runtime("capture".into(), e.to_string()))?;
    let image = CvImage::from_view(view)
        .map_err(|e| HostError::Runtime("capture".into(), e.to_string()))?;
    if is_bgr24 {
        Ok(image)
    } else {
        image
            .cvt_color(color_code::BGRA2BGR)
            .map_err(|e| HostError::Runtime("capture".into(), e.to_string()))
    }
}

fn load_template_mat_from_roots(
    assets_dir: &Path,
    relative: &str,
) -> Result<(PathBuf, CvImage), HostError> {
    let safe_rel = bgi_script::safe_relative(relative)
        .ok_or_else(|| HostError::Io(format!("非法模板相对路径: {relative}")))?;
    let in_assets = assets_dir.join(&safe_rel);
    let path = if in_assets.exists() {
        in_assets
    } else {
        assets_dir
            .parent()
            .unwrap_or(assets_dir)
            .join(&safe_rel)
    };
    let bytes = std::fs::read(&path)
        .map_err(|e| HostError::Io(format!("模板不存在或无法读取 ({}): {e}", path.display())))?;
    let mat = CvImage::imdecode_color(&bytes)
        .map_err(|e| HostError::Runtime("template".into(), e.to_string()))?;
    if mat.is_empty() {
        return Err(HostError::Io(format!(
            "模板解码失败: {}",
            path.display()
        )));
    }
    Ok((path, mat))
}

#[cfg(test)]
mod template_path_tests {
    use super::*;

    #[test]
    fn load_template_mat_supports_chinese_paths_and_blocks_traversal() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "bgi-tpl-中文测试-{}-{nonce}",
            std::process::id()
        ));
        let assets_dir = root.join("assets");
        let img_path = assets_dir.join("Templates/图标测试.png");
        std::fs::create_dir_all(img_path.parent().unwrap()).unwrap();
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30]));
        img.save(&img_path).unwrap();

        assert!(load_template_mat_from_roots(&assets_dir, "../escape.png").is_err());
        assert!(load_template_mat_from_roots(&assets_dir, "C:/Windows/win.ini").is_err());
        let (_p, mat) =
            load_template_mat_from_roots(&assets_dir, "Templates/图标测试.png").unwrap();
        assert_eq!(mat.cols(), 4);
        assert_eq!(mat.rows(), 4);
        let _ = std::fs::remove_dir_all(&root);
    }
}
