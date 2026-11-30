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

use bgi_capture::{CaptureError, CapturedFrame, CapturerBackend, FrameBufferPool};
use bgi_control::{CaptureMode, LogLevel, LogPublisher, NotificationConfig};
use bgi_cv::matchers::{frame_to_bgr_mat, match_template_subpix};
use bgi_pathing::{PathExecutor, PathingTaskFile, TpTask};
use bgi_script::error::HostError;
use bgi_script::kernel::{HostFuture, HostHandle, HostKernel, HostValue, canonical_method};
use bgi_task::{PauseController, TriggerLease, TriggerLeaseRegistry, UiCategory};
use opencv::core::{Mat, MatTraitConst, Point, Rect, Scalar, Size, min_max_loc, no_array};
use opencv::{imgcodecs, imgproc};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::capture_host::ActiveCapturer;
use crate::combat_vision::CombatVisionState;
use crate::cv_service::CvOcrServices;
use crate::mining_host::MiningActionLimits;
use crate::pathing_host::{CorePathingHost, PathingEvent};
use crate::script_macro::{ActionSink, MouseButton, play_key_mouse};

/// 一次 JS 运行共享的游戏侧服务。所有字段均来自 core 的同一组实例，
/// 避免 JS 截图与预览/寻路各自打开互相竞争的抓图会话。
pub(crate) struct ScriptHostRuntime {
    pub hwnd: isize,
    /// 绑定窗口的进程名（含 .exe），供"当前焦点不是原神"按进程名判定。
    pub process_name: String,
    /// 失焦时是否自动激活游戏窗口（false = 软暂停等待切回）。
    pub restore_focus_on_lost: bool,
    pub mode: CaptureMode,
    pub capturer: Arc<Mutex<ActiveCapturer>>,
    pub pool: Arc<FrameBufferPool>,
    pub cv_ocr: Arc<Mutex<CvOcrServices>>,
    pub assets_dir: PathBuf,
    pub pathing_dir: PathBuf,
    pub pathing_tx: mpsc::UnboundedSender<PathingEvent>,
    pub pauses: PauseController,
    pub trigger_leases: TriggerLeaseRegistry,
    pub mining_limits: MiningActionLimits,
    pub enable_e_skill_classify: bool,
    metrics: Mutex<GameMetrics>,
    template_cache: Mutex<HashMap<PathBuf, Mat>>,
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
        let mut guard = self.capturer.lock().unwrap();
        let reopen = match &*guard {
            Some((hwnd, mode, _)) => *hwnd != self.hwnd || *mode != self.mode,
            None => true,
        };
        if reopen {
            *guard = None;
            let backend = CapturerBackend::open(self.hwnd, self.mode, 16)
                .map_err(|e| HostError::Runtime("capture".into(), e.to_string()))?;
            *guard = Some((self.hwnd, self.mode, backend));
        }
        let backend = &mut guard.as_mut().unwrap().2;
        match backend.capture(&self.pool) {
            Ok(frame) => Ok(Some(frame)),
            Err(CaptureError::FrameNotReady) => Ok(None),
            Err(error) => {
                *guard = None;
                Err(HostError::Runtime("capture".into(), error.to_string()))
            }
        }
    }

    fn capture_frame(&self, cancel: &AtomicBool) -> Result<CapturedFrame, HostError> {
        for _ in 0..50 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            if let Some(frame) = self.capture_once()? {
                return Ok(frame);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(HostError::Runtime(
            "capture".into(),
            "等待游戏画面超时".into(),
        ))
    }

    fn capture_mat(&self, cancel: &AtomicBool) -> Result<Mat, HostError> {
        let frame = self.capture_frame(cancel)?;
        frame_to_bgr_mat(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
        .map_err(|e| HostError::Runtime("capture".into(), e.to_string()))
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
            .lock()
            .unwrap()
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

    fn template(&self, relative: &str) -> Result<Mat, HostError> {
        let path = self.game_root().join(relative);
        let mut cache = self.template_cache.lock().unwrap();
        if let Some(mat) = cache.get(&path) {
            return mat
                .try_clone()
                .map_err(|e| HostError::Runtime("template".into(), e.to_string()));
        }
        let mat = imgcodecs::imread(path.to_string_lossy().as_ref(), imgcodecs::IMREAD_COLOR)
            .map_err(|e| HostError::Runtime("template".into(), e.to_string()))?;
        if mat.empty() {
            return Err(HostError::Io(format!(
                "模板不存在或无法读取: {}",
                path.display()
            )));
        }
        cache.insert(path, mat.try_clone().map_err(cv_runtime)?);
        Ok(mat)
    }

    fn find_template(
        &self,
        source: &Mat,
        relative: &str,
        roi: Option<Rect>,
    ) -> Result<RegionResult, HostError> {
        let mut template = self.template(relative)?;
        let scale = (source.cols() as f64 / 1920.0)
            .min(source.rows() as f64 / 1080.0)
            .max(0.01);
        if (scale - 1.0).abs() > 0.01 {
            let mut resized = Mat::default();
            imgproc::resize(
                &template,
                &mut resized,
                Size::new(
                    (template.cols() as f64 * scale).round().max(1.0) as i32,
                    (template.rows() as f64 * scale).round().max(1.0) as i32,
                ),
                0.0,
                0.0,
                imgproc::INTER_AREA,
            )
            .map_err(cv_runtime)?;
            template = resized;
        }
        template_find_one(source, &template, roi, &json!({"threshold": 0.8}))
    }

    fn pathing_host(&self, task_id: u64, cancel: Arc<AtomicBool>) -> CorePathingHost {
        CorePathingHost {
            task_id,
            hwnd: self.hwnd,
            process_name: self.process_name.clone(),
            restore_focus_on_lost: self.restore_focus_on_lost,
            mode: self.mode,
            cancel,
            capturer: self.capturer.clone(),
            pool: self.pool.clone(),
            cv_ocr: self.cv_ocr.clone(),
            events_tx: self.pathing_tx.clone(),
            current_index: None,
            pauses: self.pauses.clone(),
            held_keys: Default::default(),
            right_mouse_held: false,
            mining_limits: self.mining_limits,
            combat_vision: CombatVisionState::new(self.enable_e_skill_classify),
        }
    }
}

#[derive(Debug, Clone)]
struct RegionResult {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    score: f64,
    text: String,
    exists: bool,
}

impl RegionResult {
    fn empty() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            score: 0.0,
            text: String::new(),
            exists: false,
        }
    }

    fn into_value(self, id: u64) -> Value {
        json!({
            "$handle": id,
            "$kind": "ImageRegion",
            "x": self.x,
            "y": self.y,
            "width": self.width,
            "height": self.height,
            "matchScore": self.score,
            "text": self.text,
            "isEmpty": !self.exists,
        })
    }
}

enum RecognitionKind {
    Template(Mat),
    Ocr,
}

struct RecognitionSpec {
    kind: RecognitionKind,
    roi: Option<Rect>,
}

enum ResourceValue {
    Mat(Mat),
    Recognition(RecognitionSpec),
    Region(RegionResult),
}

struct ResourceEntry {
    kind: &'static str,
    value: ResourceValue,
}

/// 脚本宿主实现。一个实例对应一次脚本运行，句柄作用域在实例内。
pub struct CoreHostKernel {
    log_pub: LogPublisher,
    project_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    runtime: Option<Arc<ScriptHostRuntime>>,
    next_handle: AtomicU64,
    handles: Mutex<HashMap<u64, ResourceEntry>>,
    timers: Mutex<Vec<TriggerLease>>,
    log_calls: AtomicU64,
    notification_cfg: Mutex<NotificationConfig>,
    allow_js_notification: bool,
    http_allowed_urls: Vec<String>,
    notify_times: Mutex<VecDeque<Instant>>,
    html_windows: Mutex<Vec<String>>,
}

fn load_manifest_policy(project_dir: &Path) -> (bool, Vec<String>) {
    let path = project_dir.join("manifest.json");
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(manifest) = bgi_script::Manifest::parse(&text)
    {
        return (manifest.allow_js_notification, manifest.http_allowed_urls);
    }
    (true, Vec::new())
}

fn check_js_http_permission(url: &str, cfg: &NotificationConfig, allowed_urls: &[String]) -> Result<(), HostError> {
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
        Self {
            log_pub,
            project_dir,
            cancel,
            runtime: None,
            next_handle: AtomicU64::new(1),
            handles: Mutex::new(HashMap::new()),
            timers: Mutex::new(Vec::new()),
            log_calls: AtomicU64::new(0),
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
        capturer: Arc<Mutex<ActiveCapturer>>,
        pool: Arc<FrameBufferPool>,
        cv_ocr: Arc<Mutex<CvOcrServices>>,
        assets_dir: PathBuf,
        pathing_dir: PathBuf,
        pathing_tx: mpsc::UnboundedSender<PathingEvent>,
        pauses: PauseController,
        trigger_leases: TriggerLeaseRegistry,
        mining_limits: MiningActionLimits,
        enable_e_skill_classify: bool,
    ) -> Self {
        self.runtime = Some(Arc::new(ScriptHostRuntime {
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
            template_cache: Mutex::new(HashMap::new()),
        }));
        self
    }

    #[allow(dead_code)]
    pub fn log_calls(&self) -> u64 {
        self.log_calls.load(Ordering::Relaxed)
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

    fn alloc_resource(&self, kind: &'static str, value: ResourceValue) -> u64 {
        let id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.handles
            .lock()
            .unwrap()
            .insert(id, ResourceEntry { kind, value });
        id
    }

    fn alloc_mat(&self, kind: &'static str, mat: Mat) -> HostValue {
        let id = self.alloc_resource(kind, ResourceValue::Mat(mat));
        HostHandle { id, kind }.to_value()
    }

    fn alloc_recognition(&self, spec: RecognitionSpec) -> HostValue {
        let id = self.alloc_resource("RecognitionObject", ResourceValue::Recognition(spec));
        HostHandle {
            id,
            kind: "RecognitionObject",
        }
        .to_value()
    }

    fn alloc_region(&self, result: RegionResult) -> HostValue {
        let id = self.alloc_resource("ImageRegion", ResourceValue::Region(result.clone()));
        result.into_value(id)
    }

    fn handle_id(value: &Value) -> Result<u64, HostError> {
        value
            .get("$handle")
            .and_then(Value::as_u64)
            .ok_or_else(|| HostError::InvalidArgs("handle".into(), "缺少有效句柄".into()))
    }

    fn resource_kind(&self, id: u64) -> Result<&'static str, HostError> {
        self.handles
            .lock()
            .unwrap()
            .get(&id)
            .map(|entry| entry.kind)
            .ok_or_else(|| HostError::Runtime("region".into(), "句柄已释放".into()))
    }

    fn clone_mat(&self, value: &Value) -> Result<Mat, HostError> {
        let id = Self::handle_id(value)?;
        let kind = self.resource_kind(id)?;
        let guard = self.handles.lock().unwrap();
        match &guard.get(&id).map(|entry| &entry.value) {
            Some(ResourceValue::Mat(mat)) => mat
                .try_clone()
                .map_err(|e| HostError::Runtime("Mat".into(), e.to_string())),
            _ => Err(HostError::InvalidArgs(
                "handle".into(),
                format!("句柄类型 {kind} 不是图像区域或 Mat"),
            )),
        }
    }

    fn clone_region(&self, value: &Value) -> Result<RegionResult, HostError> {
        let id = Self::handle_id(value)?;
        let guard = self.handles.lock().unwrap();
        match &guard.get(&id).map(|entry| &entry.value) {
            Some(ResourceValue::Region(region)) => Ok(region.clone()),
            _ => Err(HostError::InvalidArgs(
                "handle".into(),
                "句柄不是识别结果".into(),
            )),
        }
    }

    fn create_recognition(&self, method: &str, args: &[Value]) -> Result<HostValue, HostError> {
        let name = canonical_method(method);
        if name.eq_ignore_ascii_case("recognitionObject.ocr")
            || name.eq_ignore_ascii_case("recognitionObject.ocrMatch")
        {
            return Ok(self.alloc_recognition(RecognitionSpec {
                kind: RecognitionKind::Ocr,
                roi: parse_roi(args, 0)?,
            }));
        }
        let template = self.clone_mat(Self::arg(args, 0)?)?;
        Ok(self.alloc_recognition(RecognitionSpec {
            kind: RecognitionKind::Template(template),
            roi: parse_roi(args, 1)?,
        }))
    }

    /// 识别匹配入口：在句柄表锁内借用源 Mat 与识别模板直接匹配，避免每次深拷贝整帧
    /// （拾取循环每帧对数十个模板各调一次 find，深拷贝 6MB 源图会拖慢交互响应）。
    /// 匹配是纯 CV 调用、不回调 kernel，持锁安全；alloc_region 前先放锁。
    fn find(
        &self,
        source_value: &Value,
        recognition_value: &Value,
        multi: bool,
    ) -> Result<HostValue, HostError> {
        let source_id = Self::handle_id(source_value)?;
        let recog_id = Self::handle_id(recognition_value)?;
        let guard = self.handles.lock().unwrap();
        let source = match guard.get(&source_id).map(|entry| &entry.value) {
            Some(ResourceValue::Mat(mat)) => mat,
            Some(_) => {
                let kind = guard
                    .get(&source_id)
                    .map(|entry| entry.kind)
                    .unwrap_or("未知");
                return Err(HostError::InvalidArgs(
                    "handle".into(),
                    format!("句柄类型 {kind} 不是图像区域或 Mat"),
                ));
            }
            None => return Err(HostError::Runtime("region".into(), "句柄已释放".into())),
        };
        let spec = match guard.get(&recog_id).map(|entry| &entry.value) {
            Some(ResourceValue::Recognition(spec)) => spec,
            Some(_) => {
                return Err(HostError::InvalidArgs(
                    "handle".into(),
                    "句柄不是 RecognitionObject".into(),
                ));
            }
            None => {
                return Err(HostError::Runtime(
                    "region".into(),
                    "识别对象句柄已释放".into(),
                ));
            }
        };
        let roi = clamp_roi(source.cols(), source.rows(), spec.roi)?;
        match &spec.kind {
            RecognitionKind::Template(template) => {
                if multi {
                    let results = template_find_multi(source, template, roi, recognition_value)?;
                    drop(guard);
                    return Ok(Value::Array(
                        results.into_iter().map(|r| self.alloc_region(r)).collect(),
                    ));
                }
                let result = template_find_one(source, template, roi, recognition_value)?;
                drop(guard);
                return Ok(self.alloc_region(result));
            }
            RecognitionKind::Ocr => {
                let source_cols = source.cols();
                let source_rows = source.rows();
                let ocr_result = self
                    .runtime()?
                    .cv_ocr
                    .lock()
                    .unwrap()
                    .ocr_script_mat(source, roi)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                drop(guard);
                if multi {
                    return Ok(Value::Array(
                        ocr_result
                            .regions
                            .into_iter()
                            .map(|item| {
                                self.alloc_region(RegionResult {
                                    x: item.x as f64,
                                    y: item.y as f64,
                                    width: item.width as f64,
                                    height: item.height as f64,
                                    score: item.score as f64,
                                    text: item.text,
                                    exists: true,
                                })
                            })
                            .collect(),
                    ));
                }
                let rect = roi.unwrap_or(Rect::new(0, 0, source_cols, source_rows));
                return Ok(self.alloc_region(RegionResult {
                    x: rect.x as f64,
                    y: rect.y as f64,
                    width: rect.width as f64,
                    height: rect.height as f64,
                    score: ocr_result.regions.first().map_or(0.0, |r| r.score as f64),
                    exists: !ocr_result.text.trim().is_empty(),
                    text: ocr_result.text,
                }));
            }
        }
    }

    fn click_client(&self, x: i32, y: i32) -> Result<(), HostError> {
        let runtime = self.runtime()?;
        let metrics = *runtime.metrics.lock().unwrap();
        let (actual_w, actual_h) = bgi_input::window_client_size(runtime.hwnd)
            .ok_or_else(|| HostError::Runtime("input".into(), "无法读取游戏客户区尺寸".into()))?;
        let sx = actual_w as f64 / metrics.width.max(1) as f64;
        let sy = actual_h as f64 / metrics.height.max(1) as f64;
        let actual_x = (x as f64 * sx).round() as i32;
        let actual_y = (y as f64 * sy).round() as i32;
        let _pause = runtime.pauses.pause();
        if bgi_input::mouse_left_click_client_checked(runtime.hwnd, actual_x, actual_y) {
            Ok(())
        } else {
            Err(HostError::Runtime(
                "input".into(),
                "游戏窗口不在前台或点击发送失败".into(),
            ))
        }
    }

    fn minimap(&self) -> Result<bgi_pathing::MinimapObservation, HostError> {
        let runtime = self.runtime()?;
        let frame = runtime.capture_frame(&self.cancel)?;
        runtime
            .cv_ocr
            .lock()
            .unwrap()
            .locate_minimap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                None,
            )
            .map_err(|e| HostError::Runtime("minimap".into(), e))?
            .ok_or_else(|| HostError::Runtime("minimap".into(), "未能定位小地图坐标".into()))
    }

    fn bigmap(&self) -> Result<(bgi_pathing::BigMapProjection, usize), HostError> {
        let runtime = self.runtime()?;
        let frame = runtime.capture_frame(&self.cancel)?;
        runtime
            .cv_ocr
            .lock()
            .unwrap()
            .locate_bigmap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map_err(|e| HostError::Runtime("bigmap".into(), e))?
            .ok_or_else(|| HostError::Runtime("bigmap".into(), "未能定位大地图坐标".into()))
    }

    fn run_pathing(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        task_id: u64,
        name: String,
        task: PathingTaskFile,
    ) -> Result<HostValue, HostError> {
        let mut host = runtime.pathing_host(task_id, cancel);
        let result = PathExecutor::run(&mut host, &name, &task);
        bgi_input::release_all_keys();
        result.map_err(|e| HostError::Runtime("pathingScript".into(), e))?;
        Ok(Value::Null)
    }

    fn click_white_confirm(
        runtime: &Arc<ScriptHostRuntime>,
        source: &Mat,
        left: bool,
    ) -> Result<bool, HostError> {
        let width = source.cols();
        let height = source.rows();
        let roi = Rect::new(
            if left { 0 } else { width * 3 / 4 },
            height / 4,
            width / 4,
            height - height / 4,
        );
        let button = runtime.find_template(
            source,
            "GameTask/Common/Element/Assets/1920x1080/btn_white_confirm.png",
            Some(roi),
        )?;
        if button.exists {
            click_result(runtime, &button)?;
        }
        Ok(button.exists)
    }

    fn switch_party(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        party_name: String,
    ) -> Result<bool, HostError> {
        let pattern = regex::Regex::new(&party_name)
            .map_err(|e| HostError::InvalidArgs("partyName".into(), e.to_string()))?;
        bgi_input::focus_window(runtime.hwnd);
        let mut opened_by_job = false;
        let mut source = runtime.capture_mat(&cancel)?;
        let choose_path = "GameTask/Common/Element/Assets/1920x1080/party_btn_choose_view.png";
        let delete_path = "GameTask/Common/Element/Assets/1920x1080/party_btn_delete.png";
        let mut scale = asset_scale(&source);
        let mut choose =
            runtime.find_template(&source, choose_path, Some(party_choose_roi(&source, scale)))?;
        if !choose.exists {
            Self::return_main_ui(runtime.clone(), cancel.clone())?;
            opened_by_job = true;
            for _ in 0..2 {
                bgi_input::key_tap(0x4C, 35); // L：队伍配置
                for _ in 0..7 {
                    job_sleep(&cancel, 600)?;
                    source = runtime.capture_mat(&cancel)?;
                    scale = asset_scale(&source);
                    choose = runtime.find_template(
                        &source,
                        choose_path,
                        Some(party_choose_roi(&source, scale)),
                    )?;
                    if choose.exists {
                        break;
                    }
                }
                if choose.exists {
                    break;
                }
            }
            if !choose.exists {
                return Ok(false);
            }
            job_sleep(&cancel, 500)?;
            source = runtime.capture_mat(&cancel)?;
            choose = runtime.find_template(
                &source,
                choose_path,
                Some(party_choose_roi(&source, scale)),
            )?;
        }

        let current_roi = Rect::new(
            (choose.x + choose.width) as i32,
            choose.y as i32,
            (350.0 * scale) as i32,
            choose.height.max(1.0) as i32,
        );
        let current = runtime
            .cv_ocr
            .lock()
            .unwrap()
            .ocr_script_mat(&source, Some(current_roi))
            .map_err(|e| HostError::Runtime("partyOcr".into(), e))?;
        let current_name = current
            .text
            .replace(['"', '\r'], "")
            .split('\n')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if pattern.is_match(&current_name) {
            if opened_by_job {
                bgi_input::key_tap(0x1B, 35);
                job_sleep(&cancel, 500)?;
                Self::return_main_ui(runtime, cancel)?;
            }
            return Ok(true);
        }

        let mut delete = RegionResult::empty();
        for _ in 0..4 {
            click_result(&runtime, &choose)?;
            job_sleep(&cancel, 500)?;
            source = runtime.capture_mat(&cancel)?;
            scale = asset_scale(&source);
            let roi = Rect::new(
                source.cols() / 4,
                source.rows() - (120.0 * scale) as i32,
                source.cols() / 2,
                (120.0 * scale) as i32,
            );
            delete = runtime.find_template(&source, delete_path, Some(roi))?;
            if delete.exists {
                break;
            }
        }
        if !delete.exists {
            if opened_by_job {
                Self::return_main_ui(runtime, cancel)?;
            }
            return Ok(false);
        }

        click_logical(&runtime, 700.0, 125.0)?;
        job_sleep(&cancel, 50)?;
        bgi_input::mouse_left_down();
        job_sleep(&cancel, 450)?;
        bgi_input::mouse_left_up();
        job_sleep(&cancel, 100)?;

        for page in 0..16 {
            source = runtime.capture_mat(&cancel)?;
            let roi = Rect::new(
                0,
                (80.0 * scale) as i32,
                (delete.x + delete.width) as i32,
                (delete.y - 80.0 * scale).max(1.0) as i32,
            );
            let ocr = runtime
                .cv_ocr
                .lock()
                .unwrap()
                .ocr_script_mat(&source, Some(roi))
                .map_err(|e| HostError::Runtime("partyOcr".into(), e))?;
            if let Some(found) = ocr
                .regions
                .iter()
                .find(|region| pattern.is_match(&region.text))
            {
                click_actual(
                    &runtime,
                    (found.x + found.width + 100.0 * scale as f32) as i32,
                    (found.y + found.height) as i32,
                )?;
                job_sleep(&cancel, 200)?;
                let confirm_source = runtime.capture_mat(&cancel)?;
                Self::click_white_confirm(&runtime, &confirm_source, true)?;
                for _ in 0..10 {
                    job_sleep(&cancel, 1000)?;
                    let current = runtime.capture_mat(&cancel)?;
                    let current_delete = runtime.find_template(&current, delete_path, None)?;
                    if !current_delete.exists {
                        let second = runtime.capture_mat(&cancel)?;
                        Self::click_white_confirm(&runtime, &second, false)?;
                        job_sleep(&cancel, 500)?;
                        if opened_by_job {
                            Self::return_main_ui(runtime, cancel)?;
                        }
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            let Some(lowest) = ocr
                .regions
                .iter()
                .filter(|region| region.x > 35.0 * scale as f32 && region.x < 100.0 * scale as f32)
                .max_by(|a, b| a.y.total_cmp(&b.y))
            else {
                break;
            };
            if lowest.y < 777.0 * scale as f32 && page > 0 {
                break;
            }
            if page == 0 {
                click_logical(&runtime, 600.0, 200.0)?;
                job_sleep(&cancel, 300)?;
            }
            click_actual(
                &runtime,
                roi.x + roi.width / 2,
                (lowest.y + lowest.height) as i32,
            )?;
            job_sleep(&cancel, 400)?;
        }
        Self::return_main_ui(runtime, cancel)?;
        Ok(false)
    }

    fn wait_main_ui(
        runtime: &Arc<ScriptHostRuntime>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<bool, HostError> {
        for _ in 0..120 {
            let source = runtime.capture_mat(cancel)?;
            let roi = Rect::new(0, 0, source.cols() / 4, source.rows() / 4);
            let paimon = runtime.find_template(
                &source,
                "GameTask/Common/Element/Assets/1920x1080/paimon_menu.png",
                Some(roi),
            )?;
            if paimon.exists {
                return Ok(true);
            }
            job_sleep(cancel, 1000)?;
        }
        Ok(false)
    }

    fn relogin(runtime: Arc<ScriptHostRuntime>, cancel: Arc<AtomicBool>) -> Result<(), HostError> {
        const MENU: &str = "GameTask/AutoWood/Assets/1920x1080/menu_bag.png";
        const CONFIRM: &str = "GameTask/AutoWood/Assets/1920x1080/confirm.png";
        const ENTER: &str = "GameTask/AutoWood/Assets/1920x1080/exit_welcome.png";
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..10 {
            bgi_input::key_tap(0x1B, 35);
            job_sleep(&cancel, 1200)?;
            let source = runtime.capture_mat(&cancel)?;
            let menu = runtime.find_template(
                &source,
                MENU,
                Some(Rect::new(0, 0, source.cols() / 2, source.rows())),
            )?;
            if menu.exists {
                break;
            }
        }
        for _ in 0..5 {
            click_logical(&runtime, 50.0, 1030.0)?;
            job_sleep(&cancel, 800)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, CONFIRM, None)?.exists {
                break;
            }
        }
        for _ in 0..5 {
            let source = runtime.capture_mat(&cancel)?;
            let confirm = runtime.find_template(&source, CONFIRM, None)?;
            if !confirm.exists {
                break;
            }
            click_result(&runtime, &confirm)?;
            job_sleep(&cancel, 1000)?;
        }
        job_sleep(&cancel, 1000)?;

        let mut entered = false;
        for _ in 0..120 {
            let source = runtime.capture_mat(&cancel)?;
            let enter = runtime.find_template(
                &source,
                ENTER,
                Some(Rect::new(
                    0,
                    source.rows() / 2,
                    source.cols(),
                    source.rows() / 2,
                )),
            )?;
            if enter.exists {
                entered = true;
                break;
            }
            job_sleep(&cancel, 1000)?;
        }
        if !entered {
            return Err(HostError::Runtime(
                "genshin.relogin".into(),
                "未检测到进入游戏界面".into(),
            ));
        }
        let mut closed = false;
        for _ in 0..120 {
            click_logical(&runtime, 955.0, 666.0)?;
            job_sleep(&cancel, 1000)?;
            let source = runtime.capture_mat(&cancel)?;
            if !runtime.find_template(&source, ENTER, None)?.exists {
                closed = true;
                break;
            }
        }
        if !closed {
            return Err(HostError::Runtime(
                "genshin.relogin".into(),
                "进入游戏按钮未消失，可能未点击成功".into(),
            ));
        }
        let _ = Self::wait_main_ui(&runtime, &cancel)?;
        job_sleep(&cancel, 500)
    }

    fn click_black_confirm(
        runtime: &Arc<ScriptHostRuntime>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<bool, HostError> {
        for _ in 0..5 {
            let source = runtime.capture_mat(cancel)?;
            let button = runtime.find_template(
                &source,
                "GameTask/Common/Element/Assets/1920x1080/btn_black_confirm.png",
                None,
            )?;
            if !button.exists {
                return Ok(true);
            }
            click_result(runtime, &button)?;
            job_sleep(cancel, 1000)?;
        }
        Ok(false)
    }

    fn wonderland_cycle(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        const CLOSE: &str = "GameTask/Common/Element/Assets/1920x1080/wonderland_close.png";
        const BACK: &str = "GameTask/Common/Element/Assets/1920x1080/btn_back_teyvat.png";
        const BLACK: &str = "GameTask/Common/Element/Assets/1920x1080/btn_black_confirm.png";
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..10 {
            bgi_input::key_tap(0x75, 35); // F6
            job_sleep(&cancel, 1000)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, CLOSE, None)?.exists {
                break;
            }
        }
        for _ in 0..5 {
            click_logical(&runtime, 680.0, 310.0)?;
            job_sleep(&cancel, 800)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, BLACK, None)?.exists {
                break;
            }
        }
        let _ = Self::click_black_confirm(&runtime, &cancel)?;
        job_sleep(&cancel, 1000)?;
        let _ = Self::wait_main_ui(&runtime, &cancel)?;
        job_sleep(&cancel, 500)?;

        for _ in 0..20 {
            bgi_input::key_tap(0x1B, 35);
            job_sleep(&cancel, 800)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, BACK, None)?.exists {
                break;
            }
        }
        for _ in 0..5 {
            let source = runtime.capture_mat(&cancel)?;
            let back = runtime.find_template(&source, BACK, None)?;
            if back.exists {
                click_result(&runtime, &back)?;
            }
            job_sleep(&cancel, 800)?;
            let confirm_source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&confirm_source, BLACK, None)?.exists {
                break;
            }
        }
        let _ = Self::click_black_confirm(&runtime, &cancel)?;
        job_sleep(&cancel, 1000)?;
        let _ = Self::wait_main_ui(&runtime, &cancel)?;
        job_sleep(&cancel, 500)
    }

    fn tp_to_statue(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        let frame = runtime.capture_frame(&cancel)?;
        let position = runtime
            .cv_ocr
            .lock()
            .unwrap()
            .locate_minimap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                None,
            )
            .map_err(|e| HostError::Runtime("minimap".into(), e))?
            .ok_or_else(|| HostError::Runtime("minimap".into(), "无法确定当前位置".into()))?;
        let path = runtime
            .game_root()
            .join("GameTask/AutoTrackPath/Assets/tp.json");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
        let file: TpFile = serde_json::from_str(&text)
            .map_err(|e| HostError::Runtime("tp.json".into(), e.to_string()))?;
        let (x, y) = file
            .data
            .iter()
            .filter(|scene| scene.map_name == "Teyvat")
            .flat_map(|scene| &scene.points)
            .filter(|point| point.point_type == "Goddess")
            .filter_map(TpPoint::xy)
            .min_by(|(ax, ay), (bx, by)| {
                let ad =
                    (ax - position.game_x as f64).powi(2) + (ay - position.game_y as f64).powi(2);
                let bd =
                    (bx - position.game_x as f64).powi(2) + (by - position.game_y as f64).powi(2);
                ad.total_cmp(&bd)
            })
            .ok_or_else(|| HostError::Runtime("tp.json".into(), "未找到七天神像".into()))?;
        let mut host = runtime.pathing_host(0, cancel.clone());
        let result = TpTask::teleport(&mut host, x, y);
        bgi_input::release_all_keys();
        result.map_err(|e| HostError::Runtime("genshin.tpToStatueOfTheSeven".into(), e))?;
        job_sleep(&cancel, 5000)
    }

    fn return_main_ui(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        // 对齐 C# ReturnMainUiTask：主界面判定 = 彩色 paimon_menu 模板 @ 左上 1/4（阈值 0.8）。
        // 背包等系统页打开时左上角派蒙按钮消失 → 判非主界面 → 按 ESC 关闭。
        // 旧实现复用 classify_ui_step 的灰度判定会在背包页误命中而不按 ESC，
        // 导致脚本随后 keyPress("B") 反而把背包关掉。
        const PAIMON: &str = "GameTask/Common/Element/Assets/1920x1080/paimon_menu.png";
        const EXIT_DOOR: &str = "GameTask/Common/Element/Assets/1920x1080/btn_exit_door.png";
        let paimon_ready = runtime.template(PAIMON).is_ok();
        let door = runtime.template(EXIT_DOOR).ok();
        if paimon_ready {
            let is_in_main_ui = |source: &Mat| -> Result<bool, HostError> {
                let roi = Rect::new(0, 0, source.cols() / 4, source.rows() / 4);
                let result = runtime.find_template(source, PAIMON, Some(roi))?;
                Ok(result.exists)
            };

            let frame = runtime.capture_mat(&cancel)?;
            if is_in_main_ui(&frame)? {
                return Ok(());
            }
            for _ in 0..8 {
                if cancel.load(Ordering::Acquire) {
                    return Err(HostError::Cancelled);
                }
                bgi_input::key_tap(0x1B, 35);
                job_sleep(&cancel, 900)?;
                let frame = runtime.capture_mat(&cancel)?;
                if is_in_main_ui(&frame)? {
                    return Ok(());
                }
                // 秘境 ESC 菜单里的红色“退出秘境”门按钮：命中则点击并等传送
                if let Some(door_mat) = &door {
                    let door_result =
                        template_find_one(&frame, door_mat, None, &json!({"threshold": 0.8}))?;
                    if door_result.exists {
                        let _pause = runtime.pauses.pause();
                        bgi_input::mouse_left_click_client(
                            runtime.hwnd,
                            (door_result.x + door_result.width / 2.0) as i32,
                            (door_result.y + door_result.height / 2.0) as i32,
                        );
                        drop(_pause);
                        job_sleep(&cancel, 5000)?;
                        let frame = runtime.capture_mat(&cancel)?;
                        if is_in_main_ui(&frame)? {
                            return Ok(());
                        }
                    }
                }
            }
            // 兜底：RETURN → 500ms → ESC（对齐 C# 未知页面处理，静默结束不抛错）
            bgi_input::key_tap(0x0D, 35);
            job_sleep(&cancel, 500)?;
            bgi_input::key_tap(0x1B, 35);
            return Ok(());
        }
        Self::return_main_ui_legacy(runtime, cancel)
    }

    /// 旧实现：依赖 classify_ui_step 的灰度 UI 分类（C# 模板资产缺失时的兜底）。
    fn return_main_ui_legacy(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        for attempt in 0..8 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let frame = runtime.capture_frame(&cancel)?;
            let category = runtime.cv_ocr.lock().unwrap().classify_ui_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            );
            if category == UiCategory::Gameplay {
                return Ok(());
            }
            if attempt > 0 {
                bgi_input::key_tap(0x1B, 35);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(HostError::Runtime(
            "genshin.returnMainUi".into(),
            "连续返回后仍未识别到游戏主界面".into(),
        ))
    }

    fn read_uid(runtime: Arc<ScriptHostRuntime>, cancel: Arc<AtomicBool>) -> Result<u64, HostError> {
        let frame = runtime.capture_frame(&cancel)?;
        let mat = frame_to_bgr_mat(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
        .map_err(|e| HostError::Runtime("genshin.uid".into(), e.to_string()))?;
        let w = mat.cols();
        let h = mat.rows();
        let roi_x = ((w as f64) * 0.84).round() as i32;
        let roi_y = ((h as f64) * 0.94).round() as i32;
        let roi = Rect::new(
            roi_x.clamp(0, w - 1),
            roi_y.clamp(0, h - 1),
            (w - roi_x).max(1),
            (h - roi_y).max(1),
        );
        let ocr = runtime
            .cv_ocr
            .lock()
            .unwrap()
            .ocr_script_mat(&mat, Some(roi))
            .map_err(|e| HostError::Runtime("genshin.uid".into(), e))?;
        let mut best_digits = String::new();
        let mut cur = String::new();
        for ch in ocr.text.chars() {
            if ch.is_ascii_digit() {
                cur.push(ch);
            } else {
                if cur.len() > best_digits.len() {
                    best_digits = std::mem::take(&mut cur);
                }
                cur.clear();
            }
        }
        if cur.len() > best_digits.len() {
            best_digits = cur;
        }
        if best_digits.len() >= 8
            && let Ok(uid) = best_digits.parse::<u64>()
        {
            return Ok(uid);
        }
        Ok(0)
    }

    fn set_big_map_zoom_level(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        target_level: f64,
    ) -> Result<(), HostError> {
        let target = target_level.clamp(1.0, 6.0);
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..8 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let frame = runtime.capture_frame(&cancel)?;
            let proj = runtime
                .cv_ocr
                .lock()
                .unwrap()
                .locate_bigmap_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                )
                .map_err(|e| HostError::Runtime("genshin.setBigMapZoomLevel".into(), e))?;
            let Some((projection, _)) = proj else {
                return Err(HostError::Runtime(
                    "genshin.setBigMapZoomLevel".into(),
                    "当前未处于大地图或无法定位大地图".into(),
                ));
            };
            let current = bgi_pathing::planner::estimate_bigmap_zoom_level(&projection) as f64;
            let diff = target - current;
            if diff.abs() <= 0.25 {
                return Ok(());
            }
            // zoomLevel 越大地图越小（滚轮向下 -1 缩小，向上 +1 放大）
            let notch = if diff > 0.0 { -1 } else { 1 };
            let _ = bgi_input::mouse_wheel_notch_checked(
                runtime.hwnd,
                (frame.width / 2) as i32,
                (frame.height / 2) as i32,
                (frame.width, frame.height),
                notch,
            );
            job_sleep(&cancel, 140)?;
        }
        Ok(())
    }

    fn click_map_point(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        target_x: f64,
        target_y: f64,
    ) -> Result<(), HostError> {
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..12 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let frame = runtime.capture_frame(&cancel)?;
            let proj = runtime
                .cv_ocr
                .lock()
                .unwrap()
                .locate_bigmap_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                )
                .map_err(|e| HostError::Runtime("genshin.clickMapPoint".into(), e))?;
            let Some((p, _)) = proj else {
                return Err(HostError::Runtime(
                    "genshin.clickMapPoint".into(),
                    "当前未处于大地图或无法定位大地图".into(),
                ));
            };
            let w = frame.width as f64;
            let h = frame.height as f64;
            let sx = ((p.game_tl_x as f64 - target_x)
                / (p.game_tl_x as f64 - p.game_br_x as f64))
                * w;
            let sy = ((p.game_tl_y as f64 - target_y)
                / (p.game_tl_y as f64 - p.game_br_y as f64))
                * h;
            if sx >= 120.0 && sx <= w - 120.0 && sy >= 80.0 && sy <= h - 80.0 {
                bgi_input::mouse_left_click_client_checked(
                    runtime.hwnd,
                    sx.round() as i32,
                    sy.round() as i32,
                );
                return Ok(());
            }
            let cx = (w * 0.5).round() as i32;
            let cy = (h * 0.5).round() as i32;
            let dx = (w * 0.5 - sx).clamp(-w * 0.35, w * 0.35).round() as i32;
            let dy = (h * 0.5 - sy).clamp(-h * 0.35, h * 0.35).round() as i32;
            bgi_input::mouse_drag_client(runtime.hwnd, cx, cy, cx + dx, cy + dy);
            job_sleep(&cancel, 160)?;
        }
        Err(HostError::Runtime(
            "genshin.clickMapPoint".into(),
            format!("拖拽多次仍未将 ({target_x:.1}, {target_y:.1}) 移入大地图可视区"),
        ))
    }
}

impl HostKernel for CoreHostKernel {
    fn sync_call(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        let name = canonical_method(method);
        match name.as_str() {
            "log.info" | "log.warn" | "log.error" | "log.debug" => {
                let message = Self::arg_str(&args, 0)?;
                let level = match name.as_str() {
                    "log.warn" => LogLevel::Warn,
                    "log.error" => LogLevel::Error,
                    "log.debug" => LogLevel::Debug,
                    _ => LogLevel::Info,
                };
                self.log_calls.fetch_add(1, Ordering::Relaxed);
                self.log_pub.emit(level, "Script", message);
                Ok(Value::Null)
            }
            "notification.send" | "notification.error" => {
                let title = Self::arg_str(&args, 0)?;
                let message = args.get(1).and_then(Value::as_str).unwrap_or("");
                let text = if message.is_empty() {
                    title
                } else {
                    format!("{title}: {message}")
                };
                let is_err = name == "notification.error";
                let level = if is_err {
                    LogLevel::Error
                } else {
                    LogLevel::Info
                };
                self.log_pub.emit(level, "Notification", &text);

                let cfg = self.notification_cfg.lock().unwrap().clone();
                if cfg.js_notification_enabled && self.allow_js_notification {
                    let lower = text.to_ascii_lowercase();
                    let bad_content = text.chars().count() > 500
                        || lower.contains("<script>")
                        || lower.contains("http://")
                        || lower.contains("https://");
                    if bad_content {
                        self.log_pub
                            .emit(LogLevel::Warn, "Notification", format!("JS 通知内容被安全拦截: {text}"));
                        return Ok(Value::Bool(false));
                    }
                    let allowed_rate = {
                        let now = Instant::now();
                        let mut q = self.notify_times.lock().unwrap();
                        while q.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
                            q.pop_front();
                        }
                        if q.len() >= 5 {
                            false
                        } else {
                            q.push_back(now);
                            true
                        }
                    };
                    if !allowed_rate {
                        self.log_pub
                            .emit(LogLevel::Warn, "Notification", "JS 通知超过每分钟 5 条限流，已拦截");
                        return Ok(Value::Bool(false));
                    }
                    let event = if is_err { "JsError" } else { "JsCustom" };
                    let result = if is_err { "Error" } else { "Success" };
                    crate::notifier::notify_async(
                        cfg,
                        self.log_pub.clone(),
                        crate::notifier::NotificationPayload::new(event, result, text),
                    );
                }
                Ok(Value::Bool(true))
            }
            "serverTime.getServerTimeZoneOffset" => {
                let offset_ms = self.notification_cfg.lock().unwrap().server_time_offset_minutes as i64 * 60_000;
                Ok(json!(offset_ms))
            }
            "mask.addText" => {
                let group = Self::arg_str(&args, 0)?;
                let x = Self::arg_f64(&args, 1)? as f32;
                let y = Self::arg_f64(&args, 2)? as f32;
                let text = Self::arg_str(&args, 3)?;
                let size = args.get(4).and_then(Value::as_f64).unwrap_or(16.0) as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Text {
                        text,
                        origin: bgi_mask::Pt::new(x, y),
                        style: Some(bgi_mask::TextStyle {
                            fg: Some(bgi_mask::Rgba::WHITE),
                            bg: Some(bgi_mask::Rgba::new(15, 23, 42, 180)),
                            font_size_px: Some(size.max(8.0)),
                            numeric: false,
                        }),
                    },
                );
                Ok(Value::Null)
            }
            "mask.addRect" => {
                let group = Self::arg_str(&args, 0)?;
                let x = Self::arg_f64(&args, 1)? as f32;
                let y = Self::arg_f64(&args, 2)? as f32;
                let w = Self::arg_f64(&args, 3)? as f32;
                let h = Self::arg_f64(&args, 4)? as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Rect {
                        bounds: bgi_mask::RectPx::new(x, y, w, h),
                        stroke: Some(bgi_mask::Stroke::new(
                            bgi_mask::Rgba::new(56, 189, 248, 220),
                            2.0,
                        )),
                    },
                );
                Ok(Value::Null)
            }
            "mask.addCircle" => {
                let group = Self::arg_str(&args, 0)?;
                let x = Self::arg_f64(&args, 1)? as f32;
                let y = Self::arg_f64(&args, 2)? as f32;
                let r = args.get(3).and_then(Value::as_f64).unwrap_or(6.0) as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Circle {
                        center: bgi_mask::Pt::new(x, y),
                        radius_px: r.max(1.0),
                        fill: Some(bgi_mask::Rgba::new(245, 158, 11, 140)),
                        stroke: Some(bgi_mask::Stroke::new(bgi_mask::Rgba::WHITE, 1.5)),
                    },
                );
                Ok(Value::Null)
            }
            "mask.addLine" => {
                let group = Self::arg_str(&args, 0)?;
                let x1 = Self::arg_f64(&args, 1)? as f32;
                let y1 = Self::arg_f64(&args, 2)? as f32;
                let x2 = Self::arg_f64(&args, 3)? as f32;
                let y2 = Self::arg_f64(&args, 4)? as f32;
                crate::overlay_features::js_mask_add_shape(
                    &group,
                    bgi_mask::MaskShape::Line {
                        from: bgi_mask::Pt::new(x1, y1),
                        to: bgi_mask::Pt::new(x2, y2),
                        stroke: Some(bgi_mask::Stroke::new(
                            bgi_mask::Rgba::new(74, 222, 128, 220),
                            2.0,
                        )),
                    },
                );
                Ok(Value::Null)
            }
            "mask.setHtml" => {
                let group = Self::arg_str(&args, 0)?;
                let html = Self::arg_str(&args, 1)?;
                crate::overlay_features::js_mask_set_html(&group, &html);
                Ok(Value::Null)
            }
            "mask.clear" => {
                let group = Self::arg_str(&args, 0)?;
                crate::overlay_features::js_mask_clear(&group);
                Ok(Value::Null)
            }
            "htmlMask.show" => {
                let url_or_path = Self::arg_str(&args, 0)?;
                let requested_id = args
                    .get(1)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let target_hwnd = self.runtime.as_ref().map(|r| r.hwnd).unwrap_or(0);
                let id = crate::html_mask_host::show_window(
                    &url_or_path,
                    requested_id,
                    &self.project_dir,
                    target_hwnd,
                    self.log_pub.clone(),
                )
                .map_err(|e| HostError::Runtime("htmlMask.show".into(), e))?;
                let mut tracked = self.html_windows.lock().unwrap();
                if !tracked.contains(&id) {
                    tracked.push(id.clone());
                }
                Ok(Value::String(id))
            }
            "htmlMask.close" => {
                let id = Self::arg_str(&args, 0)?;
                let closed = crate::html_mask_host::close_window(&id);
                self.html_windows.lock().unwrap().retain(|w| w != &id);
                Ok(Value::Bool(closed))
            }
            "htmlMask.closeAll" => {
                for id in crate::html_mask_host::get_window_ids() {
                    crate::html_mask_host::close_window(&id);
                }
                self.html_windows.lock().unwrap().clear();
                Ok(Value::Null)
            }
            "htmlMask.getWindowIds" => {
                Ok(json!(crate::html_mask_host::get_window_ids()))
            }
            "htmlMask.exists" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(Value::Bool(crate::html_mask_host::exists(&id)))
            }
            "htmlMask.setClickThrough" => {
                let id = Self::arg_str(&args, 0)?;
                let enabled = args.get(1).and_then(Value::as_bool).unwrap_or(true);
                crate::html_mask_host::set_click_through(&id, enabled)
                    .map_err(|e| HostError::Runtime("htmlMask.setClickThrough".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.getClickThrough" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(Value::Bool(crate::html_mask_host::get_click_through(&id)))
            }
            "htmlMask.toggleClickThrough" => {
                let id = Self::arg_str(&args, 0)?;
                let state = crate::html_mask_host::toggle_click_through(&id)
                    .map_err(|e| HostError::Runtime("htmlMask.toggleClickThrough".into(), e))?;
                Ok(Value::Bool(state))
            }
            "htmlMask.send" => {
                let id = Self::arg_str(&args, 0)?;
                let url = Self::arg_str(&args, 1)?;
                let data = args.get(2).and_then(Value::as_str).unwrap_or("{}");
                crate::html_mask_host::send_to_html(&id, &url, data)
                    .map_err(|e| HostError::Runtime("htmlMask.send".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.respond" => {
                let id = Self::arg_str(&args, 0)?;
                let request_id = Self::arg_str(&args, 1)?;
                let data = args.get(2).and_then(Value::as_str).unwrap_or("{}");
                crate::html_mask_host::respond_to_html(&id, &request_id, data)
                    .map_err(|e| HostError::Runtime("htmlMask.respond".into(), e))?;
                Ok(Value::Null)
            }
            "htmlMask.poll" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(match crate::html_mask_host::poll_from_html(&id) {
                    Some(msg) => Value::String(msg),
                    None => Value::Null,
                })
            }
            "htmlMask.pollAll" => {
                let id = Self::arg_str(&args, 0)?;
                Ok(Value::String(crate::html_mask_host::poll_all_from_html(&id)))
            }
            "keyDown" | "keyUp" | "keyPress" => {
                let vk = parse_vk(Self::arg(&args, 0)?)?;
                match name.as_str() {
                    "keyDown" => bgi_input::key_down(vk),
                    "keyUp" => bgi_input::key_up(vk),
                    _ => bgi_input::key_tap(vk, 25),
                }
                Ok(Value::Null)
            }
            "click" => {
                if args.len() >= 2 && !args[0].is_null() && !args[1].is_null() {
                    self.click_client(
                        Self::arg_i64(&args, 0)? as i32,
                        Self::arg_i64(&args, 1)? as i32,
                    )?;
                } else {
                    bgi_input::mouse_left_click();
                }
                Ok(Value::Null)
            }
            "leftButtonClick" => {
                bgi_input::mouse_left_click();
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
            "rightButtonClick" => {
                bgi_input::mouse_right_click();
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
            "middleButtonClick" => {
                bgi_input::mouse_middle_down();
                bgi_input::mouse_middle_up();
                Ok(Value::Null)
            }
            "moveMouseBy" => {
                bgi_input::mouse_move_rel(
                    Self::arg_i64(&args, 0)? as i32,
                    Self::arg_i64(&args, 1)? as i32,
                );
                Ok(Value::Null)
            }
            "moveMouseTo" => {
                let runtime = self.runtime()?;
                bgi_input::mouse_move_to_client(
                    runtime.hwnd,
                    Self::arg_i64(&args, 0)? as i32,
                    Self::arg_i64(&args, 1)? as i32,
                );
                Ok(Value::Null)
            }
            "verticalScroll" => {
                bgi_input::mouse_wheel(Self::arg_i64(&args, 0)? as i32);
                Ok(Value::Null)
            }
            "inputText" => {
                let text = Self::arg_str(&args, 0)?;
                bgi_input::input_text(&text)
                    .map_err(|e| HostError::Runtime("inputText".into(), e))?;
                Ok(Value::Null)
            }
            "setGameMetrics" => {
                let runtime = self.runtime()?;
                let mut metrics = runtime.metrics.lock().unwrap();
                if args.len() >= 2 {
                    metrics.width = Self::arg_u64(&args, 0)?.clamp(1, 16384) as u32;
                    metrics.height = Self::arg_u64(&args, 1)?.clamp(1, 16384) as u32;
                    metrics.dpi = args.get(2).and_then(value_f64).unwrap_or(1.0);
                } else if let Some(value) = args.first() {
                    metrics.width =
                        value.get("width").and_then(Value::as_u64).unwrap_or(1920) as u32;
                    metrics.height =
                        value.get("height").and_then(Value::as_u64).unwrap_or(1080) as u32;
                    metrics.dpi = value.get("dpi").and_then(value_f64).unwrap_or(1.0);
                }
                Ok(Value::Null)
            }
            "getGameMetrics" => {
                if let Some(rt) = &self.runtime {
                    let metrics = *rt.metrics.lock().unwrap();
                    Ok(json!({"width": metrics.width, "height": metrics.height, "dpi": metrics.dpi}))
                } else {
                    Ok(json!({"width": 1920, "height": 1080, "dpi": 1.0}))
                }
            }
            "getAvatars" => {
                let names = self.runtime()?.avatar_names(self.cancel.clone())?;
                Ok(serde_json::to_value(names).unwrap_or_else(|_| json!([])))
            }
            "file.readTextSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                Ok(Value::String(text))
            }
            "file.writeTextSync" => {
                write_text(
                    self.resolve_path(&Self::arg_str(&args, 0)?)?,
                    Self::arg_str(&args, 1)?,
                )?;
                Ok(Value::Bool(true))
            }
            "file.readPathSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                if !path.is_dir() {
                    return Ok(Value::Array(Vec::new()));
                }
                let mut files: Vec<String> = Vec::new();
                let mut dirs: Vec<String> = Vec::new();
                for entry in std::fs::read_dir(&path).map_err(|e| HostError::Io(e.to_string()))? {
                    let entry = entry.map_err(|e| HostError::Io(e.to_string()))?;
                    let full = entry.path();
                    let relative = full
                        .strip_prefix(&self.project_dir)
                        .map_err(|_| HostError::Io(format!("目录项越界: {}", full.display())))?;
                    // C# LimitedFile.ReadPathSync 用 Path.GetRelativePath（Windows 下反斜杠分隔）
                    // 且先文件后目录；脚本按反斜杠比较路径、split('\\') 取文件名，保持一致。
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
            "file.isFolder" | "file.isFile" | "file.isExists" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let exists = path.exists();
                let matched = match name.as_str() {
                    "file.isFolder" => exists && path.is_dir(),
                    "file.isFile" => exists && path.is_file(),
                    _ => exists,
                };
                Ok(Value::Bool(matched))
            }
            "file.createDirectory" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                std::fs::create_dir_all(&path).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.deletePathSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                }
                .map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.renamePathSync" => {
                let from = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let to = self.resolve_path(&Self::arg_str(&args, 1)?)?;
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| HostError::Io(e.to_string()))?;
                }
                std::fs::rename(from, to).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.readImageMatSync"
            | "file.readImageMatWithResizeSync"
            | "file.readImageWithResizeSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                // cv::imread 在 Windows 上按 ANSI 代码页解释路径，脚本 assets 里的中文
                // 文件名（如 拾取滚轮.png）会被读成乱码而找不到；C# 版用 File.OpenRead
                // 读字节再 Mat.FromStream 绕开，这里同样自己读字节后 imdecode。
                let bytes = std::fs::read(&path)
                    .map_err(|e| HostError::Io(format!("无法读取图片 {}: {e}", path.display())))?;
                let mut mat = imgcodecs::imdecode(
                    &opencv::core::Vector::<u8>::from_slice(&bytes),
                    imgcodecs::IMREAD_COLOR,
                )
                .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?;
                if mat.empty() {
                    return Err(HostError::Io(format!("无法读取图片: {}", path.display())));
                }
                if name != "file.readImageMatSync" {
                    let width = Self::arg_i64(&args, 1)?.clamp(1, 16384) as i32;
                    let height = Self::arg_i64(&args, 2)?.clamp(1, 16384) as i32;
                    let mut resized = Mat::default();
                    imgproc::resize(
                        &mat,
                        &mut resized,
                        Size::new(width, height),
                        0.0,
                        0.0,
                        imgproc::INTER_AREA,
                    )
                    .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?;
                    mat = resized;
                }
                Ok(self.alloc_mat("Mat", mat))
            }
            "file.writeImageSync" => {
                let path = self.resolve_path(&Self::arg_str(&args, 0)?)?;
                let mat = self.clone_mat(Self::arg(&args, 1)?)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| HostError::Io(e.to_string()))?;
                }
                // 与 readImageMatSync 对称：imwrite 同样按 ANSI 代码页解释路径，
                // 先编码到内存缓冲，再用 std::fs（走 CreateFileW，支持中文路径）写盘。
                let ext = path
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_else(|| ".png".to_string());
                let mut buf = opencv::core::Vector::<u8>::new();
                if !imgcodecs::imencode_def(&ext, &mat, &mut buf)
                    .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?
                {
                    return Err(HostError::Runtime(
                        "Mat".into(),
                        format!("图片编码失败: {}", path.display()),
                    ));
                }
                std::fs::write(&path, buf.as_slice())
                    .map_err(|e| HostError::Io(format!("无法写入图片 {}: {e}", path.display())))?;
                Ok(Value::Bool(true))
            }
            "captureGameRegion" => {
                let mat = self.runtime()?.capture_mat(&self.cancel)?;
                Ok(self.alloc_mat("ImageRegion", mat))
            }
            "recognitionObject.templateMatch"
            | "recognitionObject.ocr"
            | "recognitionObject.ocrMatch" => self.create_recognition(&name, &args),
            "genshin.getPositionFromMap" | "genshin.getPositionFromMapWithMatchingMethod" => {
                let position = self.minimap()?;
                Ok(json!({"x": position.game_x, "y": position.game_y}))
            }
            "genshin.getCameraOrientation" => Ok(json!(self.minimap()?.camera_angle)),
            "genshin.getPositionFromBigMap" => {
                let (projection, _) = self.bigmap()?;
                Ok(json!({
                    "x": (projection.game_tl_x + projection.game_br_x) as f64 / 2.0,
                    "y": (projection.game_tl_y + projection.game_br_y) as f64 / 2.0,
                }))
            }
            "genshin.getBigMapZoomLevel" => {
                let (projection, _) = self.bigmap()?;
                Ok(json!(bgi_pathing::planner::estimate_bigmap_zoom_level(
                    &projection
                )))
            }
            "dispatcher.getLinkedCancellationToken" => Ok(json!({
                "isCancellationRequested": self.cancel.load(Ordering::Acquire)
            })),
            "dispatcher.addTimer" | "dispatcher.addTrigger" => {
                let timer = args.first().ok_or_else(|| {
                    HostError::InvalidArgs("timer".into(), "缺少 RealtimeTimer/Trigger".into())
                })?;
                let timer_name = timer
                    .get("name")
                    .or_else(|| timer.get("Name"))
                    .and_then(Value::as_str)
                    .or_else(|| timer.as_str())
                    .unwrap_or("")
                    .to_string();
                if !matches!(
                    timer_name.as_str(),
                    "AutoPick" | "AutoSkip" | "AutoEat" | "AutoFishing"
                ) {
                    return Err(HostError::InvalidArgs(
                        "timer".into(),
                        format!("不支持的 RealtimeTimer: {timer_name}"),
                    ));
                }
                let options = timer
                    .get("config")
                    .or_else(|| timer.get("Config"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut timers = self.timers.lock().unwrap();
                if name == "dispatcher.addTimer" {
                    timers.clear();
                }
                let lease = self
                    .runtime()?
                    .trigger_leases
                    .lease(&timer_name, options)
                    .map_err(|e| HostError::Runtime("dispatcher".into(), e.to_string()))?;
                timers.push(lease);
                Ok(Value::Null)
            }
            "dispatcher.clearAllTriggers" => {
                self.timers.lock().unwrap().clear();
                Ok(Value::Null)
            }
            "region.find" | "region.findMulti" => {
                let source = Self::arg(&args, 0)?;
                let recognition = Self::arg(&args, 1)?;
                self.find(source, recognition, name == "region.findMulti")
            }
            "region.isExist" | "region.isEmpty" => {
                let region = self.clone_region(Self::arg(&args, 0)?)?;
                Ok(Value::Bool(if name == "region.isExist" {
                    region.exists
                } else {
                    !region.exists
                }))
            }
            "region.click" => {
                let region = self.clone_region(Self::arg(&args, 0)?)?;
                if !region.exists {
                    return Ok(Value::Bool(false));
                }
                self.click_client(
                    (region.x + region.width / 2.0).round() as i32,
                    (region.y + region.height / 2.0).round() as i32,
                )?;
                Ok(Value::Bool(true))
            }
            "region.ocr" => {
                let source_id = Self::handle_id(Self::arg(&args, 0)?)?;
                let guard = self.handles.lock().unwrap();
                let source = match guard.get(&source_id).map(|entry| &entry.value) {
                    Some(ResourceValue::Mat(mat)) => mat,
                    _ => {
                        return Err(HostError::InvalidArgs(
                            "handle".into(),
                            "句柄不是图像区域或 Mat".into(),
                        ));
                    }
                };
                let result = self
                    .runtime()?
                    .cv_ocr
                    .lock()
                    .unwrap()
                    .ocr_script_mat(source, None)
                    .map_err(|e| HostError::Runtime("OCR".into(), e))?;
                drop(guard);
                Ok(Value::String(result.text))
            }
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }

    fn async_call(&self, method: &str, args: Vec<HostValue>) -> HostFuture {
        let name = canonical_method(method);
        let method_owned = method.to_string();
        let cancel = self.cancel.clone();
        let project_dir = self.project_dir.clone();
        let runtime = self.runtime.clone();
        let log_pub = self.log_pub.clone();
        let next_task_id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        let notification_cfg = self.notification_cfg.lock().unwrap().clone();
        let allowed_urls = self.http_allowed_urls.clone();
        Box::pin(async move {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            match name.as_str() {
                "sleep" => {
                    let ms = Self::arg_u64(args.as_slice(), 0)?;
                    let started = tokio::time::Instant::now();
                    let total = Duration::from_millis(ms);
                    // C# TaskControl.Sleep/Delay 边界的"当前焦点不是原神"检查：
                    // 失焦时软暂停等用户切回（或按配置自动激活），不把输入打进别的窗口。
                    if let Some(runtime) = runtime.as_ref() {
                        Self::ensure_game_focus(runtime, &log_pub, &cancel).await?;
                    }
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            return Err(HostError::Cancelled);
                        }
                        let remaining = total.saturating_sub(started.elapsed());
                        if remaining.is_zero() {
                            return Ok(Value::Null);
                        }
                        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
                    }
                }
                "file.readText" => {
                    let path = resolve_under(&project_dir, &Self::arg_str(args.as_slice(), 0)?)?;
                    let text = tokio::fs::read_to_string(&path)
                        .await
                        .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                    Ok(Value::String(text))
                }
                "file.writeText" => {
                    let path = resolve_under(&project_dir, &Self::arg_str(args.as_slice(), 0)?)?;
                    let text = Self::arg_str(args.as_slice(), 1)?;
                    if let Some(parent) = path.parent() {
                        tokio::fs::create_dir_all(parent)
                            .await
                            .map_err(|e| HostError::Io(e.to_string()))?;
                    }
                    tokio::fs::write(&path, text)
                        .await
                        .map_err(|e| HostError::Io(format!("写入失败 {}: {e}", path.display())))?;
                    Ok(Value::Bool(true))
                }
                "genshin.uid" => {
                    let runtime = required_runtime(runtime)?;
                    let uid = run_blocking(move || Self::read_uid(runtime, cancel)).await?;
                    Ok(json!(uid))
                }
                "genshin.setBigMapZoomLevel" => {
                    let level = Self::arg_f64(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::set_big_map_zoom_level(runtime, cancel, level))
                        .await?;
                    Ok(Value::Null)
                }
                "genshin.clickMapPoint" => {
                    let x = Self::arg_f64(args.as_slice(), 0)?;
                    let y = Self::arg_f64(args.as_slice(), 1)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::click_map_point(runtime, cancel, x, y)).await?;
                    Ok(Value::Null)
                }
                "genshin.claimEncounterPointsRewards" => {
                    log_pub.emit(
                        LogLevel::Info,
                        "Script",
                        "genshin.claimEncounterPointsRewards: 当前版本跳过历练点领奖并继续",
                    );
                    Ok(Value::Null)
                }
                "genshin.returnMainUi" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::return_main_ui(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.tpToStatueOfTheSeven" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::tp_to_statue(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.tp" => {
                    let x = Self::arg_f64(args.as_slice(), 0)?;
                    let y = Self::arg_f64(args.as_slice(), 1)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        let mut host = runtime.pathing_host(next_task_id, cancel);
                        let result = TpTask::teleport(&mut host, x, y);
                        bgi_input::release_all_keys();
                        result.map_err(|e| HostError::Runtime("genshin.tp".into(), e))
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "genshin.switchParty" => {
                    let party = Self::arg_str(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    let switched =
                        run_blocking(move || Self::switch_party(runtime, cancel, party)).await?;
                    Ok(Value::Bool(switched))
                }
                "genshin.relogin" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::relogin(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.wonderlandCycle" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::wonderland_cycle(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.switchCharacter" => {
                    let index = Self::arg_u64(args.as_slice(), 0)?;
                    if !(1..=4).contains(&index) {
                        return Err(HostError::InvalidArgs(
                            "index".into(),
                            "角色序号必须为 1..4".into(),
                        ));
                    }
                    bgi_input::key_tap(0x30 + index as u16, 25);
                    Ok(Value::Null)
                }
                "keyMouseScript.run" => {
                    let json = Self::arg_str(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || run_key_mouse_task(runtime, cancel, json)).await?;
                    Ok(Value::Null)
                }
                "keyMouseScript.runFile" => {
                    let path = resolve_under(&project_dir, &Self::arg_str(args.as_slice(), 0)?)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        let json = std::fs::read_to_string(&path)
                            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                        run_key_mouse_task(runtime, cancel, json)
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "dispatcher.runAutoFightTask" => {
                    let param = args.first().cloned().unwrap_or(Value::Null);
                    let strategy = param
                        .get("strategyPath")
                        .or_else(|| param.get("StrategyPath"))
                        .or_else(|| param.get("CombatStrategyPath"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let timeout_secs = param
                        .get("timeout")
                        .or_else(|| param.get("Timeout"))
                        .and_then(Value::as_u64)
                        .unwrap_or(120);
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        bgi_input::focus_window(runtime.hwnd);
                        let mut host = runtime.pathing_host(next_task_id, cancel);
                        let res = crate::fight_host::run_standalone_fight(
                            &mut host,
                            &strategy,
                            timeout_secs,
                        )
                        .map_err(|e| HostError::Runtime("dispatcher.runAutoFightTask".into(), e));
                        bgi_input::release_all_keys();
                        res
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "dispatcher.runCombatScript" => {
                    let script = Self::arg_str(args.as_slice(), 0)?;
                    let avatar = args
                        .get(1)
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string);
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        run_combat_task(runtime, cancel, next_task_id, script, avatar)
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "dispatcher.runTask" => {
                    if args.is_empty() || args[0].is_null() {
                        // C# 无参 Dispatcher.RunTask() 为兼容空操作
                        return Ok(Value::Null);
                    }
                    let task_obj = &args[0];
                    let task_name = task_obj
                        .get("name")
                        .or_else(|| task_obj.get("Name"))
                        .and_then(Value::as_str)
                        .or_else(|| task_obj.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cfg_val = task_obj
                        .get("config")
                        .or_else(|| task_obj.get("Config"))
                        .or_else(|| args.get(1))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let runtime = required_runtime(runtime)?;
                    let log_pub_clone = log_pub.clone();
                    match task_name.as_str() {
                        "AutoDomain" => {
                            let cfg = bgi_control::AutoDomainConfig {
                                domain_name: cfg_val
                                    .get("DomainName")
                                    .or_else(|| cfg_val.get("domainName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("DomainRoundNum")
                                    .or_else(|| cfg_val.get("rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                party_name: cfg_val
                                    .get("PartyName")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                strategy: cfg_val
                                    .get("CombatStrategyPath")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                prefer_condensed: cfg_val
                                    .get("SpecifyResinUse")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                                auto_salvage: cfg_val
                                    .get("AutoArtifactSalvage")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                salvage_max_star: cfg_val
                                    .get("MaxArtifactStar")
                                    .and_then(Value::as_str)
                                    .and_then(|s| s.parse::<u8>().ok())
                                    .unwrap_or(4),
                            };
                            run_blocking(move || {
                                let assets_dir = runtime.assets_dir.clone();
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done = crate::domain_leyline::run_auto_domain(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                )
                                .map_err(|e| HostError::Runtime("SoloTask.AutoDomain".into(), e))?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoLeyLineOutcrop" => {
                            let cfg = bgi_control::AutoLeyLineConfig {
                                country: cfg_val
                                    .get("Country")
                                    .or_else(|| cfg_val.get("country"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("蒙德")
                                    .to_string(),
                                ley_line_type: cfg_val
                                    .get("LeyLineOutcropType")
                                    .or_else(|| cfg_val.get("type"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("启示之花")
                                    .to_string(),
                                count: cfg_val
                                    .get("Count")
                                    .or_else(|| cfg_val.get("count"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                strategy: cfg_val
                                    .get("StrategyName")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                timeout_secs: 120,
                                prefer_condensed: true,
                            };
                            run_blocking(move || {
                                let assets_dir = runtime.assets_dir.clone();
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done = crate::domain_leyline::run_auto_ley_line(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                )
                                .map_err(|e| {
                                    HostError::Runtime("SoloTask.AutoLeyLineOutcrop".into(), e)
                                })?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoBoss" => {
                            let cfg = bgi_control::AutoBossConfig {
                                boss_name: cfg_val
                                    .get("BossName")
                                    .or_else(|| cfg_val.get("bossName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("急冻树")
                                    .to_string(),
                                strategy: cfg_val
                                    .get("StrategyName")
                                    .or_else(|| cfg_val.get("CombatStrategyPath"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("RunCount")
                                    .or_else(|| cfg_val.get("rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                specify_run_count: cfg_val
                                    .get("SpecifyRunCount")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                                return_to_statue_after_each: cfg_val
                                    .get("ReturnToStatueAfterEachRound")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                ..Default::default()
                            };
                            run_blocking(move || {
                                let assets_dir = runtime.assets_dir.clone();
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done = crate::daily_suite::run_auto_boss(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                )
                                .map_err(|e| HostError::Runtime("SoloTask.AutoBoss".into(), e))?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoStygianOnslaught" => {
                            let cfg = bgi_control::AutoStygianConfig {
                                strategy: cfg_val
                                    .get("CombatStrategyPath")
                                    .or_else(|| cfg_val.get("strategy"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("Rounds")
                                    .or_else(|| cfg_val.get("rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                prefer_condensed: cfg_val
                                    .get("PreferCondensed")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                            };
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done =
                                    crate::daily_suite::run_auto_stygian(&mut host, &cfg).map_err(
                                        |e| HostError::Runtime("SoloTask.AutoStygian".into(), e),
                                    )?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoMusicGame" => {
                            let cfg = bgi_control::AutoMusicGameConfig::default();
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                crate::daily_suite::run_auto_music_game(&mut host, &cfg).map_err(
                                    |e| HostError::Runtime("SoloTask.AutoMusicGame".into(), e),
                                )?;
                                Ok(Value::Null)
                            })
                            .await
                        }
                        "UseRedemptionCode" => {
                            let codes_text = if let Some(s) = cfg_val.as_str() {
                                s.to_string()
                            } else if let Some(arr) = cfg_val.as_array() {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            } else {
                                cfg_val
                                    .get("Codes")
                                    .or_else(|| cfg_val.get("codes"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string()
                            };
                            let cfg = bgi_control::UseRedeemCodeConfig { codes_text };
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done =
                                    crate::daily_suite::run_use_redeem_code(&mut host, &cfg)
                                        .map_err(|e| {
                                            HostError::Runtime("SoloTask.UseRedeemCode".into(), e)
                                        })?;
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoFight" => {
                            let strategy = cfg_val
                                .get("CombatStrategyPath")
                                .or_else(|| cfg_val.get("strategy"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                crate::fight_host::run_fight_action(&mut host, strategy.as_deref())
                                    .map_err(|e| {
                                        HostError::Runtime("SoloTask.AutoFight".into(), e)
                                    })?;
                                bgi_input::release_all_keys();
                                Ok(Value::Null)
                            })
                            .await
                        }
                        "AutoArtifactSalvage" => {
                            let max_star = cfg_val
                                .get("Star")
                                .or_else(|| cfg_val.get("star"))
                                .and_then(Value::as_u64)
                                .unwrap_or(4)
                                .clamp(1, 4) as u8;
                            run_blocking(move || {
                                crate::quick_tasks::run_artifact_salvage_execute(
                                    runtime.hwnd,
                                    runtime.mode,
                                    &runtime.capturer,
                                    &runtime.pool,
                                    &runtime.cv_ocr,
                                    &cancel,
                                    max_star,
                                    &log_pub_clone,
                                )
                                .map_err(|e| {
                                    HostError::Runtime("SoloTask.AutoArtifactSalvage".into(), e)
                                })?;
                                Ok(Value::Null)
                            })
                            .await
                        }
                        "QuickSereniteaPot" => {
                            run_blocking(move || {
                                crate::quick_tasks::run_quick_serenitea_pot(
                                    runtime.hwnd,
                                    runtime.mode,
                                    &runtime.capturer,
                                    &runtime.pool,
                                    &runtime.cv_ocr,
                                    &cancel,
                                    &log_pub_clone,
                                )
                                .map_err(|e| {
                                    HostError::Runtime("SoloTask.QuickSereniteaPot".into(), e)
                                })?;
                                Ok(Value::Null)
                            })
                            .await
                        }
                        other => Err(HostError::Unimplemented(format!("SoloTask.{other}"))),
                    }
                }
                "pathingScript.run" => {
                    let text = Self::arg_str(args.as_slice(), 0)?;
                    let task: PathingTaskFile = serde_json::from_str(&text)
                        .map_err(|e| HostError::InvalidArgs("json".into(), e.to_string()))?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        Self::run_pathing(
                            runtime,
                            cancel,
                            next_task_id,
                            "JS pathingScript.run".into(),
                            task,
                        )
                    })
                    .await
                }
                "pathingScript.runFile" | "pathingScript.runFileFromUser" => {
                    let raw = Self::arg_str(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    let path = if name == "pathingScript.runFile" {
                        resolve_under(&project_dir, &raw)?
                    } else {
                        resolve_under(&runtime.pathing_dir, &raw)?
                    };
                    run_blocking(move || {
                        let (_, task) = bgi_pathing::load_path_file(&path)
                            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                        let task_name = path.display().to_string();
                        Self::run_pathing(runtime, cancel, next_task_id, task_name, task)
                    })
                    .await
                }
                "dispatcher.waitCancelled" => {
                    while !cancel.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Ok(Value::Null)
                }
                "htmlMask.receive" => {
                    let id = Self::arg_str(args.as_slice(), 0)?;
                    let timeout_ms = args.get(1).and_then(Value::as_u64).unwrap_or(0);
                    let msg = crate::html_mask_host::receive_from_html(&id, timeout_ms, &cancel).await;
                    Ok(match msg {
                        Some(s) => Value::String(s),
                        None => Value::Null,
                    })
                }
                "htmlMask.request" => {
                    let id = Self::arg_str(args.as_slice(), 0)?;
                    let url = Self::arg_str(args.as_slice(), 1)?;
                    let data = args
                        .get(2)
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                        .to_string();
                    let timeout_ms = args.get(3).and_then(Value::as_u64).unwrap_or(30_000);
                    let res = crate::html_mask_host::request_html(
                        &id,
                        &url,
                        &data,
                        timeout_ms,
                        &cancel,
                    )
                    .await
                    .map_err(|e| HostError::Runtime("htmlMask.request".into(), e))?;
                    Ok(match res {
                        Some(s) => Value::String(s),
                        None => Value::Null,
                    })
                }
                "keyMouseHook.waitKey" => {
                    const POLL_KEYS: &[(i32, &str)] = &[
                        (0xC0, "Oem3"),
                        (0x1B, "Escape"),
                        (0x0D, "Return"),
                        (0x70, "F1"),
                        (0x71, "F2"),
                        (0x72, "F3"),
                        (0x73, "F4"),
                        (0x74, "F5"),
                        (0x75, "F6"),
                        (0x76, "F7"),
                        (0x77, "F8"),
                        (0x78, "F9"),
                        (0x79, "F10"),
                        (0x7A, "F11"),
                        (0x7B, "F12"),
                    ];
                    let prev_mask = args.get(0).and_then(Value::as_u64).unwrap_or(0) as u32;
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            return Ok(Value::Null);
                        }
                        let mut cur_mask = 0u32;
                        let mut down = Vec::new();
                        let mut up = Vec::new();
                        for (idx, &(vk, name)) in POLL_KEYS.iter().enumerate() {
                            let bit = 1u32 << idx;
                            let is_down = unsafe {
                                windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk)
                            } < 0;
                            if is_down {
                                cur_mask |= bit;
                            }
                            let was_down = (prev_mask & bit) != 0;
                            if is_down && !was_down {
                                down.push(name);
                            } else if !is_down && was_down {
                                up.push(name);
                            }
                        }
                        if !down.is_empty() || !up.is_empty() {
                            return Ok(json!({
                                "mask": cur_mask,
                                "down": down,
                                "up": up,
                            }));
                        }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                }
                "http.request" => {
                    let method = Self::arg_str(args.as_slice(), 0)?;
                    let url = Self::arg_str(args.as_slice(), 1)?;
                    check_js_http_permission(&url, &notification_cfg, &allowed_urls)?;
                    let body = args.get(2).and_then(Value::as_str).map(str::to_string);
                    let headers_json = args.get(3).and_then(Value::as_str).map(str::to_string);
                    let mut headers = BTreeMap::new();
                    if let Some(raw) = headers_json.as_deref()
                        && !raw.trim().is_empty()
                    {
                        let parsed: BTreeMap<String, Value> = serde_json::from_str(raw)
                            .map_err(|_| HostError::InvalidArgs("headersJson".into(), "Headers JSON 格式错误".into()))?;
                        for (k, v) in parsed {
                            let val = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                            headers.insert(k, val);
                        }
                    }
                    let resp = tokio::task::spawn_blocking(move || {
                        crate::http_client::send_request(&method, &url, body.as_deref(), &headers, 20_000)
                    })
                    .await
                    .map_err(|e| HostError::Runtime("http".into(), e.to_string()))?
                    .map_err(|e| HostError::Runtime("http".into(), e))?;
                    Ok(json!({
                        "status_code": resp.status_code,
                        "headers": resp.headers,
                        "body": resp.body,
                    }))
                }
                _ => Err(HostError::Unimplemented(method_owned)),
            }
        })
    }

    fn drop_handle(&self, handle: HostHandle) {
        self.handles.lock().unwrap().remove(&handle.id);
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

struct WindowsActionSink<'a> {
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

fn macro_sink<'a>(
    hwnd: isize,
    camera: &'a mut dyn FnMut() -> Result<i32, String>,
) -> WindowsActionSink<'a> {
    WindowsActionSink { hwnd, camera }
}

fn macro_closures(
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

fn run_key_mouse_task(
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

fn run_combat_task(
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

fn job_sleep(cancel: &AtomicBool, ms: u64) -> Result<(), HostError> {
    crate::script_macro::sleep_cancelable(ms, cancel).map_err(|_| HostError::Cancelled)
}

fn click_actual(runtime: &ScriptHostRuntime, x: i32, y: i32) -> Result<(), HostError> {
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

fn click_logical(runtime: &ScriptHostRuntime, x: f64, y: f64) -> Result<(), HostError> {
    let (width, height) = bgi_input::window_client_size(runtime.hwnd)
        .ok_or_else(|| HostError::Runtime("input".into(), "无法读取客户区尺寸".into()))?;
    click_actual(
        runtime,
        (x * width as f64 / 1920.0).round() as i32,
        (y * height as f64 / 1080.0).round() as i32,
    )
}

fn click_result(runtime: &ScriptHostRuntime, result: &RegionResult) -> Result<(), HostError> {
    if !result.exists {
        return Err(HostError::Runtime("click".into(), "目标区域不存在".into()));
    }
    click_actual(
        runtime,
        (result.x + result.width / 2.0).round() as i32,
        (result.y + result.height / 2.0).round() as i32,
    )
}

fn asset_scale(source: &Mat) -> f64 {
    (source.cols() as f64 / 1920.0).min(source.rows() as f64 / 1080.0)
}

fn party_choose_roi(source: &Mat, scale: f64) -> Rect {
    Rect::new(
        0,
        source.rows() - (120.0 * scale) as i32,
        source.cols() / 7,
        (120.0 * scale) as i32,
    )
}

fn required_runtime(
    runtime: Option<Arc<ScriptHostRuntime>>,
) -> Result<Arc<ScriptHostRuntime>, HostError> {
    runtime.ok_or_else(|| HostError::Runtime("game".into(), "尚未选择目标游戏窗口".into()))
}

async fn run_blocking<T>(
    f: impl FnOnce() -> Result<T, HostError> + Send + 'static,
) -> Result<T, HostError>
where
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| HostError::Runtime("worker".into(), e.to_string()))?
}

fn resolve_under(root: &Path, raw: &str) -> Result<PathBuf, HostError> {
    let relative = bgi_script::safe_relative(raw)
        .ok_or_else(|| HostError::Io(format!("非法脚本路径: {raw}")))?;
    let path = root.join(relative);
    if !path.starts_with(root) {
        return Err(HostError::Io(format!("路径越界: {raw}")));
    }
    Ok(path)
}

fn write_text(path: PathBuf, text: String) -> Result<(), HostError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| HostError::Io(format!("创建目录失败: {e}")))?;
    }
    std::fs::write(&path, text).map_err(|e| HostError::Io(format!("写入失败: {e}")))
}

fn value_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_str()?.parse().ok())
}

fn value_f64(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn parse_vk(value: &Value) -> Result<u16, HostError> {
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

fn parse_roi(args: &[Value], start: usize) -> Result<Option<Rect>, HostError> {
    if let Some(obj) = args.get(start).and_then(Value::as_object) {
        let rx = obj.get("x").or_else(|| obj.get("X")).and_then(value_f64);
        let ry = obj.get("y").or_else(|| obj.get("Y")).and_then(value_f64);
        let rw = obj
            .get("width")
            .or_else(|| obj.get("Width"))
            .and_then(value_f64);
        let rh = obj
            .get("height")
            .or_else(|| obj.get("Height"))
            .and_then(value_f64);
        if let (Some(x), Some(y), Some(w), Some(h)) = (rx, ry, rw, rh) {
            if w <= 0.0 || h <= 0.0 {
                return Err(HostError::InvalidArgs(
                    "roi".into(),
                    "宽高必须大于 0".into(),
                ));
            }
            return Ok(Some(Rect::new(
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                h.round() as i32,
            )));
        }
    }
    if args.len() < start + 4 {
        return Ok(None);
    }
    let mut values = [0.0; 4];
    for (offset, value) in values.iter_mut().enumerate() {
        *value = value_f64(&args[start + offset])
            .filter(|v| v.is_finite())
            .ok_or_else(|| HostError::InvalidArgs("roi".into(), "坐标应为数值".into()))?;
    }
    if values[2] <= 0.0 || values[3] <= 0.0 {
        return Err(HostError::InvalidArgs(
            "roi".into(),
            "宽高必须大于 0".into(),
        ));
    }
    Ok(Some(Rect::new(
        values[0].round() as i32,
        values[1].round() as i32,
        values[2].round() as i32,
        values[3].round() as i32,
    )))
}

fn clamp_roi(width: i32, height: i32, roi: Option<Rect>) -> Result<Option<Rect>, HostError> {
    let Some(roi) = roi else {
        return Ok(None);
    };
    if width <= 0 || height <= 0 || roi.width <= 0 || roi.height <= 0 {
        return Err(HostError::InvalidArgs("roi".into(), "识别区域为空".into()));
    }
    let x0 = roi.x.clamp(0, width - 1);
    let y0 = roi.y.clamp(0, height - 1);
    let x1 = (roi.x as i64 + roi.width as i64).clamp(x0 as i64 + 1, width as i64) as i32;
    let y1 = (roi.y as i64 + roi.height as i64).clamp(y0 as i64 + 1, height as i64) as i32;
    Ok(Some(Rect::new(x0, y0, x1 - x0, y1 - y0)))
}

fn recognition_threshold(value: &Value) -> f64 {
    value
        .get("threshold")
        .or_else(|| value.get("Threshold"))
        .and_then(value_f64)
        .unwrap_or(0.8)
}

fn template_find_one(
    source: &Mat,
    template: &Mat,
    roi: Option<Rect>,
    recognition: &Value,
) -> Result<RegionResult, HostError> {
    let threshold = recognition_threshold(recognition);
    let rect = roi.unwrap_or(Rect::new(0, 0, source.cols(), source.rows()));
    if template.cols() <= 0
        || template.rows() <= 0
        || template.cols() > rect.width
        || template.rows() > rect.height
    {
        return Ok(RegionResult::empty());
    }
    let search = Mat::roi(source, rect).map_err(cv_runtime)?;
    let (point, score) = match_template_subpix(&search, template, imgproc::TM_CCOEFF_NORMED, None)
        .map_err(|e| HostError::Runtime("TemplateMatch".into(), e.to_string()))?;
    let exists = score.is_finite() && score >= threshold;
    Ok(RegionResult {
        x: rect.x as f64 + point.x as f64,
        y: rect.y as f64 + point.y as f64,
        width: template.cols() as f64,
        height: template.rows() as f64,
        score,
        text: String::new(),
        exists,
    })
}

fn template_find_multi(
    source: &Mat,
    template: &Mat,
    roi: Option<Rect>,
    recognition: &Value,
) -> Result<Vec<RegionResult>, HostError> {
    let threshold = recognition_threshold(recognition);
    let rect = roi.unwrap_or(Rect::new(0, 0, source.cols(), source.rows()));
    if template.cols() <= 0
        || template.rows() <= 0
        || template.cols() > rect.width
        || template.rows() > rect.height
    {
        return Ok(Vec::new());
    }
    let search = Mat::roi(source, rect).map_err(cv_runtime)?;
    let mut scores = Mat::default();
    imgproc::match_template(
        &search,
        template,
        &mut scores,
        imgproc::TM_CCOEFF_NORMED,
        &no_array(),
    )
    .map_err(cv_runtime)?;
    let max_matches = recognition
        .get("maxMatchCount")
        .or_else(|| recognition.get("MaxMatchCount"))
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let mut results = Vec::new();
    for _ in 0..1000 {
        let mut min_value = 0.0;
        let mut max_value = 0.0;
        let mut min_location = Point::default();
        let mut max_location = Point::default();
        min_max_loc(
            &scores,
            Some(&mut min_value),
            Some(&mut max_value),
            Some(&mut min_location),
            Some(&mut max_location),
            &no_array(),
        )
        .map_err(cv_runtime)?;
        if !max_value.is_finite() || max_value < threshold {
            break;
        }
        results.push(RegionResult {
            x: (rect.x + max_location.x) as f64,
            y: (rect.y + max_location.y) as f64,
            width: template.cols() as f64,
            height: template.rows() as f64,
            score: max_value,
            text: String::new(),
            exists: true,
        });
        if max_matches >= 0 && results.len() >= max_matches as usize {
            break;
        }
        let suppress = Rect::new(
            max_location.x,
            max_location.y,
            template.cols().min(scores.cols() - max_location.x),
            template.rows().min(scores.rows() - max_location.y),
        );
        if suppress.width <= 0 || suppress.height <= 0 {
            break;
        }
        imgproc::rectangle(
            &mut scores,
            suppress,
            Scalar::all(-1.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .map_err(cv_runtime)?;
    }
    Ok(results)
}

fn cv_runtime(error: opencv::Error) -> HostError {
    HostError::Runtime("OpenCV".into(), error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_control::create_control_bus;

    fn kernel(dir: &Path) -> (CoreHostKernel, Arc<AtomicBool>) {
        let (_, _, endpoint) = create_control_bus(bgi_control::UiSnapshot::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let k = CoreHostKernel::new(endpoint.log_publisher(), dir.to_path_buf(), cancel.clone());
        (k, cancel)
    }

    #[test]
    fn file_paths_are_confined_to_project_dir() {
        let dir = std::env::temp_dir().join(format!("bgi-script-host-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (k, _) = kernel(&dir);
        assert!(k.resolve_path("C:/Windows/win.ini").is_err());
        assert!(k.resolve_path("../../evil.txt").is_err());
        assert!(k.resolve_path("records/a.txt").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_path_returns_root_relative_child_paths() {
        let dir = std::env::temp_dir().join(format!("bgi-script-read-path-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("targets/nested")).unwrap();
        std::fs::write(dir.join("targets/a.png"), b"x").unwrap();
        let (k, _) = kernel(&dir);
        let result = k
            .sync_call("file.readPathSync", vec![json!("targets")])
            .unwrap();
        let paths: Vec<&str> = result
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        // 对齐 C# LimitedFile.ReadPathSync：返回根目录相对的反斜杠路径。
        assert!(paths.contains(&"targets\\a.png"), "{paths:?}");
        assert!(paths.contains(&"targets\\nested"), "{paths:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unimplemented_methods_report_clear_errors() {
        let dir = std::env::temp_dir();
        let (k, _) = kernel(&dir);
        let err = k.sync_call("genshin.nonExistentApi", vec![]).unwrap_err();
        assert!(matches!(err, HostError::Unimplemented(_)), "{err:?}");
    }

    #[test]
    fn parses_csharp_script_key_names() {
        assert_eq!(parse_vk(&json!("F2")).unwrap(), 0x71);
        assert_eq!(parse_vk(&json!("VK_ESCAPE")).unwrap(), 0x1B);
        assert_eq!(parse_vk(&json!("Escape")).unwrap(), 0x1B);
        assert_eq!(parse_vk(&json!("B")).unwrap(), 0x42);
        assert_eq!(parse_vk(&json!(0x59)).unwrap(), 0x59);
        assert!(parse_vk(&json!("not-a-key")).is_err());
    }

    #[test]
    fn template_matching_finds_expected_regions() {
        let mut source =
            Mat::new_rows_cols_with_default(100, 120, opencv::core::CV_8UC3, Scalar::all(0.0))
                .unwrap();
        for rect in [Rect::new(20, 30, 10, 12), Rect::new(70, 50, 10, 12)] {
            imgproc::rectangle(
                &mut source,
                rect,
                Scalar::all(255.0),
                -1,
                imgproc::LINE_8,
                0,
            )
            .unwrap();
            imgproc::rectangle(
                &mut source,
                Rect::new(rect.x + 2, rect.y + 2, rect.width - 4, rect.height - 4),
                Scalar::all(0.0),
                -1,
                imgproc::LINE_8,
                0,
            )
            .unwrap();
        }
        let template = Mat::roi(&source, Rect::new(20, 30, 10, 12))
            .unwrap()
            .try_clone()
            .unwrap();
        let recognition = json!({"threshold": 0.9});
        let one = template_find_one(&source, &template, None, &recognition).unwrap();
        assert!(one.exists, "{one:?}");
        assert!((one.x - 20.0).abs() <= 1.0, "{one:?}");
        assert!((one.y - 30.0).abs() <= 1.0, "{one:?}");
        let many = template_find_multi(&source, &template, None, &recognition).unwrap();
        assert_eq!(many.len(), 2, "{many:?}");
        assert!(
            many.iter()
                .any(|r| (r.x - 70.0).abs() <= 1.0 && (r.y - 50.0).abs() <= 1.0)
        );
    }

    #[test]
    fn notification_without_title_is_still_accepted() {
        let dir = std::env::temp_dir();
        let (k, _) = kernel(&dir);
        let result = k.sync_call("notification.send", vec![json!("hello"), Value::Null]);
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn sleep_can_be_cancelled() {
        let (k, cancel) = kernel(&std::env::temp_dir());
        cancel.store(true, Ordering::Release);
        let result = k.async_call("sleep", vec![json!(5000)]).await;
        assert!(matches!(result, Err(HostError::Cancelled)), "{result:?}");
    }

    #[tokio::test]
    async fn async_file_read_write_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("bgi-script-async-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (k, _) = kernel(&dir);
        let written = k
            .async_call("file.writeText", vec![json!("data/a.txt"), json!("hello")])
            .await
            .unwrap();
        assert_eq!(written, Value::Bool(true));
        let text = k
            .async_call("file.readText", vec![json!("data/a.txt")])
            .await
            .unwrap();
        assert_eq!(text, Value::String("hello".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
