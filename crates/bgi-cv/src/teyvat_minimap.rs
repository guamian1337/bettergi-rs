use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use opencv::core::{self, CV_32F, Mat, MatTraitConst, MatTraitConstManual, MatTraitManual, Rect, Scalar, Size};
use opencv::imgcodecs::{IMREAD_COLOR, IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_LINEAR, THRESH_BINARY};
#[cfg(test)]
use opencv::imgproc::INTER_CUBIC;
use serde::{Deserialize, Serialize};

use crate::CvError;
use crate::matchers::{FastZnccMatcher, PreparedZnccTemplate};
use crate::math_loc::fast_features::{
    BinaryFeatureIndex, BinaryMatchScratch, FULL_ANGLE_TOL_U8, extract_fast_features,
};
use crate::math_loc::fft2d::{CachedMapZncc, CachedZnccScratch, fourier_mellin_similarity};
use crate::math_loc::similarity::{
    IciaConfig, IciaScratch, IciaSource, PreparedIciaTemplate, fit_similarity_ransac,
    refine_similarity_icia,
};
use crate::math_loc::zncc_kernel::{
    DirectSourceChannels, DirectZnccScratch, PackedZnccTemplate, direct_masked_zncc_window,
};
use crate::math_loc::{MiniMapPoseOutput, Similarity2D, wrap_angle_deg_signed};
use crate::orientation::{MiniMapPreprocessor, compute_character_orientation_f32_view};
use crate::sparse_tile::{SparseTileGrayMap, TileCache};

const PYR_ROUGH_SIZE: i32 = 26;
const ROUGH_SIZE: i32 = 52;
const EXACT_SIZE: i32 = 130;
const ROUGH_ZOOM: f32 = 5.0;
const EXACT_ZOOM: f32 = 2.0;
const ROUGH_SEARCH_RADIUS: f32 = 50.0;
const EXACT_SEARCH_RADIUS: i32 = 10;
const EXACT_TRACK_RADIUS: i32 = 5;
const EXACT_FAST_TRACK_RADIUS: i32 = 8;
const FAST_TRACK_ZNCC_THRESH: f64 = 0.78;
/// 追踪快路径下免 ICIA 阈值：当正北 ZNCC >= 0.84 时直接采用亚像素直接窗口峰值，跳过 ICIA 与渐变构建。
const FAST_TRACK_SKIP_ICIA_THRESH: f64 = 0.84;
const SPATIAL_CELL_SIZE: f32 = 1024.0;
/// 精匹配（全色锐化逐通道独立掩膜 ZNCC）相关系数门限（`rank = 0 / 1 / 2`）。
/// 实测分布：正常地形 0.88~0.95，强红雾/单通道饱和 0.80~0.91，全图最高误匹配 <= 0.48。
const CONFIDENCE_THRESHOLDS: [f64; 3] = [0.76, 0.68, 0.60];
/// 双证据 `0.5x` 灰度兜底所需的 Brovey 彩色分最低底线：彩色明显不匹配时直接拒绝灰度兜底。
const DUAL_GRAY_COLOR_FLOOR: f64 = 0.45;
/// 双证据 `0.5x` 灰度兜底允许的最大空间峰偏移（`0.5x` ROI 像素距离）。
const DUAL_GRAY_MAX_LOC_DIFF_PX: f32 = 2.5;
/// 双证据 `0.5x` 灰度兜底有效分封顶上限：严格低于 `CONFIDENCE_THRESHOLDS[0]`（`0.76`），
/// 既绝不触发 Tier 0 早停，也绝不反超已达到 `>= 0.76` 的纯彩色命中。
const DUAL_GRAY_SCORE_CAP: f64 = CONFIDENCE_THRESHOLDS[0] - 1e-3;
/// 双证据 `0.5x` 灰度模板掩膜内最低标准差：防止极低对比度灰度图被 ZNCC 放大量化噪声。
const DUAL_GRAY_MIN_STDDEV: f64 = 4.0;
/// `0.1x`（`26×26`）金字塔掩膜二值化门限（`INTER_AREA` 下约 `74.5%` 有效占比即保留），
/// 防止 `6×6` 严格全白 min-pooling（`254.0`）在掩膜内收与图标遮罩后过度侵蚀。
const PYR_MASK_THRESHOLD: f64 = 190.0;
/// 粗匹配（逐通道独立 ZNCC）触发早停精排的门限。
const ROUGH_EARLY_EXACT_SCORE: f64 = 0.68;
/// 粗匹配（逐通道独立 ZNCC）入围精排候选的最低相关系数。
const ROUGH_MIN_SCORE: f64 = 0.50;

type ScoredWorldPosition = ((f32, f32), f64);

#[derive(Debug, Clone, Copy)]
struct ExactPoseResult {
    world: (f32, f32),
    confidence: f64,
    map_scale: f32,
    map_rotation_deg: f32,
}

#[derive(Default)]
struct ExactMatchScratch {
    pan_bufs: [Vec<f32>; 3],
    x_interp: Vec<(usize, usize, f32)>,
    direct_scratch: DirectZnccScratch,
    icia_scratch: IciaScratch,
}

#[derive(Default)]
struct RoughScanWorkerScratch {
    direct_scratch: DirectZnccScratch,
    cached_scratch: CachedZnccScratch,
    roi_u8: Vec<u8>,
}

/// OpenCV 全局线程数协调器：避免并行扫描期间多层线程超订。
struct OpenCvThreadCoordinator {
    active_parallel_scans: usize,
    saved_num_threads: i32,
}

static OPENCV_THREAD_COORD: OnceLock<Mutex<OpenCvThreadCoordinator>> = OnceLock::new();

/// RAII 守卫：在多线程并行扫描作用域内将 OpenCV 内部线程数临时设为 1，
/// 最后一个并发守卫退出时恢复进入前的线程数。
struct OpenCvSingleThreadGuard {
    engaged: bool,
}

impl OpenCvSingleThreadGuard {
    fn enter(workers: usize) -> Self {
        if workers <= 1 {
            return Self { engaged: false };
        }
        let mutex = OPENCV_THREAD_COORD.get_or_init(|| {
            Mutex::new(OpenCvThreadCoordinator {
                active_parallel_scans: 0,
                saved_num_threads: -1,
            })
        });
        if let Ok(mut g) = mutex.lock() {
            if g.active_parallel_scans == 0 {
                g.saved_num_threads = opencv::core::get_num_threads().unwrap_or(-1);
                let _ = opencv::core::set_num_threads(1);
            }
            g.active_parallel_scans += 1;
            Self { engaged: true }
        } else {
            Self { engaged: false }
        }
    }
}

impl Drop for OpenCvSingleThreadGuard {
    fn drop(&mut self) {
        if !self.engaged {
            return;
        }
        if let Some(mutex) = OPENCV_THREAD_COORD.get()
            && let Ok(mut g) = mutex.lock()
        {
            g.active_parallel_scans = g.active_parallel_scans.saturating_sub(1);
            if g.active_parallel_scans == 0 && g.saved_num_threads >= 0 {
                let _ = opencv::core::set_num_threads(g.saved_num_threads);
            }
        }
    }
}

type ScopedTrampoline = unsafe fn(*const (), usize);

struct PoolSharedState {
    generation: u64,
    shutdown: bool,
    active_bg: usize,
    remaining: usize,
    job: Option<(ScopedTrampoline, usize)>,
    panic_payload: Option<Box<dyn std::any::Any + Send>>,
}

struct PoolInner {
    state: Mutex<PoolSharedState>,
    work_cv: Condvar,
    done_cv: Condvar,
}

/// 轻量级持久化作用域线程池：避免每次全局扫描反复创建/销毁 OS 线程。
///
/// 后台线程数按需惰性创建（调用线程固定承担 `worker_id = 0`），
/// 并在 `Drop` 或缩容时主动发出关闭信号并 `join` 全部线程，杜绝线程泄漏。
struct ScanWorkerPool {
    max_workers: usize,
    inner: Arc<PoolInner>,
    threads: Vec<JoinHandle<()>>,
}

impl ScanWorkerPool {
    fn new(max_workers: usize) -> Self {
        Self {
            max_workers: max_workers.max(1),
            inner: Arc::new(PoolInner {
                state: Mutex::new(PoolSharedState {
                    generation: 0,
                    shutdown: false,
                    active_bg: 0,
                    remaining: 0,
                    job: None,
                    panic_payload: None,
                }),
                work_cv: Condvar::new(),
                done_cv: Condvar::new(),
            }),
            threads: Vec::new(),
        }
    }

    fn set_max_workers(&mut self, max_workers: usize) {
        let clamped = max_workers.max(1);
        self.max_workers = clamped;
        if self.threads.len() > clamped.saturating_sub(1) {
            self.shutdown_threads();
        }
    }

    fn shutdown_threads(&mut self) {
        if self.threads.is_empty() {
            return;
        }
        {
            let mut st = match self.inner.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            st.shutdown = true;
            st.generation = st.generation.wrapping_add(1);
            self.inner.work_cv.notify_all();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        let mut st = match self.inner.state.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        st.shutdown = false;
        st.active_bg = 0;
        st.remaining = 0;
        st.job = None;
        st.panic_payload = None;
    }

    fn ensure_threads(&mut self, needed_bg: usize) {
        if self.threads.len() >= needed_bg {
            return;
        }
        let start_gen = match self.inner.state.lock() {
            Ok(g) => g.generation,
            Err(e) => e.into_inner().generation,
        };
        for wid in (self.threads.len() + 1)..=needed_bg {
            let inner = Arc::clone(&self.inner);
            let handle = std::thread::Builder::new()
                .name(format!("bgi-map-scan-{wid}"))
                .spawn(move || {
                    let mut local_gen = start_gen;
                    loop {
                        let job_opt = {
                            let mut st = match inner.state.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            while st.generation == local_gen && !st.shutdown {
                                st = match inner.work_cv.wait(st) {
                                    Ok(g) => g,
                                    Err(e) => e.into_inner(),
                                };
                            }
                            if st.shutdown {
                                return;
                            }
                            local_gen = st.generation;
                            if wid <= st.active_bg {
                                st.job
                            } else {
                                None
                            }
                        };

                        if let Some((trampoline, ptr_addr)) = job_opt {
                            let res = catch_unwind(AssertUnwindSafe(|| unsafe {
                                trampoline(ptr_addr as *const (), wid);
                            }));
                            let mut st = match inner.state.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            if let Err(payload) = res
                                && st.panic_payload.is_none()
                            {
                                st.panic_payload = Some(payload);
                            }
                            st.remaining = st.remaining.saturating_sub(1);
                            if st.remaining == 0 {
                                st.job = None;
                                inner.done_cv.notify_all();
                            }
                        }
                    }
                })
                .expect("failed to spawn map scan worker thread");
            self.threads.push(handle);
        }
    }

    /// 在 `workers` 个工作线程上同步执行 `f(worker_id)`（`worker_id ∈ 0..workers`，调用线程运行 `0`）。
    ///
    /// 安全性：通过 `WaitGuard` 保证即便调用线程或后台线程发生 panic，也会在借用帧退出前等待所有
    /// 后台线程完成执行，因此栈上引用 `&f` 在整个任务生命周期内严格有效。
    fn execute<F: Fn(usize) + Sync>(&mut self, workers: usize, f: F) {
        let effective = workers.clamp(1, self.max_workers.max(1));
        if effective <= 1 {
            f(0);
            return;
        }
        let bg = effective - 1;
        self.ensure_threads(bg);

        unsafe fn trampoline<F: Fn(usize) + Sync>(ptr: *const (), wid: usize) {
            let f_ref = unsafe { &*(ptr as *const F) };
            f_ref(wid);
        }

        struct WaitGuard<'a> {
            inner: &'a PoolInner,
        }
        impl Drop for WaitGuard<'_> {
            fn drop(&mut self) {
                let mut st = match self.inner.state.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                while st.remaining > 0 {
                    st = match self.inner.done_cv.wait(st) {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                }
                st.job = None;
                st.active_bg = 0;
            }
        }

        let ptr_addr = (&f as *const F) as usize;
        {
            let mut st = match self.inner.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            st.job = Some((trampoline::<F>, ptr_addr));
            st.active_bg = bg;
            st.remaining = bg;
            st.panic_payload = None;
            st.generation = st.generation.wrapping_add(1);
            self.inner.work_cv.notify_all();
        }

        let caller_res = {
            let _wait_guard = WaitGuard { inner: &self.inner };
            catch_unwind(AssertUnwindSafe(|| f(0)))
        };

        let worker_panic = {
            let mut st = match self.inner.state.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            st.panic_payload.take()
        };

        if let Err(payload) = caller_res {
            resume_unwind(payload);
        }
        if let Some(payload) = worker_panic {
            resume_unwind(payload);
        }
    }
}

impl Drop for ScanWorkerPool {
    fn drop(&mut self) {
        self.shutdown_threads();
    }
}

struct LazyPackedGrayTemplate {
    mini_exact_gray_u8: Vec<u8>,
    mask_exact_u8: Vec<u8>,
    width: usize,
    height: usize,
    /// `None` 表示尚未尝试构建；`Some(None)` 表示已检查但掩膜内灰度标准差不足。
    built: Option<Option<PackedZnccTemplate>>,
}

impl LazyPackedGrayTemplate {
    fn from_bgr_u8(bgr_u8: &[u8], mask_u8: &[u8], width: usize, height: usize) -> Self {
        let n = width * height;
        let mut mini_exact_gray_u8 = vec![0u8; n];
        for i in 0..n {
            let p = i * 3;
            let g = 0.114f32 * (bgr_u8[p] as f32)
                + 0.587f32 * (bgr_u8[p + 1] as f32)
                + 0.299f32 * (bgr_u8[p + 2] as f32);
            mini_exact_gray_u8[i] = g.round().clamp(0.0, 255.0) as u8;
        }
        Self {
            mini_exact_gray_u8,
            mask_exact_u8: mask_u8[..n].to_vec(),
            width,
            height,
            built: None,
        }
    }

    fn get_or_build(&mut self) -> Result<Option<&PackedZnccTemplate>, CvError> {
        if self.built.is_none() {
            let mut sum = 0.0f64;
            let mut sum_sq = 0.0f64;
            let mut cnt = 0usize;
            for (&g, &m) in self.mini_exact_gray_u8.iter().zip(self.mask_exact_u8.iter()) {
                if m > 0 {
                    let gf = g as f64;
                    sum += gf;
                    sum_sq += gf * gf;
                    cnt += 1;
                }
            }
            let built = if cnt >= 16 {
                let mean = sum / cnt as f64;
                let var = (sum_sq / cnt as f64 - mean * mean).max(0.0);
                let std = var.sqrt();
                if std.is_finite() && std >= DUAL_GRAY_MIN_STDDEV {
                    PackedZnccTemplate::from_u8_channels(
                        &[&self.mini_exact_gray_u8],
                        self.width,
                        self.height,
                        self.width,
                        &self.mask_exact_u8,
                        self.width,
                    )?
                } else {
                    None
                }
            } else {
                None
            };
            self.built = Some(built);
        }
        Ok(self.built.as_ref().and_then(|opt| opt.as_ref()))
    }
}

/// 惰性精匹配模板包：追踪快路径仅构造 `packed`，跳过通道拆分、`PreparedIciaTemplate` 与灰度模板。
struct ExactBundleFast {
    packed: PackedZnccTemplate,
    bgr_u8: Vec<u8>,
    mask_u8: Vec<u8>,
    width: usize,
    height: usize,
    planes: Option<[Vec<u8>; 3]>,
    gray_u8: Option<Vec<u8>>,
    gray_f32: Option<Vec<f32>>,
    icia: Option<Option<PreparedIciaTemplate>>,
    lazy_gray: Option<LazyPackedGrayTemplate>,
}

impl ExactBundleFast {
    fn ensure_planes(&mut self) -> &[Vec<u8>; 3] {
        if self.planes.is_none() {
            let n = self.width * self.height;
            let mut pb = vec![0u8; n];
            let mut pg = vec![0u8; n];
            let mut pr = vec![0u8; n];
            for i in 0..n {
                let p = i * 3;
                pb[i] = self.bgr_u8[p];
                pg[i] = self.bgr_u8[p + 1];
                pr[i] = self.bgr_u8[p + 2];
            }
            self.planes = Some([pb, pg, pr]);
        }
        self.planes.as_ref().unwrap()
    }

    fn ensure_icia(&mut self) -> Result<Option<&PreparedIciaTemplate>, CvError> {
        if self.icia.is_none() {
            let w = self.width;
            let h = self.height;
            self.ensure_planes();
            let p_refs = {
                let planes = self.planes.as_ref().unwrap();
                [&planes[0][..], &planes[1][..], &planes[2][..]]
            };
            let built = PreparedIciaTemplate::from_u8_channels(
                &p_refs,
                w,
                h,
                w,
                &self.mask_u8,
                w,
                2,
            )?;
            self.icia = Some(built);
        }
        Ok(self.icia.as_ref().and_then(|opt| opt.as_ref()))
    }

    fn ensure_gray_zncc(&mut self) -> Result<Option<&PackedZnccTemplate>, CvError> {
        if self.lazy_gray.is_none() {
            self.lazy_gray = Some(LazyPackedGrayTemplate::from_bgr_u8(
                &self.bgr_u8,
                &self.mask_u8,
                self.width,
                self.height,
            ));
        }
        self.lazy_gray.as_mut().unwrap().get_or_build()
    }

    fn ensure_gray_u8(&mut self) -> &[u8] {
        if self.gray_u8.is_none() {
            let n = self.width * self.height;
            let mut gray = vec![0u8; n];
            for i in 0..n {
                let p = i * 3;
                let g = 0.114f32 * (self.bgr_u8[p] as f32)
                    + 0.587f32 * (self.bgr_u8[p + 1] as f32)
                    + 0.299f32 * (self.bgr_u8[p + 2] as f32);
                gray[i] = g.round().clamp(0.0, 255.0) as u8;
            }
            self.gray_u8 = Some(gray);
        }
        self.gray_u8.as_deref().unwrap()
    }

    fn ensure_gray_f32(&mut self) -> &[f32] {
        if self.gray_f32.is_none() {
            let n = self.width * self.height;
            let mut gray = vec![0.0f32; n];
            for i in 0..n {
                let p = i * 3;
                gray[i] = 0.114f32 * (self.bgr_u8[p] as f32)
                    + 0.587f32 * (self.bgr_u8[p + 1] as f32)
                    + 0.299f32 * (self.bgr_u8[p + 2] as f32);
            }
            self.gray_f32 = Some(gray);
        }
        self.gray_f32.as_deref().unwrap()
    }
}

/// 惰性构造的 `0.5x` 灰度兜底模板：正常 `>= 0.76` 彩色命中热路径零开销，
/// 仅当彩色精匹配落入 `[DUAL_GRAY_COLOR_FLOOR, CONFIDENCE_THRESHOLDS[0])` 边际区间时才构建。
struct LazyGrayTemplate {
    mini_exact_bgr: Mat,
    mask_exact: Mat,
    /// `None` 表示尚未尝试构建；`Some(None)` 表示已检查但掩膜内灰度标准差不足。
    built: Option<Option<PreparedZnccTemplate>>,
}

impl LazyGrayTemplate {
    fn new(mini_exact_bgr: Mat, mask_exact: Mat) -> Self {
        Self {
            mini_exact_bgr,
            mask_exact,
            built: None,
        }
    }

    fn get_or_build(&mut self) -> Result<Option<&PreparedZnccTemplate>, CvError> {
        if self.built.is_none() {
            let mut mini_exact_gray = Mat::default();
            imgproc::cvt_color(
                &self.mini_exact_bgr,
                &mut mini_exact_gray,
                imgproc::COLOR_BGR2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            let mut mean = Scalar::default();
            let mut stddev = Scalar::default();
            core::mean_std_dev(&mini_exact_gray, &mut mean, &mut stddev, &self.mask_exact)?;
            let tpl = if stddev[0].is_finite() && stddev[0] >= DUAL_GRAY_MIN_STDDEV {
                PreparedZnccTemplate::from_bgr(&mini_exact_gray, &self.mask_exact)?
            } else {
                None
            };
            self.built = Some(tpl);
        }
        Ok(self.built.as_ref().and_then(|opt| opt.as_ref()))
    }
}

enum ExactGraySource<'a> {
    #[cfg(test)]
    None,
    #[cfg(test)]
    Prepared(&'a PreparedZnccTemplate),
    Lazy(&'a mut LazyGrayTemplate),
}

impl ExactGraySource<'_> {
    fn get(&mut self) -> Result<Option<&PreparedZnccTemplate>, CvError> {
        match self {
            #[cfg(test)]
            Self::None => Ok(None),
            #[cfg(test)]
            Self::Prepared(tpl) => Ok(Some(tpl)),
            Self::Lazy(lazy) => lazy.get_or_build(),
        }
    }
}

/// 裁除小地图模板外缘半透明世界透底晕影（156px 基准下 `r ∈ [70, 78]`）与顶部伸入圆内的
/// 「N」指南针深蓝弧边（156px 基准下 `y < 10`）。外圈内收按掩膜尺寸等比例缩放，避免小尺寸下越界。
fn trim_minimap_mask_edges(mask: &Mat) -> Result<Mat, CvError> {
    let m_rows = mask.rows();
    let m_cols = mask.cols();
    let min_dim = m_cols.min(m_rows);
    let half_dim = min_dim / 2;
    if half_dim <= 0 {
        return Ok(mask.try_clone()?);
    }
    let rim = (min_dim * 8 / 156).clamp(0, half_dim.saturating_sub(1));
    let radius = (half_dim - rim).max(1);

    let mut inner_circle =
        Mat::new_rows_cols_with_default(m_rows, m_cols, core::CV_8UC1, Scalar::all(0.0))?;
    imgproc::circle(
        &mut inner_circle,
        core::Point::new(m_cols / 2, m_rows / 2),
        radius,
        Scalar::all(255.0),
        -1,
        imgproc::LINE_8,
        0,
    )?;
    // 额外裁掉顶部伸入圆内的指南针「N」深色弧边（156px 下约前 10 行）
    let top_clip = (m_rows * 10 / 156).clamp(0, m_rows);
    if top_clip > 0 {
        imgproc::rectangle(
            &mut inner_circle,
            Rect::new(0, 0, m_cols, top_clip),
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )?;
    }
    let mut trimmed = Mat::default();
    core::bitwise_and(mask, &inner_circle, &mut trimmed, &core::no_array())?;
    Ok(trimmed)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LayerManifestItem {
    layer_id: String,
    #[serde(default)]
    floor: i32,
    #[serde(default = "default_scale")]
    scale: f32,
    #[serde(default)]
    left: f32,
    #[serde(default)]
    top: f32,
    #[serde(default)]
    is_over_size: bool,
}

fn default_scale() -> f32 {
    1.0
}

/// 估算非空 [`BinaryFeatureIndex`] 的常驻字节数（pts+scales+angles+descs + 4 张 CSR 哈希表）。
fn estimate_binary_feature_index_bytes(index: &BinaryFeatureIndex) -> usize {
    let n = index.len();
    if n == 0 {
        return 0;
    }
    // 4×65537×u32 桶偏移 + n×(8+4+1+32 + 4×4) 字节
    4 * 65537 * std::mem::size_of::<u32>() + n * 61
}

/// 仅从 Tier0 `MapBack_*` 的 `0.1x` `FastZnccMatcher` 构建 `CachedMapZncc` 频谱与积分图缓存。
fn build_tier0_cached_zncc(pm: &FastZnccMatcher) -> Option<CachedMapZncc> {
    let pw = pm.width().max(0) as usize;
    let ph = pm.height().max(0) as usize;
    let need = pw.checked_mul(ph)?;
    if need == 0 || pm.source.len() < 3 {
        return None;
    }
    if !pm.source[0].is_continuous()
        || !pm.source[1].is_continuous()
        || !pm.source[2].is_continuous()
    {
        return None;
    }
    let b = pm.source[0].data_bytes().ok()?;
    let g = pm.source[1].data_bytes().ok()?;
    let r = pm.source[2].data_bytes().ok()?;
    if b.len() < need || g.len() < need || r.len() < need {
        return None;
    }
    CachedMapZncc::from_u8_planes(&[&b[..need], &g[..need], &r[..need]], pw, ph, pw).ok()
}

/// 读取 PNG/WebP 图像头尺寸（零全图解码，仅读前 64 字节）；不支持格式返回 `None`。
fn read_image_dimensions(path: &Path) -> Option<(i32, i32)> {
    let mut f = File::open(path).ok()?;
    let mut buf = [0u8; 64];
    let n = f.read(&mut buf).ok()?;
    // PNG: 8B signature + 4B length + "IHDR" + 4B width BE + 4B height BE
    if n >= 24 && &buf[0..8] == b"\x89PNG\r\n\x1a\n" && &buf[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let h = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]);
        if w > 0 && h > 0 && w <= i32::MAX as u32 && h <= i32::MAX as u32 {
            return Some((w as i32, h as i32));
        }
    }
    // WebP: "RIFF" + 4B size + "WEBP" + chunk fourcc
    if n >= 30 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        match &buf[12..16] {
            b"VP8X" if n >= 30 => {
                let w = 1 + u32::from_le_bytes([buf[24], buf[25], buf[26], 0]);
                let h = 1 + u32::from_le_bytes([buf[27], buf[28], buf[29], 0]);
                if w > 0 && h > 0 && w <= i32::MAX as u32 && h <= i32::MAX as u32 {
                    return Some((w as i32, h as i32));
                }
            }
            b"VP8L" if n >= 25 && buf[20] == 0x2f => {
                let bits = u32::from_le_bytes([buf[21], buf[22], buf[23], buf[24]]);
                let w = (bits & 0x3fff) + 1;
                let h = ((bits >> 14) & 0x3fff) + 1;
                return Some((w as i32, h as i32));
            }
            b"VP8 " if n >= 30 && buf[23] == 0x9d && buf[24] == 0x01 && buf[25] == 0x2a => {
                let w = (u16::from_le_bytes([buf[26], buf[27]]) & 0x3fff) as i32;
                let h = (u16::from_le_bytes([buf[28], buf[29]]) & 0x3fff) as i32;
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            _ => {}
        }
    }
    None
}

fn touch_lru(lru: &mut VecDeque<usize>, idx: usize) {
    if let Some(pos) = lru.iter().position(|&x| x == idx) {
        lru.remove(pos);
    }
    lru.push_back(idx);
}

fn build_coarse_matcher_from_mat(
    color_mat: &Mat,
) -> Result<(FastZnccMatcher, Option<[Vec<u8>; 3]>), CvError> {
    let cw = color_mat.cols().max(0) as usize;
    let ch = color_mat.rows().max(0) as usize;
    if color_mat.cols() >= ROUGH_SIZE && color_mat.rows() >= ROUGH_SIZE {
        Ok((
            FastZnccMatcher::new(color_mat, Size::new(ROUGH_SIZE, ROUGH_SIZE))?,
            None,
        ))
    } else {
        // 小图层（< 52px）：保存真实 0.2x 通道并给基线 FastZnccMatcher 提供零填充兜底，绝不缩小到 < 26px
        let mut split_src = opencv::core::Vector::<Mat>::new();
        core::split(color_mat, &mut split_src)?;
        let pb = split_src.get(0)?.data_bytes()?[..cw * ch].to_vec();
        let pg = split_src.get(1)?.data_bytes()?[..cw * ch].to_vec();
        let pr = split_src.get(2)?.data_bytes()?[..cw * ch].to_vec();
        let mut padded = Mat::new_rows_cols_with_default(
            color_mat.rows().max(ROUGH_SIZE),
            color_mat.cols().max(ROUGH_SIZE),
            core::CV_8UC3,
            Scalar::all(0.0),
        )?;
        if color_mat.cols() > 0 && color_mat.rows() > 0 {
            let mut dst = Mat::roi_mut(
                &mut padded,
                Rect::new(0, 0, color_mat.cols(), color_mat.rows()),
            )?;
            color_mat.copy_to(&mut dst)?;
        }
        Ok((
            FastZnccMatcher::new(&padded, Size::new(ROUGH_SIZE, ROUGH_SIZE))?,
            Some([pb, pg, pr]),
        ))
    }
}

pub struct TemplateMapLayer {
    pub layer_id: String,
    pub floor: i32,
    pub scale: f32,
    pub left: f32,
    pub top: f32,
    /// `0.2x` 彩色底图路径（用于按需解码构建 `coarse_matcher`）。
    color_path: PathBuf,
    /// `1.0x` 灰度底图路径（用于按需解码构建 `sparse_fine` 与救援索引）。
    gray_path: PathBuf,
    /// 惰性加载的 `0.2x` 粗匹配器（无 `pyramid_matcher` 的小图层常驻；大图层由 LRU 按需加载/淘汰）。
    coarse_matcher: Option<FastZnccMatcher>,
    /// `0.2x` 原始 BGR 分离通道尺寸 `(w, h)`；用于纯 Rust 粗匹配与小图层（`< 52px`）防缩放护栏。
    coarse_size: (usize, usize),
    /// 仅当图层 `0.2x` 尺寸 `< ROUGH_SIZE` 时额外存储的 `u8` 通道（正常 `>= 52px` 层直接零拷贝借用 `coarse_matcher.source`）。
    small_coarse_planes: Option<[Vec<u8>; 3]>,
    /// `0.1x`（`26×26`）OpenCV `FastZnccMatcher` 金字塔粗匹配器（仅存 3 通道 `u8` 平面，0 频谱缓存）。
    pyramid_matcher: Option<FastZnccMatcher>,
    /// 可选：仅针对 Tier0 `MapBack_*` `0.1x` 层构建的预计算 FFT 频谱与积分图缓存（`tier0_fft_cache=true` 时驻留）。
    cached_pyr_zncc: Option<CachedMapZncc>,
    /// 惰性构建的 `MapBack_*` `0.5x` 稀疏灰度 FAST-9 + rBRIEF 二值救援索引。
    fast_rescue_index: Option<BinaryFeatureIndex>,
    fast_rescue_attempted: bool,
    /// 惰性加载的 `0.5x` 半分辨率压缩 256×256 稀疏 LZ4 灰度瓦片地图。
    sparse_fine: Option<SparseTileGrayMap>,
    /// 原始 `1.0x` 灰度图尺寸（用于 `world_cell_bounds` 空间网格索引，避免缩水一半）。
    gray_size: (i32, i32),
}

impl TemplateMapLayer {
    fn layer_tier(&self) -> u8 {
        if self.layer_id.starts_with("MapBack_") {
            0
        } else if self.floor == 0 && !self.layer_id.starts_with("LayeredMap_") {
            1
        } else {
            2
        }
    }

    fn world_cell_bounds(&self) -> (i32, i32, i32, i32) {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let min_x = self.left - (self.gray_size.0 as f32) / scale;
        let max_x = self.left;
        let min_y = self.top - (self.gray_size.1 as f32) / scale;
        let max_y = self.top;
        (
            (min_x / SPATIAL_CELL_SIZE).floor() as i32,
            (max_x / SPATIAL_CELL_SIZE).floor() as i32,
            (min_y / SPATIAL_CELL_SIZE).floor() as i32,
            (max_y / SPATIAL_CELL_SIZE).floor() as i32,
        )
    }

    fn world_to_map(&self, world_x: f32, world_y: f32, zoom: f32) -> (i32, i32) {
        (
            ((self.left - world_x) * self.scale / zoom).round() as i32,
            ((self.top - world_y) * self.scale / zoom).round() as i32,
        )
    }

    fn map_to_world(&self, map_x: f32, map_y: f32, zoom: f32, mini_size: i32) -> (f32, f32) {
        let half = (mini_size as f32) / 2.0;
        (
            self.left - (map_x + half) * zoom / self.scale,
            self.top - (map_y + half) * zoom / self.scale,
        )
    }

    fn search_rect(center_x: i32, center_y: i32, half_side: i32, mini_size: i32) -> Rect {
        let half = half_side.max(0);
        let side_pad = half.saturating_mul(2).saturating_add(mini_size);
        Rect::new(
            center_x.saturating_sub(half).saturating_sub(mini_size / 2),
            center_y.saturating_sub(half).saturating_sub(mini_size / 2),
            side_pad,
            side_pad,
        )
    }

    fn coarse_matcher_ref(&self) -> Result<&FastZnccMatcher, CvError> {
        self.coarse_matcher
            .as_ref()
            .ok_or_else(|| CvError::InvalidImage(format!("图层 {} coarse_matcher 尚未加载", self.layer_id)))
    }

    fn sparse_fine_ref(&self) -> Result<&SparseTileGrayMap, CvError> {
        self.sparse_fine
            .as_ref()
            .ok_or_else(|| CvError::InvalidImage(format!("图层 {} sparse_fine 尚未加载", self.layer_id)))
    }

    fn rough_match_global(
        &self,
        tpl: &PreparedZnccTemplate,
    ) -> Result<((f32, f32), f64), CvError> {
        let (loc, val) = self.coarse_matcher_ref()?.match_global(tpl)?;
        Ok((
            self.map_to_world(loc.x as f32, loc.y as f32, ROUGH_ZOOM, ROUGH_SIZE),
            val,
        ))
    }

    fn rough_match_global_pyramid(
        &self,
        pyr_tpl: &PreparedZnccTemplate,
        rough_tpl: &PreparedZnccTemplate,
    ) -> Result<((f32, f32), f64), CvError> {
        let Some(pm) = &self.pyramid_matcher else {
            return self.rough_match_global(rough_tpl);
        };
        let (loc, val) = pm.match_global(pyr_tpl)?;
        let sx = (self.coarse_size.0 as f32) / (pm.width().max(1) as f32);
        let sy = (self.coarse_size.1 as f32) / (pm.height().max(1) as f32);
        Ok((
            self.map_to_world(loc.x as f32 * sx, loc.y as f32 * sy, ROUGH_ZOOM, ROUGH_SIZE),
            val,
        ))
    }

    fn rough_match_local(
        &self,
        tpl: &PreparedZnccTemplate,
        prev_world: (f32, f32),
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        let cm = self.coarse_matcher_ref()?;
        let (rx, ry) = self.world_to_map(prev_world.0, prev_world.1, ROUGH_ZOOM);
        let desired = Self::search_rect(
            rx,
            ry,
            (ROUGH_SEARCH_RADIUS * self.scale) as i32,
            ROUGH_SIZE,
        );
        let bounds = Rect::new(0, 0, cm.width(), cm.height());
        let roi = desired & bounds;
        if roi.width < ROUGH_SIZE || roi.height < ROUGH_SIZE {
            return Ok(None);
        }
        let (loc, val) = cm.match_roi(tpl, roi)?;
        Ok(Some((
            self.map_to_world(
                (roi.x + loc.x) as f32,
                (roi.y + loc.y) as f32,
                ROUGH_ZOOM,
                ROUGH_SIZE,
            ),
            val,
        )))
    }

    /// 利用本层常驻的 `0.2x` 彩色粗图与 `0.5x` 稀疏灰度精图，仅在 `roi`（≤ 150×150）内
    /// 即时做 Brovey 全色锐化（Pansharpening），零额外常驻内存地重建 `0.5x` 高清彩色 ROI。
    ///
    /// 数学原理：
    /// - 像素中心对齐将 `0.5x` ROI 映射到 `0.2x` 彩色底图（比例 `EXACT_ZOOM / ROUGH_ZOOM = 0.4`），
    ///   上采样得到低频三通道 $(B_{\text{lo}}, G_{\text{lo}}, R_{\text{lo}})$ 及其 BT.601 亮度 $Y_{\text{lo}}$；
    /// - 按乘性光照调制注入 `0.5x` 高频亮度细节：
    ///   $\hat{I}_c^{\text{hi}} = \operatorname{clamp}(I_{c,\text{lo}} \cdot \frac{Y_{\text{hi}} + 8}{Y_{\text{lo}} + 8}, 0, 255)$。
    /// - 相比直接把实时小地图压成固定权重 BT.601 灰度，精匹配保留完整 3 通道色彩区分力，
    ///   且在强红雾/绿雾/蓝紫滤镜或单通道过曝饱和时自动屏蔽失效通道，不再被坏通道拖垮灰度。
    fn build_pansharpened_roi_f32(
        &self,
        fine_gray: &Mat,
        roi: Rect,
    ) -> Result<Vec<Mat>, CvError> {
        let scale = f64::from(EXACT_ZOOM / ROUGH_ZOOM);
        let tx = (f64::from(roi.x) + 0.5) * scale - 0.5;
        let ty = (f64::from(roi.y) + 0.5) * scale - 0.5;
        let affine_vals: [f64; 6] = [scale, 0.0, tx, 0.0, scale, ty];
        let affine = Mat::from_slice(&affine_vals)?.reshape(1, 2)?.try_clone()?;

        let cm = self.coarse_matcher_ref()?;
        let mut lo_chs: Vec<Mat> = Vec::with_capacity(3);
        for c in 0..3 {
            let mut warped = Mat::default();
            imgproc::warp_affine(
                &cm.source[c],
                &mut warped,
                &affine,
                Size::new(roi.width, roi.height),
                INTER_LINEAR | imgproc::WARP_INVERSE_MAP,
                core::BORDER_REPLICATE,
                Scalar::default(),
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            lo_chs.push(warped);
        }

        let n = (roi.width * roi.height) as usize;
        let y_hi = &fine_gray.data_bytes()?[..n];
        let lb = &lo_chs[0].data_bytes()?[..n];
        let lg = &lo_chs[1].data_bytes()?[..n];
        let lr = &lo_chs[2].data_bytes()?[..n];

        let mut ob_m = Mat::new_rows_cols_with_default(roi.height, roi.width, CV_32F, Scalar::all(0.0))?;
        let mut og_m = Mat::new_rows_cols_with_default(roi.height, roi.width, CV_32F, Scalar::all(0.0))?;
        let mut or_m = Mat::new_rows_cols_with_default(roi.height, roi.width, CV_32F, Scalar::all(0.0))?;
        {
            let ob = &mut ob_m.data_typed_mut::<f32>()?[..n];
            let og = &mut og_m.data_typed_mut::<f32>()?[..n];
            let or_s = &mut or_m.data_typed_mut::<f32>()?[..n];
            for i in 0..n {
                let b = lb[i] as f32;
                let g = lg[i] as f32;
                let r = lr[i] as f32;
                let y_lo = 0.114 * b + 0.587 * g + 0.299 * r;
                let ratio = (y_hi[i] as f32 + 8.0) / (y_lo + 8.0);
                // 输入均为非负 u8 且分母 >= 8.0，结果恒 >= 0，使用无分支上界裁剪利于生成 vminps。
                let vb = b * ratio;
                let vg = g * ratio;
                let vr = r * ratio;
                ob[i] = if vb < 255.0 { vb } else { 255.0 };
                og[i] = if vg < 255.0 { vg } else { 255.0 };
                or_s[i] = if vr < 255.0 { vr } else { 255.0 };
            }
        }
        Ok(vec![ob_m, og_m, or_m])
    }

    #[allow(clippy::too_many_arguments)]
    fn exact_match(
        &self,
        layer_idx: usize,
        cache: &mut TileCache,
        roi_buf: &mut Mat,
        exact_tpl: &PreparedZnccTemplate,
        exact_gray_source: &mut ExactGraySource<'_>,
        rough_world: (f32, f32),
        search_radius: i32,
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        let (ex, ey) = self.world_to_map(rough_world.0, rough_world.1, EXACT_ZOOM);
        let desired = Self::search_rect(ex, ey, search_radius, EXACT_SIZE);
        let sparse = self.sparse_fine_ref()?;
        let bounds = Rect::new(0, 0, sparse.width, sparse.height);
        let roi = desired & bounds;
        if roi.width < EXACT_SIZE || roi.height < EXACT_SIZE {
            return Ok(None);
        }
        sparse.extract_roi_into(layer_idx, roi, roi_buf, cache)?;

        // 常规 3 通道彩色小地图模板：使用 Brovey 全色锐化 3 通道 ROI（即使极端双通道饱和仅剩单通道，
        // 仍需对应底图彩色通道而非 BT.601 灰度）；单通道灰度模板则直接走单通道掩膜 ZNCC。
        let use_color = exact_tpl.source_channels >= 3
            && self.coarse_matcher.as_ref().is_some_and(|cm| cm.source.len() == 3);
        let src_channels = if use_color {
            self.build_pansharpened_roi_f32(roi_buf, roi)?
        } else {
            let mut gray_f = Mat::default();
            roi_buf.convert_to(&mut gray_f, CV_32F, 1.0, 0.0)?;
            vec![gray_f]
        };

        let (mut loc, mut val) = FastZnccMatcher::match_f32_channels_subpix(&src_channels, exact_tpl)?;
        // 边际双证据终审：当全色锐化 3 通道得分落入 [DUAL_GRAY_COLOR_FLOOR, CONFIDENCE_THRESHOLDS[0])
        // 边际区间时（例如草地叠加局部橙红边界流光或外圈透底色偏，拉低彩色分但亮度纹理依然吻合），
        // 惰性构建并补测一次 0.5x 原生灰度单通道 ZNCC。
        // 三重护栏防止假阳性与跨层非单调反超：
        // 1. 彩色分底线 `val >= DUAL_GRAY_COLOR_FLOOR`（0.45）；
        // 2. 空间一致性 `|gloc - loc| <= DUAL_GRAY_MAX_LOC_DIFF_PX`（2.5 px）；
        // 3. 有效分封顶 `DUAL_GRAY_SCORE_CAP`（0.759 < 0.76），绝不触发 Tier 0 早停，
        //    也绝不反超 >= 0.76 的纯彩色命中。
        if use_color
            && val.is_finite()
            && val >= DUAL_GRAY_COLOR_FLOOR
            && val < CONFIDENCE_THRESHOLDS[0]
            && let Some(gray_tpl) = exact_gray_source.get()?
        {
            let mut gray_f = Mat::default();
            roi_buf.convert_to(&mut gray_f, CV_32F, 1.0, 0.0)?;
            let (gloc, gval) = FastZnccMatcher::match_f32_channels_subpix(&[gray_f], gray_tpl)?;
            if gval.is_finite() {
                let dist = (gloc.x - loc.x).hypot(gloc.y - loc.y);
                if dist <= DUAL_GRAY_MAX_LOC_DIFF_PX {
                    let capped_gval = gval.min(DUAL_GRAY_SCORE_CAP);
                    if capped_gval > val {
                        loc = gloc;
                        val = capped_gval;
                    }
                }
            }
        }
        if !val.is_finite() {
            return Ok(None);
        }
        Ok(Some((
            self.map_to_world(
                (roi.x as f32) + loc.x,
                (roi.y as f32) + loc.y,
                EXACT_ZOOM,
                EXACT_SIZE,
            ),
            val.clamp(-1.0, 1.0),
        )))
    }

    #[inline]
    fn coarse_planes(&self) -> Result<[&[u8]; 3], CvError> {
        if let Some(ref planes) = self.small_coarse_planes {
            return Ok([&planes[0], &planes[1], &planes[2]]);
        }
        let (cw, ch) = self.coarse_size;
        let need = cw * ch;
        let cm = self.coarse_matcher_ref()?;
        if cm.source.len() < 3 {
            return Err(CvError::InvalidImage("粗匹配底图通道数不足 3".into()));
        }
        Ok([
            &cm.source[0].data_bytes()?[..need],
            &cm.source[1].data_bytes()?[..need],
            &cm.source[2].data_bytes()?[..need],
        ])
    }

    fn rough_match_global_fast(
        &self,
        rough_cv_tpl: &PreparedZnccTemplate,
        rough_tpl: &PackedZnccTemplate,
        scratch: &mut RoughScanWorkerScratch,
    ) -> Result<((f32, f32), f64), CvError> {
        let (mw, mh) = self.coarse_size;
        // 小图层防缩放护栏：0.2x 尺寸 < 52px 的图层绝不缩放到 < 26px，采用零填充 52px 窗口直接评估。
        if mw < ROUGH_SIZE as usize || mh < ROUGH_SIZE as usize {
            if mw < PYR_ROUGH_SIZE as usize || mh < PYR_ROUGH_SIZE as usize {
                return Ok((
                    self.map_to_world(0.0, 0.0, ROUGH_ZOOM, ROUGH_SIZE),
                    f64::NEG_INFINITY,
                ));
            }
            let planes = self.coarse_planes()?;
            let pw = mw.max(ROUGH_SIZE as usize);
            let ph = mh.max(ROUGH_SIZE as usize);
            let out_w = pw - ROUGH_SIZE as usize + 1;
            let out_h = ph - ROUGH_SIZE as usize + 1;
            let pad_plane_len = pw * ph;
            scratch.roi_u8.resize(pad_plane_len * 3, 0);
            scratch.roi_u8.fill(0);
            for (c, &src) in planes.iter().enumerate() {
                let dst = &mut scratch.roi_u8[c * pad_plane_len..(c + 1) * pad_plane_len];
                for y in 0..mh {
                    dst[y * pw..y * pw + mw].copy_from_slice(&src[y * mw..(y + 1) * mw]);
                }
            }
            let (s0, rest) = scratch.roi_u8.split_at(pad_plane_len);
            let (s1, s2) = rest.split_at(pad_plane_len);
            let ((sx, sy), score) = direct_masked_zncc_window(
                DirectSourceChannels::U8 {
                    planes: &[s0, s1, s2],
                    width: pw,
                    height: ph,
                    stride: pw,
                },
                rough_tpl,
                0,
                0,
                out_w,
                out_h,
                &mut scratch.direct_scratch,
            )?;
            return Ok((
                self.map_to_world(sx, sy, ROUGH_ZOOM, ROUGH_SIZE),
                score,
            ));
        }

        let out_w = mw - ROUGH_SIZE as usize + 1;
        let out_h = mh - ROUGH_SIZE as usize + 1;
        if out_w * out_h <= 1024 {
            let planes = self.coarse_planes()?;
            let ((sx, sy), score) = direct_masked_zncc_window(
                DirectSourceChannels::U8 {
                    planes: &planes,
                    width: mw,
                    height: mh,
                    stride: mw,
                },
                rough_tpl,
                0,
                0,
                out_w,
                out_h,
                &mut scratch.direct_scratch,
            )?;
            return Ok((
                self.map_to_world(sx, sy, ROUGH_ZOOM, ROUGH_SIZE),
                score,
            ));
        }

        self.rough_match_global(rough_cv_tpl)
    }

    fn rough_match_global_pyramid_fast(
        &self,
        pyr_cv_tpl: Option<&PreparedZnccTemplate>,
        pyr_packed_tpl: Option<&PackedZnccTemplate>,
        rough_cv_tpl: &PreparedZnccTemplate,
        rough_tpl: &PackedZnccTemplate,
        scratch: &mut RoughScanWorkerScratch,
    ) -> Result<((f32, f32), f64), CvError> {
        if let (Some(cached), Some(pt)) = (&self.cached_pyr_zncc, pyr_packed_tpl) {
            let ((lx, ly), score) =
                cached.correlate_masked_zncc(pt, &mut scratch.cached_scratch)?;
            let sx = (self.coarse_size.0 as f32) / (cached.map_w.max(1) as f32);
            let sy = (self.coarse_size.1 as f32) / (cached.map_h.max(1) as f32);
            return Ok((
                self.map_to_world(lx as f32 * sx, ly as f32 * sy, ROUGH_ZOOM, ROUGH_SIZE),
                score,
            ));
        }
        if let Some(cv_tpl) = pyr_cv_tpl
            && self.pyramid_matcher.is_some()
        {
            return self.rough_match_global_pyramid(cv_tpl, rough_cv_tpl);
        }
        self.rough_match_global_fast(rough_cv_tpl, rough_tpl, scratch)
    }

    /// Tier 1/2 粗匹配快速通道：优先使用 `0.1x` OpenCV `FastZnccMatcher`（无常驻频谱缓存、无内存炸弹），
    /// 返回 `(world_pos, score, used_pyr)` 以便后续仅对 Top 候选补测 `0.2x`。
    fn rough_match_tier12_fast(
        &self,
        pyr_cv_tpl: Option<&PreparedZnccTemplate>,
        rough_cv_tpl: &PreparedZnccTemplate,
        rough_tpl: &PackedZnccTemplate,
        scratch: &mut RoughScanWorkerScratch,
    ) -> Result<((f32, f32), f64, bool), CvError> {
        if let (Some(pt), Some(pm)) = (pyr_cv_tpl, &self.pyramid_matcher) {
            let (loc, score) = pm.match_global(pt)?;
            let sx = (self.coarse_size.0 as f32) / (pm.width().max(1) as f32);
            let sy = (self.coarse_size.1 as f32) / (pm.height().max(1) as f32);
            return Ok((
                self.map_to_world(loc.x as f32 * sx, loc.y as f32 * sy, ROUGH_ZOOM, ROUGH_SIZE),
                score,
                true,
            ));
        }
        let (pos, score) = self.rough_match_global_fast(rough_cv_tpl, rough_tpl, scratch)?;
        Ok((pos, score, false))
    }

    fn rough_match_local_fast(
        &self,
        rough_cv_tpl: &PreparedZnccTemplate,
        rough_tpl: &PackedZnccTemplate,
        prev_world: (f32, f32),
        scratch: &mut RoughScanWorkerScratch,
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        let (cw, ch) = self.coarse_size;
        if cw < ROUGH_SIZE as usize || ch < ROUGH_SIZE as usize {
            return Ok(None);
        }
        let (rx, ry) = self.world_to_map(prev_world.0, prev_world.1, ROUGH_ZOOM);
        let desired = Self::search_rect(
            rx,
            ry,
            (ROUGH_SEARCH_RADIUS * self.scale) as i32,
            ROUGH_SIZE,
        );
        let bounds = Rect::new(0, 0, cw as i32, ch as i32);
        let roi = desired & bounds;
        if roi.width < ROUGH_SIZE || roi.height < ROUGH_SIZE {
            return Ok(None);
        }
        let rw = roi.width as usize;
        let rh = roi.height as usize;
        let out_w = rw - ROUGH_SIZE as usize + 1;
        let out_h = rh - ROUGH_SIZE as usize + 1;
        if out_w * out_h <= 1024 {
            let planes = self.coarse_planes()?;
            let roi_off = (roi.y as usize) * cw + (roi.x as usize);
            let sub_planes = [
                &planes[0][roi_off..],
                &planes[1][roi_off..],
                &planes[2][roi_off..],
            ];
            let ((sx, sy), score) = direct_masked_zncc_window(
                DirectSourceChannels::U8 {
                    planes: &sub_planes,
                    width: rw,
                    height: rh,
                    stride: cw,
                },
                rough_tpl,
                0,
                0,
                out_w,
                out_h,
                &mut scratch.direct_scratch,
            )?;
            return Ok(Some((
                self.map_to_world(
                    (roi.x as f32) + sx,
                    (roi.y as f32) + sy,
                    ROUGH_ZOOM,
                    ROUGH_SIZE,
                ),
                score,
            )));
        }
        self.rough_match_local(rough_cv_tpl, prev_world)
    }

    /// 纯 Rust 可分离双线性 Brovey 全色锐化（零 OpenCV `warp_affine`、零 `Mat` 堆分配）。
    fn build_pansharpened_roi_vecs(
        &self,
        fine_gray: &[u8],
        roi: Rect,
        out_planes: &mut [Vec<f32>; 3],
        x_interp: &mut Vec<(usize, usize, f32)>,
    ) -> Result<(), CvError> {
        let (cw, ch) = self.coarse_size;
        let planes = self.coarse_planes()?;
        let (cb_s, cg_s, cr_s) = (planes[0], planes[1], planes[2]);
        let roi_w = roi.width as usize;
        let roi_h = roi.height as usize;
        let n = roi_w * roi_h;
        for buf in out_planes.iter_mut() {
            if buf.len() != n {
                buf.resize(n, 0.0);
            }
        }
        let scale = EXACT_ZOOM / ROUGH_ZOOM;
        let max_cx = (cw.saturating_sub(1)) as f32;
        let max_cy = (ch.saturating_sub(1)) as f32;

        x_interp.clear();
        x_interp.reserve(roi_w);
        for x in 0..roi_w {
            let fx_src = (((roi.x as f32) + x as f32 + 0.5) * scale - 0.5).clamp(0.0, max_cx);
            let x0 = fx_src.floor() as usize;
            let x1 = (x0 + 1).min(cw - 1);
            x_interp.push((x0, x1, fx_src - x0 as f32));
        }

        let (ob_all, rest) = out_planes.split_at_mut(1);
        let (og_all, or_all) = rest.split_at_mut(1);
        let ob = &mut ob_all[0][..n];
        let og = &mut og_all[0][..n];
        let or_s = &mut or_all[0][..n];

        for y in 0..roi_h {
            let fy_src = (((roi.y as f32) + y as f32 + 0.5) * scale - 0.5).clamp(0.0, max_cy);
            let y0 = fy_src.floor() as usize;
            let y1 = (y0 + 1).min(ch - 1);
            let fy = fy_src - y0 as f32;
            let wy0 = 1.0 - fy;
            let r0 = y0 * cw;
            let r1 = y1 * cw;
            let row_off = y * roi_w;

            for (x, &(x0, x1, fx)) in x_interp.iter().enumerate() {
                let wx0 = 1.0 - fx;
                let w00 = wx0 * wy0;
                let w10 = fx * wy0;
                let w01 = wx0 * fy;
                let w11 = fx * fy;

                let i00 = r0 + x0;
                let i10 = r0 + x1;
                let i01 = r1 + x0;
                let i11 = r1 + x1;

                let b = cb_s[i00] as f32 * w00
                    + cb_s[i10] as f32 * w10
                    + cb_s[i01] as f32 * w01
                    + cb_s[i11] as f32 * w11;
                let g = cg_s[i00] as f32 * w00
                    + cg_s[i10] as f32 * w10
                    + cg_s[i01] as f32 * w01
                    + cg_s[i11] as f32 * w11;
                let r = cr_s[i00] as f32 * w00
                    + cr_s[i10] as f32 * w10
                    + cr_s[i01] as f32 * w01
                    + cr_s[i11] as f32 * w11;

                let y_lo = 0.114 * b + 0.587 * g + 0.299 * r;
                let ratio = (fine_gray[row_off + x] as f32 + 8.0) / (y_lo + 8.0);
                let vb = b * ratio;
                let vg = g * ratio;
                let vr = r * ratio;
                let idx = row_off + x;
                ob[idx] = if vb < 255.0 { vb } else { 255.0 };
                og[idx] = if vg < 255.0 { vg } else { 255.0 };
                or_s[idx] = if vr < 255.0 { vr } else { 255.0 };
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exact_match_fast(
        &self,
        layer_idx: usize,
        cache: &mut TileCache,
        roi_buf: &mut Mat,
        exact_scratch: &mut ExactMatchScratch,
        exact_bundle: &mut ExactBundleFast,
        rough_world: (f32, f32),
        search_radius: i32,
        min_conf_for_icia: f64,
        skip_icia_thresh: f64,
    ) -> Result<Option<ExactPoseResult>, CvError> {
        let (ex, ey) = self.world_to_map(rough_world.0, rough_world.1, EXACT_ZOOM);
        let desired = Self::search_rect(ex, ey, search_radius, EXACT_SIZE);
        let sparse = self.sparse_fine_ref()?;
        let bounds = Rect::new(0, 0, sparse.width, sparse.height);
        let roi = desired & bounds;
        if roi.width < EXACT_SIZE || roi.height < EXACT_SIZE {
            return Ok(None);
        }
        sparse.extract_roi_into(layer_idx, roi, roi_buf, cache)?;

        let roi_w = roi.width as usize;
        let roi_h = roi.height as usize;
        let win_w = roi_w - EXACT_SIZE as usize + 1;
        let win_h = roi_h - EXACT_SIZE as usize + 1;
        let fine_slice = &roi_buf.data_bytes()?[..roi_w * roi_h];

        let use_color = exact_bundle.packed.source_channels >= 3 && self.coarse_size.0 > 0;
        let (mut sub_loc, mut val) = if use_color {
            self.build_pansharpened_roi_vecs(
                fine_slice,
                roi,
                &mut exact_scratch.pan_bufs,
                &mut exact_scratch.x_interp,
            )?;
            let (b_s, rest) = exact_scratch.pan_bufs.split_at(1);
            let (g_s, r_s) = rest.split_at(1);
            let planes = [&b_s[0][..], &g_s[0][..], &r_s[0][..]];
            direct_masked_zncc_window(
                DirectSourceChannels::F32 {
                    planes: &planes,
                    width: roi_w,
                    height: roi_h,
                    stride: roi_w,
                },
                &exact_bundle.packed,
                0,
                0,
                win_w,
                win_h,
                &mut exact_scratch.direct_scratch,
            )?
        } else {
            direct_masked_zncc_window(
                DirectSourceChannels::U8 {
                    planes: &[fine_slice],
                    width: roi_w,
                    height: roi_h,
                    stride: roi_w,
                },
                &exact_bundle.packed,
                0,
                0,
                win_w,
                win_h,
                &mut exact_scratch.direct_scratch,
            )?
        };

        let mut used_dual_gray = false;
        if use_color
            && val.is_finite()
            && val >= DUAL_GRAY_COLOR_FLOOR
            && val < CONFIDENCE_THRESHOLDS[0]
            && let Some(gray_tpl) = exact_bundle.ensure_gray_zncc()?
        {
            let (gloc, gval) = direct_masked_zncc_window(
                DirectSourceChannels::U8 {
                    planes: &[fine_slice],
                    width: roi_w,
                    height: roi_h,
                    stride: roi_w,
                },
                gray_tpl,
                0,
                0,
                win_w,
                win_h,
                &mut exact_scratch.direct_scratch,
            )?;
            if gval.is_finite() {
                let dist = (gloc.0 - sub_loc.0).hypot(gloc.1 - sub_loc.1);
                if dist <= DUAL_GRAY_MAX_LOC_DIFF_PX {
                    let capped_gval = gval.min(DUAL_GRAY_SCORE_CAP);
                    if capped_gval > val {
                        sub_loc = gloc;
                        val = capped_gval;
                        used_dual_gray = true;
                    }
                }
            }
        }

        if !val.is_finite() {
            return Ok(None);
        }

        let mut final_pose =
            Similarity2D::from_translation_scale(sub_loc.0 as f64, sub_loc.1 as f64, 1.0, 0);
        let mut final_cx = sub_loc.0 + (EXACT_SIZE as f32) * 0.5;
        let mut final_cy = sub_loc.1 + (EXACT_SIZE as f32) * 0.5;

        if !used_dual_gray
            && val >= min_conf_for_icia
            && val < skip_icia_thresh
            && let Some(icia_tpl) = exact_bundle.ensure_icia()?
        {
            let cfg = IciaConfig {
                max_iters: 8,
                scale_bounds: (0.94, 1.06),
                max_abs_rotation_rad: Some(4.0_f64.to_radians()),
                ..Default::default()
            };
            let icia_res = if use_color {
                let (b_s, rest) = exact_scratch.pan_bufs.split_at(1);
                let (g_s, r_s) = rest.split_at(1);
                let planes = [&b_s[0][..], &g_s[0][..], &r_s[0][..]];
                refine_similarity_icia(
                    IciaSource::F32 {
                        planes: &planes,
                        width: roi_w,
                        height: roi_h,
                        stride: roi_w,
                    },
                    icia_tpl,
                    final_pose,
                    cfg,
                    &mut exact_scratch.icia_scratch,
                )
            } else {
                refine_similarity_icia(
                    IciaSource::U8 {
                        planes: &[fine_slice],
                        width: roi_w,
                        height: roi_h,
                        stride: roi_w,
                    },
                    icia_tpl,
                    final_pose,
                    cfg,
                    &mut exact_scratch.icia_scratch,
                )
            };
            if let Ok(res) = icia_res
                && res.pose.is_valid()
                && res.zncc >= val - 0.015
            {
                final_pose = res.pose;
                val = val.max(res.zncc);
                let (cx_roi, cy_roi) = final_pose.map_point(icia_tpl.cx, icia_tpl.cy);
                final_cx = cx_roi as f32 + 0.5;
                final_cy = cy_roi as f32 + 0.5;
            }
        }

        let world = (
            self.left - ((roi.x as f32) + final_cx) * EXACT_ZOOM / self.scale,
            self.top - ((roi.y as f32) + final_cy) * EXACT_ZOOM / self.scale,
        );
        let map_scale =
            260.0 / (final_pose.scale as f32 * (EXACT_SIZE as f32) * (EXACT_ZOOM / self.scale));
        let map_rotation_deg = wrap_angle_deg_signed(final_pose.rotation_deg());

        Ok(Some(ExactPoseResult {
            world,
            confidence: val.clamp(-1.0, 1.0),
            map_scale,
            map_rotation_deg,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_similarity_pose_at_center(
        &self,
        layer_idx: usize,
        cache: &mut TileCache,
        roi_buf: &mut Mat,
        exact_scratch: &mut ExactMatchScratch,
        exact_bundle: &mut ExactBundleFast,
        init_pose_05x: Similarity2D,
        scale_range: (f64, f64),
    ) -> Result<Option<ExactPoseResult>, CvError> {
        let q_cx = (EXACT_SIZE as f64 - 1.0) * 0.5;
        let q_cy = (EXACT_SIZE as f64 - 1.0) * 0.5;
        let (cx_05, cy_05) = init_pose_05x.map_point(q_cx, q_cy);
        if !cx_05.is_finite() || !cy_05.is_finite() {
            return Ok(None);
        }
        let desired_roi_size = 260i32;
        let half = desired_roi_size / 2;
        let desired = Rect::new(
            cx_05.round() as i32 - half,
            cy_05.round() as i32 - half,
            desired_roi_size,
            desired_roi_size,
        );
        let sparse = self.sparse_fine_ref()?;
        let bounds = Rect::new(0, 0, sparse.width, sparse.height);
        let roi = desired & bounds;
        if roi.width < 140 || roi.height < 140 {
            return Ok(None);
        }
        sparse.extract_roi_into(layer_idx, roi, roi_buf, cache)?;
        let roi_w = roi.width as usize;
        let roi_h = roi.height as usize;
        let fine_slice = &roi_buf.data_bytes()?[..roi_w * roi_h];

        let Some(icia_tpl) = exact_bundle.ensure_icia()? else {
            return Ok(None);
        };
        self.build_pansharpened_roi_vecs(
            fine_slice,
            roi,
            &mut exact_scratch.pan_bufs,
            &mut exact_scratch.x_interp,
        )?;
        let (b_s, rest) = exact_scratch.pan_bufs.split_at(1);
        let (g_s, r_s) = rest.split_at(1);
        let planes = [&b_s[0][..], &g_s[0][..], &r_s[0][..]];
        let init_in_roi = Similarity2D {
            tx: init_pose_05x.tx - f64::from(roi.x),
            ty: init_pose_05x.ty - f64::from(roi.y),
            ..init_pose_05x
        };
        let res = refine_similarity_icia(
            IciaSource::F32 {
                planes: &planes,
                width: roi_w,
                height: roi_h,
                stride: roi_w,
            },
            icia_tpl,
            init_in_roi,
            IciaConfig {
                max_iters: 12,
                scale_bounds: scale_range,
                ..Default::default()
            },
            &mut exact_scratch.icia_scratch,
        )?;
        if !res.pose.is_valid() || !res.zncc.is_finite() {
            return Ok(None);
        }
        let (cx_roi, cy_roi) = res.pose.map_point(q_cx, q_cy);
        let world = (
            self.left - ((roi.x as f32) + cx_roi as f32 + 0.5) * EXACT_ZOOM / self.scale,
            self.top - ((roi.y as f32) + cy_roi as f32 + 0.5) * EXACT_ZOOM / self.scale,
        );
        let map_scale =
            260.0 / (res.pose.scale as f32 * (EXACT_SIZE as f32) * (EXACT_ZOOM / self.scale));
        let map_rotation_deg = wrap_angle_deg_signed(res.pose.rotation_deg());
        if !world.0.is_finite() || !world.1.is_finite() || !map_scale.is_finite() {
            return Ok(None);
        }
        Ok(Some(ExactPoseResult {
            world,
            confidence: res.zncc.clamp(-1.0, 1.0),
            map_scale,
            map_rotation_deg,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn rescue_local_fourier_mellin(
        &self,
        layer_idx: usize,
        cache: &mut TileCache,
        roi_buf: &mut Mat,
        exact_scratch: &mut ExactMatchScratch,
        query_gray_f32: &[f32],
        mask_exact_u8: &[u8],
        query_u8_planes: Option<&[&[u8]; 3]>,
        center_world: (f32, f32),
        desired_roi_size: i32,
        scale_range: (f64, f64),
    ) -> Result<Option<ExactPoseResult>, CvError> {
        let (ex, ey) = self.world_to_map(center_world.0, center_world.1, EXACT_ZOOM);
        let half = desired_roi_size / 2;
        let desired = Rect::new(
            ex.saturating_sub(half),
            ey.saturating_sub(half),
            desired_roi_size,
            desired_roi_size,
        );
        let sparse = self.sparse_fine_ref()?;
        let bounds = Rect::new(0, 0, sparse.width, sparse.height);
        let roi = desired & bounds;
        if roi.width < 160 || roi.height < 160 {
            return Ok(None);
        }
        sparse.extract_roi_into(layer_idx, roi, roi_buf, cache)?;
        let roi_w = roi.width as usize;
        let roi_h = roi.height as usize;
        let fine_slice = &roi_buf.data_bytes()?[..roi_w * roi_h];
        let ref_f32: Vec<f32> = fine_slice.iter().map(|&v| v as f32).collect();

        let Some((mut best_pose, fm_zncc)) = fourier_mellin_similarity(
            query_gray_f32,
            EXACT_SIZE as usize,
            EXACT_SIZE as usize,
            Some(mask_exact_u8),
            &ref_f32,
            roi_w,
            roi_h,
            scale_range,
        ) else {
            return Ok(None);
        };
        let mut best_zncc = fm_zncc as f64;
        if best_zncc < 0.45 {
            return Ok(None);
        }

        // 若有彩色模板且 FM 初值有效，用 Brovey 3 通道 ICIA 做亚像素/亚度联合精修
        if let Some(q_planes) = query_u8_planes
            && let Ok(Some(icia_tpl)) = PreparedIciaTemplate::from_u8_channels(
                q_planes,
                EXACT_SIZE as usize,
                EXACT_SIZE as usize,
                EXACT_SIZE as usize,
                mask_exact_u8,
                EXACT_SIZE as usize,
                2,
            )
            && self
                .build_pansharpened_roi_vecs(
                    fine_slice,
                    roi,
                    &mut exact_scratch.pan_bufs,
                    &mut exact_scratch.x_interp,
                )
                .is_ok()
        {
            let (b_s, rest) = exact_scratch.pan_bufs.split_at(1);
            let (g_s, r_s) = rest.split_at(1);
            let planes = [&b_s[0][..], &g_s[0][..], &r_s[0][..]];
            if let Ok(res) = refine_similarity_icia(
                IciaSource::F32 {
                    planes: &planes,
                    width: roi_w,
                    height: roi_h,
                    stride: roi_w,
                },
                &icia_tpl,
                best_pose,
                IciaConfig {
                    max_iters: 10,
                    scale_bounds: scale_range,
                    ..Default::default()
                },
                &mut exact_scratch.icia_scratch,
            ) && res.pose.is_valid()
                && res.zncc > best_zncc
            {
                best_pose = res.pose;
                best_zncc = res.zncc;
            }
        }

        let q_cx = (EXACT_SIZE as f64 - 1.0) * 0.5;
        let q_cy = (EXACT_SIZE as f64 - 1.0) * 0.5;
        let (cx_roi, cy_roi) = best_pose.map_point(q_cx, q_cy);
        let world = (
            self.left - ((roi.x as f32) + cx_roi as f32 + 0.5) * EXACT_ZOOM / self.scale,
            self.top - ((roi.y as f32) + cy_roi as f32 + 0.5) * EXACT_ZOOM / self.scale,
        );
        let map_scale =
            260.0 / (best_pose.scale as f32 * (EXACT_SIZE as f32) * (EXACT_ZOOM / self.scale));
        let map_rotation_deg = wrap_angle_deg_signed(best_pose.rotation_deg());
        if !world.0.is_finite() || !world.1.is_finite() || !map_scale.is_finite() {
            return Ok(None);
        }

        Ok(Some(ExactPoseResult {
            world,
            confidence: best_zncc.clamp(-1.0, 1.0),
            map_scale,
            map_rotation_deg,
        }))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MiniMapMatchOutput {
    pub game_x: f32,
    pub game_y: f32,
    pub confidence: f64,
    pub floor: i32,
    pub camera_angle: f32,
    pub camera_confidence: f32,
    /// `true` 表示本次 `process2` 反混合使用了外部先验角而非 `camera_angle`（仍保留原始观测）。
    pub used_camera_prior: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LayerLoadScope {
    /// Loads surface, terrain-patch, and city layers (including `template_match_studio_mapback` / `cities`), skipping underground `layer_map*` / `*layers*`.
    SurfaceOnly,
    /// Loads every layer JSON in the directory (including underground `layer_map*` and `template_match_studio_layers*`).
    #[default]
    AllLayers,
}

/// 地图定位性能/内存预设档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MapPerfPreset {
    /// 低内存档：仅地表图层、紧凑 LRU、禁用 Tier0 FFT 频谱缓存与自动 SIFT 回退。
    LowMemory,
    /// 均衡档（默认）：全图层、包住 8 张 `MapBack_*` `0.2x` 的 LRU 预算、禁用 Tier0 FFT 频谱缓存。
    #[default]
    Balanced,
    /// 高速档：全图层、宽裕 LRU、仅对 Tier0 `MapBack_*` `0.1x` 启用 FFT 频谱缓存。
    HighSpeed,
}

/// 地图定位运行参数配置（`bgi-cv` 纯机制参数，不含环境变量读取或应用层持久化）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MapLocConfig {
    /// 地图图层加载范围（地表 / 全图层）。
    pub load_scope: LayerLoadScope,
    /// 惰性 `0.5x` 稀疏灰度瓦片地图 LRU 内存预算（字节）。
    pub sparse_fine_budget_bytes: usize,
    /// 惰性 `0.2x` 粗匹配器 LRU 内存预算（字节）。
    pub coarse_budget_bytes: usize,
    /// 惰性 `MapBack_*` FAST-9 + rBRIEF 救援索引最大缓存层数。
    pub rescue_max_layers: usize,
    /// 是否仅为 Tier0 `MapBack_*` `0.1x` 图层构建并复用 `CachedMapZncc` 频谱与积分图缓存。
    pub tier0_fft_cache: bool,
    /// Tier0 `0.2x` 兜底扫描最大层数（`0` 表示扫描全部 Tier0 层）。
    pub tier0_fallback_top_k: usize,
    /// 全局扫描最大并发工作线程数（含调用线程）。
    pub max_scan_workers: usize,
    /// 是否允许上层在模板连续未命中时自动加载/回退到 SIFT 大模型。
    pub allow_sift_fallback: bool,
    /// 空闲卸载阈值（秒）；`0` 表示常驻不卸载（由上层 `bgi-app` 消费）。
    pub idle_ttl_secs: u64,
}

impl Default for MapLocConfig {
    fn default() -> Self {
        Self::from_preset(MapPerfPreset::Balanced)
    }
}

impl MapLocConfig {
    /// 按预设档位生成对应配置。
    pub fn from_preset(preset: MapPerfPreset) -> Self {
        match preset {
            MapPerfPreset::LowMemory => Self {
                load_scope: LayerLoadScope::SurfaceOnly,
                sparse_fine_budget_bytes: 12 * 1024 * 1024,
                coarse_budget_bytes: 8 * 1024 * 1024,
                rescue_max_layers: 2,
                tier0_fft_cache: false,
                tier0_fallback_top_k: 1,
                max_scan_workers: 2,
                allow_sift_fallback: false,
                idle_ttl_secs: 60,
            },
            MapPerfPreset::Balanced => Self {
                load_scope: LayerLoadScope::AllLayers,
                sparse_fine_budget_bytes: 48 * 1024 * 1024,
                coarse_budget_bytes: 32 * 1024 * 1024,
                rescue_max_layers: 8,
                tier0_fft_cache: false,
                tier0_fallback_top_k: 2,
                max_scan_workers: 4,
                allow_sift_fallback: true,
                idle_ttl_secs: 120,
            },
            MapPerfPreset::HighSpeed => Self {
                load_scope: LayerLoadScope::AllLayers,
                sparse_fine_budget_bytes: 96 * 1024 * 1024,
                coarse_budget_bytes: 64 * 1024 * 1024,
                rescue_max_layers: 8,
                tier0_fft_cache: true,
                tier0_fallback_top_k: 0,
                max_scan_workers: std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .min(5)
                    .max(1),
                allow_sift_fallback: true,
                idle_ttl_secs: 0,
            },
        }
    }
}

/// [`TeyvatMiniMapLocalizer`] 各内存分项统计（互不重叠，单位字节）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapMemoryStats {
    /// 常驻 `0.1x` 金字塔 `u8` 平面字节数。
    pub pyramid_bytes: usize,
    /// 已加载 `0.2x` 粗匹配器与小图层 `u8` 平面字节数。
    pub coarse_bytes: usize,
    /// 已加载 `0.5x` 稀疏 LZ4 灰度瓦片压缩字节数。
    pub sparse_fine_bytes: usize,
    /// 已构建 `MapBack_*` FAST-9 + rBRIEF 救援索引估算字节数。
    pub rescue_bytes: usize,
    /// `TileCache` 已解压 `256×256` 灰度瓦片字节数。
    pub tile_cache_bytes: usize,
    /// Tier0 `0.1x` `CachedMapZncc` 频谱与积分图缓存字节数。
    pub tier0_fft_cache_bytes: usize,
}

impl MapMemoryStats {
    /// 返回全部互不重叠分项之和。
    pub fn total_bytes(&self) -> usize {
        self.pyramid_bytes
            .saturating_add(self.coarse_bytes)
            .saturating_add(self.sparse_fine_bytes)
            .saturating_add(self.rescue_bytes)
            .saturating_add(self.tile_cache_bytes)
            .saturating_add(self.tier0_fft_cache_bytes)
    }
}

/// 懒加载累计统计（用于区分冷懒加载帧与稳态扫描帧）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LazyLoadStats {
    /// 累计触发的 `sparse_fine` 懒加载次数。
    pub sparse_fine_loads: u64,
    /// 累计触发的 `coarse_matcher` 懒加载次数。
    pub coarse_loads: u64,
    /// 累计触发的 `fast_rescue_index` 懒构建层数。
    pub rescue_loads: u64,
    /// 从已缓存 `sparse_fine` 复用（跳过 1.0x WebP 解码）的救援索引层数。
    pub rescue_reused_sparse: u64,
    /// 累计 `sparse_fine` 懒加载墙钟耗时（毫秒）。
    pub sparse_fine_ms: f64,
    /// 累计 `coarse_matcher` 懒加载墙钟耗时（毫秒）。
    pub coarse_ms: f64,
    /// 累计 `fast_rescue_index` 批量懒构建墙钟耗时（毫秒）。
    pub rescue_ms: f64,
}

impl LazyLoadStats {
    /// 返回全部懒加载总次数。
    pub fn total_loads(&self) -> u64 {
        self.sparse_fine_loads
            .saturating_add(self.coarse_loads)
            .saturating_add(self.rescue_loads)
    }

    /// 返回全部懒加载累计墙钟耗时（毫秒）。
    pub fn total_ms(&self) -> f64 {
        self.sparse_fine_ms + self.coarse_ms + self.rescue_ms
    }
}

/// Template-match Teyvat minimap localizer backed by `0.5x` sparse LZ4 tiles.
pub struct TeyvatMiniMapLocalizer {
    map_dir: PathBuf,
    config: MapLocConfig,
    preprocessor: MiniMapPreprocessor,
    layers: Vec<TemplateMapLayer>,
    /// 1024×1024 世界坐标空间均匀网格，用于局部追踪时 O(1) 查询重叠图层。
    spatial_grid: HashMap<(i32, i32), Vec<usize>>,
    /// 预分区层级列表（0=MapBack_*, 1=其他地表, 2=LayeredMap_*），避免全局扫描时重复过滤。
    tier_layers: [Vec<usize>; 3],
    prev_layer_idx: Option<usize>,
    /// 待外层运动学滤波确认提交的图层索引，避免错配帧提前污染下次局部追踪。
    pending_layer_idx: Option<usize>,
    /// 16 瓦片 LRU 解压缓存。
    tile_cache: TileCache,
    /// 惰性 `0.5x` 稀疏灰度图层 LRU 队列（队头最久未用，队尾最新）。
    sparse_lru: VecDeque<usize>,
    /// 惰性 `0.2x` 粗匹配器 LRU 队列（仅包含可淘汰的大图层）。
    coarse_lru: VecDeque<usize>,
    /// 惰性 `MapBack_*` 救援索引 LRU 队列。
    rescue_lru: VecDeque<usize>,
    /// 精匹配复用的 ≤ 150×150 ROI 缓冲区。
    exact_roi_buf: Mat,
    /// 局部/全局旋转缩放救援复用的 `0.5x` ROI 缓冲区。
    rescue_roi_buf: Mat,
    /// 纯 Rust 精匹配与 ICIA 复用的零分配工作区。
    exact_scratch: ExactMatchScratch,
    /// 纯 Rust 粗匹配（单帧追踪/局部扫描）复用的零分配工作区。
    rough_scratch: RoughScanWorkerScratch,
    /// 全局扫描复用的轻量级持久化线程池（按需惰性启动，`Drop` 自动回收）。
    scan_pool: ScanWorkerPool,
    /// 并行扫描各工作线程复用的零分配工作区（索引与 `worker_id` 一一对应）。
    scan_scratches: Vec<Mutex<RoughScanWorkerScratch>>,
    /// 复用的 `130×130` / `52×52` / `26×26` 模板缩放缓冲（消除每帧 OpenCV `Mat` 堆分配）。
    exact_130_bgr_buf: Mat,
    exact_130_mk_avg_buf: Mat,
    exact_130_mk_buf: Mat,
    rough_52_bgr_buf: Mat,
    rough_52_mk_avg_buf: Mat,
    rough_52_mk_buf: Mat,
    pyr_26_bgr_buf: Mat,
    pyr_26_mk_avg_buf: Mat,
    pyr_26_mk_buf: Mat,

    /// `BinaryFeatureIndex` 检索复用缓冲区。
    rescue_kps_scratch: BinaryMatchScratch,
    /// 懒加载累计统计（冷加载与稳态分桶诊断）。
    lazy_stats: LazyLoadStats,
}

impl TeyvatMiniMapLocalizer {
    /// 使用默认 `Balanced` 预设创建定位器，并按给定 `load_scope` 覆盖图层加载范围。
    pub fn new(
        map_dir: impl AsRef<Path>,
        load_scope: LayerLoadScope,
    ) -> Result<Self, CvError> {
        let mut config = MapLocConfig::default();
        config.load_scope = load_scope;
        Self::with_config(map_dir, config)
    }

    /// 使用显式 [`MapLocConfig`] 创建定位器。
    pub fn with_config(
        map_dir: impl AsRef<Path>,
        config: MapLocConfig,
    ) -> Result<Self, CvError> {
        let max_workers = config.max_scan_workers.max(1);
        Ok(Self {
            map_dir: map_dir.as_ref().to_path_buf(),
            config,
            preprocessor: MiniMapPreprocessor::new()?,
            layers: Vec::new(),
            spatial_grid: HashMap::new(),
            tier_layers: [Vec::new(), Vec::new(), Vec::new()],
            prev_layer_idx: None,
            pending_layer_idx: None,
            tile_cache: TileCache::default(),
            sparse_lru: VecDeque::new(),
            coarse_lru: VecDeque::new(),
            rescue_lru: VecDeque::new(),
            exact_roi_buf: Mat::default(),
            rescue_roi_buf: Mat::default(),
            exact_scratch: ExactMatchScratch::default(),
            rough_scratch: RoughScanWorkerScratch::default(),
            scan_pool: ScanWorkerPool::new(max_workers),
            scan_scratches: Vec::new(),
            exact_130_bgr_buf: Mat::default(),
            exact_130_mk_avg_buf: Mat::default(),
            exact_130_mk_buf: Mat::default(),
            rough_52_bgr_buf: Mat::default(),
            rough_52_mk_avg_buf: Mat::default(),
            rough_52_mk_buf: Mat::default(),
            pyr_26_bgr_buf: Mat::default(),
            pyr_26_mk_avg_buf: Mat::default(),
            pyr_26_mk_buf: Mat::default(),

            rescue_kps_scratch: BinaryMatchScratch::default(),
            lazy_stats: LazyLoadStats::default(),
        })
    }

    /// 返回累计懒加载统计（用于区分冷懒加载帧与稳态扫描帧）。
    pub fn lazy_load_stats(&self) -> LazyLoadStats {
        self.lazy_stats
    }

    /// 重置累计懒加载统计。
    pub fn reset_lazy_load_stats(&mut self) {
        self.lazy_stats = LazyLoadStats::default();
    }

    /// 返回当前生效的 [`MapLocConfig`]。
    pub fn config(&self) -> &MapLocConfig {
        &self.config
    }

    /// 动态更新定位器配置：即时同步线程池上限、Tier0 FFT 缓存启停及各项 LRU 预算。
    pub fn set_config(&mut self, config: MapLocConfig) {
        self.config = config;
        self.scan_pool
            .set_max_workers(self.config.max_scan_workers.max(1));
        if !self.config.tier0_fft_cache {
            for layer in &mut self.layers {
                layer.cached_pyr_zncc = None;
            }
        } else if !self.layers.is_empty() {
            self.ensure_tier0_fft_cache();
        }
        self.trim_sparse_lru(None);
        self.trim_coarse_lru(None);
        self.trim_rescue_lru(None);
    }

    /// 为尚未缓存的 Tier0 `MapBack_*` `0.1x` 图层构建 [`CachedMapZncc`]。
    fn ensure_tier0_fft_cache(&mut self) {
        if !self.config.tier0_fft_cache {
            return;
        }
        let tier0 = self.tier_layers[0].clone();
        for idx in tier0 {
            let layer = &mut self.layers[idx];
            if layer.cached_pyr_zncc.is_none()
                && let Some(pm) = layer.pyramid_matcher.as_ref()
            {
                layer.cached_pyr_zncc = build_tier0_cached_zncc(pm);
            }
        }
    }

    /// 按当前预算裁剪 `sparse_lru`；`keep_idx` 为 `Some` 时至少保留当前查询图层。
    fn trim_sparse_lru(&mut self, keep_idx: Option<usize>) {
        let budget = self.config.sparse_fine_budget_bytes;
        let min_len = usize::from(keep_idx.is_some());
        let mut total_bytes = self.sparse_arena_bytes();
        while total_bytes > budget && self.sparse_lru.len() > min_len {
            let Some(evict) = self.sparse_lru.pop_front() else {
                break;
            };
            if keep_idx == Some(evict) {
                self.sparse_lru.push_back(evict);
                continue;
            }
            if let Some(removed) = self.layers[evict].sparse_fine.take() {
                total_bytes = total_bytes.saturating_sub(removed.compressed_bytes());
            }
        }
    }

    /// 按当前预算裁剪 `coarse_lru`；`keep_idx` 为 `Some` 时至少保留当前查询图层。
    fn trim_coarse_lru(&mut self, keep_idx: Option<usize>) {
        let budget = self.config.coarse_budget_bytes;
        let min_len = usize::from(keep_idx.is_some());
        let mut total_bytes: usize = self
            .coarse_lru
            .iter()
            .filter_map(|&idx| self.layers[idx].coarse_matcher.as_ref())
            .map(|m| {
                (m.width().max(0) as usize)
                    * (m.height().max(0) as usize)
                    * m.source.len()
            })
            .sum();
        while total_bytes > budget && self.coarse_lru.len() > min_len {
            let Some(evict) = self.coarse_lru.pop_front() else {
                break;
            };
            if keep_idx == Some(evict) {
                self.coarse_lru.push_back(evict);
                continue;
            }
            if let Some(removed) = self.layers[evict].coarse_matcher.take() {
                let b = (removed.width().max(0) as usize)
                    * (removed.height().max(0) as usize)
                    * removed.source.len();
                total_bytes = total_bytes.saturating_sub(b);
            }
        }
    }

    /// 按当前层数上限裁剪 `rescue_lru`；`keep_idx` 为 `Some` 时跳过刚构建的图层。
    fn trim_rescue_lru(&mut self, keep_idx: Option<usize>) {
        let max_layers = self.config.rescue_max_layers;
        while self.rescue_lru.len() > max_layers {
            let Some(evict) = self.rescue_lru.pop_front() else {
                break;
            };
            if keep_idx == Some(evict) {
                self.rescue_lru.push_back(evict);
                break;
            }
            self.layers[evict].fast_rescue_index = None;
            self.layers[evict].fast_rescue_attempted = false;
        }
    }

    /// 返回互不重叠的分项内存统计。
    pub fn memory_stats(&self) -> MapMemoryStats {
        let mut stats = MapMemoryStats::default();
        for layer in &self.layers {
            if let Some(pm) = layer.pyramid_matcher.as_ref() {
                stats.pyramid_bytes += (pm.width().max(0) as usize)
                    * (pm.height().max(0) as usize)
                    * pm.source.len();
            }
            if let Some(cm) = layer.coarse_matcher.as_ref() {
                stats.coarse_bytes += (cm.width().max(0) as usize)
                    * (cm.height().max(0) as usize)
                    * cm.source.len();
            }
            if let Some(planes) = layer.small_coarse_planes.as_ref() {
                stats.coarse_bytes += planes.iter().map(|p| p.len()).sum::<usize>();
            }
            if let Some(sf) = layer.sparse_fine.as_ref() {
                stats.sparse_fine_bytes += sf.compressed_bytes();
            }
            if let Some(idx) = layer.fast_rescue_index.as_ref() {
                stats.rescue_bytes += estimate_binary_feature_index_bytes(idx);
            }
            if let Some(cached) = layer.cached_pyr_zncc.as_ref() {
                stats.tier0_fft_cache_bytes += cached.memory_bytes();
            }
        }
        let tile_px = crate::sparse_tile::TILE_SIZE.max(0) as usize;
        stats.tile_cache_bytes = self.tile_cache.len() * tile_px * tile_px;
        stats
    }

    /// 外层运动学滤波接受本帧观测后显式提交图层索引。
    pub fn commit_last_layer(&mut self) {
        if let Some(idx) = self.pending_layer_idx.take() {
            self.prev_layer_idx = Some(idx);
        }
    }

    /// 重置局部图层追踪记忆（例如传送后或连续拒收后）。
    pub fn reset_last_layer(&mut self) {
        self.pending_layer_idx = None;
        self.prev_layer_idx = None;
    }

    pub fn loaded_layer_count(&self) -> usize {
        self.layers.len()
    }

    pub fn sparse_arena_bytes(&self) -> usize {
        self.layers
            .iter()
            .filter_map(|l| l.sparse_fine.as_ref())
            .map(|s| s.compressed_bytes())
            .sum()
    }

    /// 返回全部已驻留图层粗匹配彩色图（`0.2x` 已加载层与常驻 `0.1x` 金字塔）的常驻字节数。
    pub fn coarse_bytes(&self) -> usize {
        self.layers
            .iter()
            .map(|l| {
                let c_bytes = l.coarse_matcher.as_ref().map_or(0, |cm| {
                    (cm.width().max(0) as usize)
                        * (cm.height().max(0) as usize)
                        * cm.source.len()
                });
                let p_bytes = l.pyramid_matcher.as_ref().map_or(0, |pm| {
                    (pm.width().max(0) as usize)
                        * (pm.height().max(0) as usize)
                        * pm.source.len()
                });
                c_bytes + p_bytes
            })
            .sum()
    }

    /// 按需加载并 LRU 缓存指定图层的 `0.5x` 稀疏灰度瓦片地图。
    fn ensure_sparse_fine_loaded(&mut self, layer_idx: usize) -> Result<(), CvError> {
        if self.layers[layer_idx].sparse_fine.is_some() {
            touch_lru(&mut self.sparse_lru, layer_idx);
            return Ok(());
        }
        let t0 = Instant::now();
        let gray_path = self.layers[layer_idx].gray_path.clone();
        let gray_mat = imread(&*gray_path.to_string_lossy(), IMREAD_GRAYSCALE)?;
        if gray_mat.empty() {
            return Err(CvError::InvalidImage(format!(
                "无法按需加载灰度底图: {}",
                gray_path.display()
            )));
        }
        let gray_size = (gray_mat.cols(), gray_mat.rows());
        let half_w = (gray_size.0 / 2).max(1);
        let half_h = (gray_size.1 / 2).max(1);
        let mut half_gray = Mat::default();
        imgproc::resize(
            &gray_mat,
            &mut half_gray,
            Size::new(half_w, half_h),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        drop(gray_mat);
        let sparse = SparseTileGrayMap::from_gray_mat(&half_gray, 0)?;
        self.layers[layer_idx].gray_size = gray_size;
        self.layers[layer_idx].sparse_fine = Some(sparse);
        touch_lru(&mut self.sparse_lru, layer_idx);
        self.trim_sparse_lru(Some(layer_idx));
        self.lazy_stats.sparse_fine_loads += 1;
        self.lazy_stats.sparse_fine_ms += t0.elapsed().as_secs_f64() * 1000.0;
        Ok(())
    }

    /// 按需加载并 LRU 缓存指定图层的 `0.2x` `coarse_matcher`（无 `0.1x` 金字塔的小图层常驻不淘汰）。
    fn ensure_coarse_loaded(&mut self, layer_idx: usize) -> Result<(), CvError> {
        if self.layers[layer_idx].coarse_matcher.is_some() {
            if self.layers[layer_idx].pyramid_matcher.is_some() {
                touch_lru(&mut self.coarse_lru, layer_idx);
            }
            return Ok(());
        }
        let t0 = Instant::now();
        let color_path = self.layers[layer_idx].color_path.clone();
        let color_mat = imread(&*color_path.to_string_lossy(), IMREAD_COLOR)?;
        if color_mat.empty() {
            return Err(CvError::InvalidImage(format!(
                "无法按需加载彩色底图: {}",
                color_path.display()
            )));
        }
        let (cm, small_planes) = build_coarse_matcher_from_mat(&color_mat)?;
        self.layers[layer_idx].coarse_matcher = Some(cm);
        if small_planes.is_some() {
            self.layers[layer_idx].small_coarse_planes = small_planes;
        }
        if self.layers[layer_idx].pyramid_matcher.is_some() {
            touch_lru(&mut self.coarse_lru, layer_idx);
            self.trim_coarse_lru(Some(layer_idx));
        }
        self.lazy_stats.coarse_loads += 1;
        self.lazy_stats.coarse_ms += t0.elapsed().as_secs_f64() * 1000.0;
        Ok(())
    }

    /// 并行批量构建缺失的 `MapBack_*` FAST-9 + rBRIEF 救援索引：
    /// 1. 复用已驻留的 `sparse_fine`（LZ4 解压约 10ms，彻底跳过 1.0x WebP 解码）；
    /// 2. 未命中 `sparse_fine` 时单次解码 `1.0x` 灰度图，在预算充足时同 pass 顺带构建 `sparse_fine`；
    /// 3. 通过持久化 `ScanWorkerPool` 按 LPT（面积降序）并发构建，消除单线程 3.6–4.8s 尖峰；
    /// 4. 严格尊重 `rescue_max_layers` 常驻上限：超出上限但在本批次内构建的索引通过返回值供当帧临时匹配，
    ///    保证低内存档位也保持 100% 救援召回率且不留多余常驻内存。
    fn ensure_fast_rescue_batch_loaded(
        &mut self,
        indices: &[usize],
    ) -> HashMap<usize, BinaryFeatureIndex> {
        let mut transient = HashMap::new();
        let max_layers = self.config.rescue_max_layers;
        if max_layers == 0 || indices.is_empty() {
            return transient;
        }
        let mut pending: Vec<usize> = Vec::new();
        for &idx in indices {
            let layer = &self.layers[idx];
            if !layer.layer_id.starts_with("MapBack_") {
                continue;
            }
            if layer.fast_rescue_index.is_some() {
                touch_lru(&mut self.rescue_lru, idx);
                continue;
            }
            if layer.fast_rescue_attempted {
                continue;
            }
            pending.push(idx);
        }
        if pending.is_empty() {
            return transient;
        }
        // LPT：按粗图面积降序派发，避免最大分片落入并行长尾。
        pending.sort_by_key(|&idx| {
            let l = &self.layers[idx];
            std::cmp::Reverse((l.coarse_size.0 as u64) * (l.coarse_size.1 as u64))
        });
        for &idx in &pending {
            self.layers[idx].fast_rescue_attempted = true;
        }

        let t0 = Instant::now();
        let also_build_sparse = self.config.sparse_fine_budget_bytes >= 16 * 1024 * 1024;
        let cpu_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let workers = cpu_count
            .clamp(1, self.config.max_scan_workers.max(1))
            .min(pending.len());

        struct RescueBuildItem {
            idx: usize,
            index: Option<BinaryFeatureIndex>,
            sparse: Option<(SparseTileGrayMap, (i32, i32))>,
            reused_sparse: bool,
        }

        let build_one = |layers: &[TemplateMapLayer],
                         idx: usize,
                         half_buf: &mut Mat,
                         tile_cache: &mut TileCache|
         -> RescueBuildItem {
            let layer = &layers[idx];
            // 优先从已缓存的 0.5x sparse_fine 无损解压，彻底跳过 1.0x WebP 解码。
            let (hw_i, hh_i, sparse_out, reused_sparse) =
                if let Some(sf) = layer.sparse_fine.as_ref() {
                    let roi = Rect::new(0, 0, sf.width, sf.height);
                    if sf.extract_roi_into(idx, roi, half_buf, tile_cache).is_ok() {
                        (sf.width, sf.height, None, true)
                    } else {
                        return RescueBuildItem {
                            idx,
                            index: None,
                            sparse: None,
                            reused_sparse: false,
                        };
                    }
                } else {
                    let Ok(gray_mat) = imread(&*layer.gray_path.to_string_lossy(), IMREAD_GRAYSCALE)
                    else {
                        return RescueBuildItem {
                            idx,
                            index: None,
                            sparse: None,
                            reused_sparse: false,
                        };
                    };
                    if gray_mat.empty() {
                        return RescueBuildItem {
                            idx,
                            index: None,
                            sparse: None,
                            reused_sparse: false,
                        };
                    }
                    let gray_size = (gray_mat.cols(), gray_mat.rows());
                    let hw_i = (gray_size.0 / 2).max(1);
                    let hh_i = (gray_size.1 / 2).max(1);
                    if hw_i < 96 || hh_i < 96 {
                        return RescueBuildItem {
                            idx,
                            index: None,
                            sparse: None,
                            reused_sparse: false,
                        };
                    }
                    if imgproc::resize(
                        &gray_mat,
                        half_buf,
                        Size::new(hw_i, hh_i),
                        0.0,
                        0.0,
                        INTER_AREA,
                    )
                    .is_err()
                    {
                        return RescueBuildItem {
                            idx,
                            index: None,
                            sparse: None,
                            reused_sparse: false,
                        };
                    }
                    drop(gray_mat);
                    let built_sparse = if also_build_sparse {
                        SparseTileGrayMap::from_gray_mat(half_buf, 0)
                            .ok()
                            .map(|sf| (sf, gray_size))
                    } else {
                        None
                    };
                    (hw_i, hh_i, built_sparse, false)
                };

            if hw_i < 96 || hh_i < 96 {
                return RescueBuildItem {
                    idx,
                    index: None,
                    sparse: sparse_out,
                    reused_sparse,
                };
            }
            let hw = hw_i as usize;
            let hh = hh_i as usize;
            let half_contig;
            let half_ref = if half_buf.is_continuous() {
                &*half_buf
            } else {
                match half_buf.try_clone() {
                    Ok(c) => {
                        half_contig = c;
                        &half_contig
                    }
                    Err(_) => {
                        return RescueBuildItem {
                            idx,
                            index: None,
                            sparse: sparse_out,
                            reused_sparse,
                        };
                    }
                }
            };
            let built_index = if let Ok(bytes) = half_ref.data_bytes()
                && bytes.len() >= hw * hh
                && let Ok(kps) =
                    extract_fast_features(&bytes[..hw * hh], hw, hh, hw, None, 10, 12_000)
            {
                let index = BinaryFeatureIndex::build(kps, hw, hh);
                if index.is_empty() { None } else { Some(index) }
            } else {
                None
            };
            RescueBuildItem {
                idx,
                index: built_index,
                sparse: sparse_out,
                reused_sparse,
            }
        };

        let mut results: Vec<RescueBuildItem> = Vec::with_capacity(pending.len());
        if workers <= 1 {
            let mut half_buf = Mat::default();
            let mut local_cache = TileCache::new(1);
            for &idx in &pending {
                results.push(build_one(&self.layers, idx, &mut half_buf, &mut local_cache));
            }
        } else {
            let _ocv_guard = OpenCvSingleThreadGuard::enter(workers);
            let next = AtomicUsize::new(0);
            let worker_outs: Vec<Mutex<Vec<RescueBuildItem>>> =
                (0..workers).map(|_| Mutex::new(Vec::new())).collect();
            let next_ref = &next;
            let outs_ref = &worker_outs;
            let pending_ref = &pending;
            let layers_ref = &self.layers;
            let len = pending.len();
            self.scan_pool.execute(workers, |wid| {
                let mut local_out = Vec::new();
                let mut half_buf = Mat::default();
                let mut local_cache = TileCache::new(1);
                loop {
                    let ti = next_ref.fetch_add(1, Ordering::Relaxed);
                    if ti >= len {
                        break;
                    }
                    let idx = pending_ref[ti];
                    local_out.push(build_one(layers_ref, idx, &mut half_buf, &mut local_cache));
                }
                if !local_out.is_empty() {
                    let mut g = match outs_ref[wid].lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    *g = local_out;
                }
            });
            for slot in worker_outs {
                results.extend(slot.into_inner().unwrap_or_else(|e| e.into_inner()));
            }
        }

        let pending_set: HashSet<usize> = pending.iter().copied().collect();
        let mut reused_count = 0u64;
        let mut built_count = 0u64;
        let mut touched_sparse = false;
        for item in results {
            built_count += 1;
            if item.reused_sparse {
                reused_count += 1;
            }
            if let Some((sf, gray_size)) = item.sparse
                && self.layers[item.idx].sparse_fine.is_none()
            {
                self.layers[item.idx].gray_size = gray_size;
                self.layers[item.idx].sparse_fine = Some(sf);
                touch_lru(&mut self.sparse_lru, item.idx);
                touched_sparse = true;
            }
            if let Some(index) = item.index {
                self.layers[item.idx].fast_rescue_index = Some(index);
                touch_lru(&mut self.rescue_lru, item.idx);
                while self.rescue_lru.len() > max_layers {
                    let Some(evict) = self.rescue_lru.pop_front() else {
                        break;
                    };
                    if evict == item.idx {
                        self.rescue_lru.push_back(evict);
                        break;
                    }
                    if let Some(removed) = self.layers[evict].fast_rescue_index.take() {
                        self.layers[evict].fast_rescue_attempted = false;
                        if pending_set.contains(&evict) {
                            transient.insert(evict, removed);
                        }
                    }
                }
            }
        }
        if touched_sparse {
            self.trim_sparse_lru(None);
        }
        self.lazy_stats.rescue_loads += built_count;
        self.lazy_stats.rescue_reused_sparse += reused_count;
        self.lazy_stats.rescue_ms += t0.elapsed().as_secs_f64() * 1000.0;
        transient
    }

    /// 返回动态缓存字节数（`coarse_bytes + rescue_bytes + tile_cache_bytes + tier0_fft_cache_bytes`）。
    ///
    /// 若需区分各互不重叠分项（包括常驻 `0.1x` `pyramid_bytes` 与 `0.5x` `sparse_fine_bytes`），请使用 [`Self::memory_stats`]。
    pub fn cache_bytes(&self) -> usize {
        let stats = self.memory_stats();
        stats
            .coarse_bytes
            .saturating_add(stats.rescue_bytes)
            .saturating_add(stats.tile_cache_bytes)
            .saturating_add(stats.tier0_fft_cache_bytes)
    }

    pub fn has_layer(&self, layer_id: &str) -> bool {
        self.layers.iter().any(|l| l.layer_id == layer_id)
    }

    fn overlapping_layers(&self, world_pos: (f32, f32), radius: f32) -> Vec<usize> {
        if !world_pos.0.is_finite()
            || !world_pos.1.is_finite()
            || !radius.is_finite()
            || world_pos.0.abs() > 1e6
            || world_pos.1.abs() > 1e6
        {
            return Vec::new();
        }
        let min_cx = ((world_pos.0 - radius) / SPATIAL_CELL_SIZE).floor() as i32;
        let max_cx = ((world_pos.0 + radius) / SPATIAL_CELL_SIZE).floor() as i32;
        let min_cy = ((world_pos.1 - radius) / SPATIAL_CELL_SIZE).floor() as i32;
        let max_cy = ((world_pos.1 + radius) / SPATIAL_CELL_SIZE).floor() as i32;
        let mut out = Vec::new();
        for cy in min_cy..=max_cy {
            for cx in min_cx..=max_cx {
                if let Some(indices) = self.spatial_grid.get(&(cx, cy)) {
                    for &idx in indices {
                        if !out.contains(&idx) {
                            out.push(idx);
                        }
                    }
                }
            }
        }
        out
    }

    fn run_exact_match_for_layer(
        &mut self,
        layer_idx: usize,
        exact_tpl: &PreparedZnccTemplate,
        exact_gray_source: &mut ExactGraySource<'_>,
        rough_world: (f32, f32),
        search_radius: i32,
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        self.ensure_sparse_fine_loaded(layer_idx)?;
        self.ensure_coarse_loaded(layer_idx)?;
        self.layers[layer_idx].exact_match(
            layer_idx,
            &mut self.tile_cache,
            &mut self.exact_roi_buf,
            exact_tpl,
            exact_gray_source,
            rough_world,
            search_radius,
        )
    }

    /// Returns `false` for solid black/white/loading frames whose minimap has virtually no variance.
    ///
    /// 注意：不再使用圆内亮度分位（如 `p5 > 120`）过滤白屏淡出帧，否则至冬等高亮雪地小地图
    /// （实测 `p5 = 147, std = 23.97`）会被误判为白屏并静默丢弃。
    /// 传送/加载/淡出过渡帧统一由上层检测左上角派蒙按钮可见性进行过滤。
    pub(crate) fn has_terrain_contrast(minimap_bgr: &Mat) -> bool {
        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        if let Err(e) = core::mean_std_dev(minimap_bgr, &mut mean, &mut stddev, &core::no_array()) {
            tracing::debug!(target: "bgi::vision", error = %e, "has_terrain_contrast mean_std_dev failed");
            return true;
        }
        stddev[0].max(stddev[1]).max(stddev[2]) >= 4.0
    }

    /// 零拷贝视图入口：检查小地图是否具备最基本地形方差。
    pub fn has_terrain_contrast_view(minimap: crate::ImageView<'_>) -> Result<bool, CvError> {
        crate::with_mat_view(minimap, |m| Ok(Self::has_terrain_contrast(m)))
    }

    fn should_load_manifest(file_name: &str, scope: LayerLoadScope) -> bool {
        match scope {
            LayerLoadScope::AllLayers => true,
            LayerLoadScope::SurfaceOnly => {
                let lower = file_name.to_ascii_lowercase();
                !lower.contains("layer_map") && !lower.contains("layers")
            }
        }
    }

    /// Loads map layer manifests in `self.map_dir` (including `mapback*`, `city*`, `path_map*`,
    /// `layer_map*`, and `template_match_studio_*.json`) on demand.
    pub fn ensure_loaded(&mut self) -> Result<(), CvError> {
        let never = AtomicBool::new(false);
        let _ = self.ensure_loaded_cancellable(&never)?;
        Ok(())
    }

    /// 可取消的同步加载：每加载完一层前检查 `cancel`。
    /// 返回 `Ok(true)` 表示加载完成，`Ok(false)` 表示中途被取消（内部状态已重置为空）。
    pub fn ensure_loaded_cancellable(&mut self, cancel: &AtomicBool) -> Result<bool, CvError> {
        if !self.layers.is_empty() {
            return Ok(true);
        }
        self.tile_cache.clear();
        self.spatial_grid.clear();
        self.tier_layers = [Vec::new(), Vec::new(), Vec::new()];

        let mut loaded = Vec::new();
        let mut seen_layer_ids = HashSet::new();
        let entries = fs::read_dir(&self.map_dir)?;
        let mut manifests: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| Self::should_load_manifest(n, self.config.load_scope))
            })
            .collect();
        manifests.sort();

        struct LayerLoadJob {
            item: LayerManifestItem,
            color_path: PathBuf,
            gray_path: PathBuf,
        }

        let mut jobs = Vec::new();
        let mut skipped_missing = 0usize;
        for json_path in manifests {
            let text = fs::read_to_string(&json_path)?;
            let items = match serde_json::from_str::<Vec<LayerManifestItem>>(&text) {
                Ok(items) => items,
                Err(e) => {
                    tracing::warn!(
                        target: "bgi::vision",
                        path = %json_path.display(),
                        error = %e,
                        "skipping malformed map layer manifest"
                    );
                    continue;
                }
            };
            for item in items {
                if cancel.load(Ordering::Relaxed) {
                    self.tile_cache.clear();
                    self.spatial_grid.clear();
                    self.tier_layers = [Vec::new(), Vec::new(), Vec::new()];
                    return Ok(false);
                }
                if self.config.load_scope == LayerLoadScope::SurfaceOnly
                    && (item.floor != 0 || item.layer_id.starts_with("LayeredMap_"))
                {
                    continue;
                }
                if !seen_layer_ids.insert(item.layer_id.clone()) {
                    continue;
                }
                let color_name = format!("{}_color.webp", item.layer_id);
                let gray_name = format!(
                    "{}_gray.{}",
                    item.layer_id,
                    if item.is_over_size { "png" } else { "webp" }
                );
                crate::assets::validate_relative_path(&color_name)
                    .map_err(|e| CvError::InvalidImage(e.to_string()))?;
                crate::assets::validate_relative_path(&gray_name)
                    .map_err(|e| CvError::InvalidImage(e.to_string()))?;
                let color_path = self.map_dir.join(&color_name);
                let gray_path = self.map_dir.join(&gray_name);
                if !color_path.exists() || !gray_path.exists() {
                    skipped_missing += 1;
                    tracing::debug!(
                        target: "bgi::vision",
                        layer_id = %item.layer_id,
                        color_exists = color_path.exists(),
                        gray_exists = gray_path.exists(),
                        "skipping map layer with missing image asset"
                    );
                    continue;
                }
                jobs.push(LayerLoadJob {
                    item,
                    color_path,
                    gray_path,
                });
            }
        }
        if skipped_missing > 0 {
            tracing::warn!(
                target: "bgi::vision",
                skipped_missing,
                map_dir = %self.map_dir.display(),
                "skipped map layers with missing color/gray image files"
            );
        }

        let build_tier0_fft = self.config.tier0_fft_cache;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 2)
            .min(jobs.len().max(1));
        let next_idx = AtomicUsize::new(0);
        let worker_errors = std::sync::Mutex::new(None::<CvError>);
        let results: Vec<std::sync::Mutex<Option<TemplateMapLayer>>> =
            (0..jobs.len()).map(|_| std::sync::Mutex::new(None)).collect();

        let load_one = |job: &LayerLoadJob| -> Result<Option<TemplateMapLayer>, CvError> {
            let color_mat = imread(&*job.color_path.to_string_lossy(), IMREAD_COLOR)?;
            if color_mat.empty() {
                tracing::warn!(
                    target: "bgi::vision",
                    layer_id = %job.item.layer_id,
                    path = %job.color_path.display(),
                    "skipping map layer with empty color image"
                );
                return Ok(None);
            }
            // 仅读取灰度图头尺寸，避免启动阶段解码全部 351 张灰度大图（峰值内存大幅降低）。
            let gray_size = match read_image_dimensions(&job.gray_path) {
                Some(sz) => sz,
                None => {
                    let gray_mat = imread(&*job.gray_path.to_string_lossy(), IMREAD_GRAYSCALE)?;
                    if gray_mat.empty() {
                        tracing::warn!(
                            target: "bgi::vision",
                            layer_id = %job.item.layer_id,
                            path = %job.gray_path.display(),
                            "skipping map layer with empty gray image"
                        );
                        return Ok(None);
                    }
                    (gray_mat.cols(), gray_mat.rows())
                }
            };
            let cw = color_mat.cols().max(0) as usize;
            let ch = color_mat.rows().max(0) as usize;
            let is_mapback = job.item.layer_id.starts_with("MapBack_");
            let pyramid_matcher = if (is_mapback
                && color_mat.cols() >= PYR_ROUGH_SIZE * 2
                && color_mat.rows() >= PYR_ROUGH_SIZE * 2)
                || (!is_mapback && color_mat.cols() >= 80 && color_mat.rows() >= 80)
            {
                let mut pyr_color = Mat::default();
                imgproc::resize(
                    &color_mat,
                    &mut pyr_color,
                    Size::new(color_mat.cols() / 2, color_mat.rows() / 2),
                    0.0,
                    0.0,
                    INTER_AREA,
                )?;
                FastZnccMatcher::new(&pyr_color, Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE)).ok()
            } else {
                None
            };
            let cached_pyr_zncc = if build_tier0_fft && is_mapback {
                pyramid_matcher.as_ref().and_then(build_tier0_cached_zncc)
            } else {
                None
            };
            // 若已构建轻量 0.1x 金字塔，0.2x coarse_matcher 改由 LRU 按需加载，显著压缩常驻内存；
            // 无金字塔的小图层（< 80px）体积极小，直接常驻以便并行扫描零锁访问。
            let (coarse_matcher, small_coarse_planes) = if pyramid_matcher.is_some() {
                (None, None)
            } else {
                let (cm, planes) = build_coarse_matcher_from_mat(&color_mat)?;
                (Some(cm), planes)
            };
            Ok(Some(TemplateMapLayer {
                layer_id: job.item.layer_id.clone(),
                floor: job.item.floor,
                scale: job.item.scale,
                left: job.item.left,
                top: job.item.top,
                color_path: job.color_path.clone(),
                gray_path: job.gray_path.clone(),
                coarse_matcher,
                coarse_size: (cw, ch),
                small_coarse_planes,
                pyramid_matcher,
                cached_pyr_zncc,
                fast_rescue_index: None,
                fast_rescue_attempted: false,
                sparse_fine: None,
                gray_size,
            }))
        };

        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    if cancel.load(Ordering::Relaxed)
                        || worker_errors.lock().unwrap().is_some()
                    {
                        break;
                    }
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= jobs.len() {
                        break;
                    }
                    match load_one(&jobs[i]) {
                        Ok(item) => {
                            *results[i].lock().unwrap() = item;
                        }
                        Err(e) => {
                            let mut g = worker_errors.lock().unwrap();
                            if g.is_none() {
                                *g = Some(e);
                            }
                            break;
                        }
                    }
                });
            }
        });

        if cancel.load(Ordering::Relaxed) {
            self.tile_cache.clear();
            self.spatial_grid.clear();
            self.tier_layers = [Vec::new(), Vec::new(), Vec::new()];
            return Ok(false);
        }
        if let Some(err) = worker_errors.into_inner().unwrap() {
            return Err(err);
        }

        for slot in results {
            if let Some(layer) = slot.into_inner().unwrap() {
                loaded.push(layer);
            }
        }

        if loaded.is_empty() {
            return Err(CvError::InvalidImage(format!(
                "目录 {:?} 中未找到有效地图模板资源",
                self.map_dir
            )));
        }

        let mut spatial_grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        let mut tier_layers: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for (idx, layer) in loaded.iter().enumerate() {
            tier_layers[layer.layer_tier() as usize].push(idx);
            let (min_cx, max_cx, min_cy, max_cy) = layer.world_cell_bounds();
            for cy in min_cy..=max_cy {
                for cx in min_cx..=max_cx {
                    spatial_grid.entry((cx, cy)).or_default().push(idx);
                }
            }
        }
        // 各层按粗图面积降序排列，层间并行扫描时大图优先启动，消除长尾木桶等待。
        for tier in &mut tier_layers {
            tier.sort_by_key(|&idx| {
                let l = &loaded[idx];
                std::cmp::Reverse((l.coarse_size.0 as u64) * (l.coarse_size.1 as u64))
            });
        }

        self.layers = loaded;
        self.spatial_grid = spatial_grid;
        self.tier_layers = tier_layers;
        self.sparse_lru.clear();
        self.coarse_lru.clear();
        self.rescue_lru.clear();
        Ok(true)
    }

    /// 零拷贝视图入口：执行提瓦特小地图定位（新数学定位引擎）。
    pub fn locate_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.locate_view_with_angle_prior(minimap, prev_game_pos, rank, None)
    }

    /// 零拷贝视图入口：附带可选视角角先验（度），在 `process2` 反混合前兜底低置信度错角（新数学定位引擎）。
    pub fn locate_view_with_angle_prior(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        Ok(self
            .locate_pose_view(minimap, prev_game_pos, rank, angle_prior)?
            .map(|p| p.base))
    }

    /// 零拷贝视图入口：执行提瓦特小地图全位姿定位（返回位置、楼层、视角朝向、角色朝向、地图缩放与旋转角）。
    pub fn locate_pose_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapPoseOutput>, CvError> {
        crate::with_mat_view(minimap, |m| {
            self.locate_pose_with_angle_prior(m, prev_game_pos, rank, angle_prior)
        })
    }

    /// 基线对比视图入口：保留原有 OpenCV `FastZnccMatcher` + `integral2` + `match_template` 流程。
    pub fn locate_baseline_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        crate::with_mat_view(minimap, |m| {
            self.locate_with_angle_prior_baseline(m, prev_game_pos, rank, angle_prior)
        })
    }

    #[cfg(test)]
    pub(crate) fn locate(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.locate_with_angle_prior(minimap_bgr, prev_game_pos, rank, None)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn locate_with_angle_prior(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        Ok(self
            .locate_pose_with_angle_prior(minimap_bgr, prev_game_pos, rank, angle_prior)?
            .map(|p| p.base))
    }

    fn compute_char_angle_from_mat(minimap_bgr: &Mat) -> Result<Option<f32>, CvError> {
        if minimap_bgr.empty() || minimap_bgr.depth() != core::CV_8U {
            return Ok(None);
        }
        let ch = minimap_bgr.channels();
        let format = match ch {
            3 => crate::ImageFormat::Bgr24,
            4 => crate::ImageFormat::Bgra32,
            _ => return Ok(None),
        };
        let rows = minimap_bgr.rows() as usize;
        let cols = minimap_bgr.cols() as usize;
        let stride = minimap_bgr.mat_step()[0];
        let row_bytes = cols * (ch as usize);
        if rows == 0 || cols == 0 || stride < row_bytes {
            return Ok(None);
        }
        let ptr = minimap_bgr.data();
        if ptr.is_null() {
            return Ok(None);
        }
        let data = unsafe { std::slice::from_raw_parts(ptr, (rows - 1) * stride + row_bytes) };
        let view = crate::ImageView::try_new(data, cols as u32, rows as u32, stride, format)
            .map_err(|e| CvError::InvalidImage(e.to_string()))?;
        compute_character_orientation_f32_view(view)
    }

    fn mat_to_contiguous_u8_slice(m: &Mat, expected_len: usize) -> Result<Vec<u8>, CvError> {
        if m.is_continuous() {
            Ok(m.data_bytes()?[..expected_len].to_vec())
        } else {
            let c = m.try_clone()?;
            Ok(c.data_bytes()?[..expected_len].to_vec())
        }
    }

    /// 剪枝至能量最高的前 2 个有效通道（并重新归一化权重）：
    /// 粗匹配仅保留能量最高的 2 个通道（减少 33% 通道相关性开销），
    /// 精匹配 `0.5x` 仍保持全 3 通道高精度。
    fn prune_prepared_to_top2(mut tpl: PreparedZnccTemplate) -> PreparedZnccTemplate {
        if tpl.active_channels.len() > 2 {
            if let Some((min_i, _)) = tpl
                .active_channels
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.1.total_cmp(&b.1.1))
            {
                tpl.active_channels.remove(min_i);
                let w_sum: f32 = tpl.active_channels.iter().map(|c| c.1).sum();
                if w_sum > 1e-6 {
                    let inv = 1.0 / w_sum;
                    for c in &mut tpl.active_channels {
                        c.1 *= inv;
                    }
                }
            }
        }
        tpl
    }

    fn prune_to_top2_channels(mut tpl: PackedZnccTemplate) -> PackedZnccTemplate {
        if tpl.unit_planes.len() > 2 {
            if let Some((min_i, _)) = tpl
                .unit_planes
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.1.total_cmp(&b.1.1))
            {
                let dropped_ch = tpl.unit_planes[min_i].0;
                tpl.unit_planes.remove(min_i);
                tpl.active_channels.retain(|c| c.channel_idx != dropped_ch);
                let w_sum: f32 = tpl.unit_planes.iter().map(|p| p.1).sum();
                if w_sum > 1e-6 {
                    let inv = 1.0 / w_sum;
                    for p in &mut tpl.unit_planes {
                        p.1 *= inv;
                    }
                    for c in &mut tpl.active_channels {
                        c.weight *= inv;
                    }
                }
            }
        }
        tpl
    }

    fn build_exact_bundle_fast(
        mini_bgr: &Mat,
        mask: &Mat,
        bgr_buf: &mut Mat,
        mk_avg_buf: &mut Mat,
        mk_buf: &mut Mat,
    ) -> Result<Option<ExactBundleFast>, CvError> {
        imgproc::resize(
            mini_bgr,
            bgr_buf,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::resize(
            mask,
            mk_avg_buf,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::threshold(mk_avg_buf, mk_buf, 254.0, 255.0, THRESH_BINARY)?;

        let w = EXACT_SIZE as usize;
        let h = EXACT_SIZE as usize;
        let bgr_u8 = Self::mat_to_contiguous_u8_slice(bgr_buf, w * h * 3)?;
        let mask_u8 = Self::mat_to_contiguous_u8_slice(mk_buf, w * h)?;
        let Some(packed) =
            PackedZnccTemplate::from_interleaved_bgr(&bgr_u8, w, h, w * 3, &mask_u8, w)?
        else {
            return Ok(None);
        };

        Ok(Some(ExactBundleFast {
            packed,
            bgr_u8,
            mask_u8,
            width: w,
            height: h,
            planes: None,
            gray_u8: None,
            gray_f32: None,
            icia: None,
            lazy_gray: None,
        }))
    }

    pub(crate) fn locate_pose_with_angle_prior(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapPoseOutput>, CvError> {
        if let Some((px, py)) = prev_game_pos
            && (!px.is_finite() || !py.is_finite() || px.abs() > 1e6 || py.abs() > 1e6)
        {
            return Ok(None);
        }
        self.ensure_loaded()?;
        let mut raw_mean = core::Scalar::default();
        let mut raw_stddev = core::Scalar::default();
        core::mean_std_dev(minimap_bgr, &mut raw_mean, &mut raw_stddev, &core::no_array())?;
        if raw_stddev[0].max(raw_stddev[1]).max(raw_stddev[2]) < 1.0 {
            return Ok(None);
        }
        let (mini_bgr, mask, cam_angle, cam_conf, used_camera_prior) = self
            .preprocessor
            .get_minimap_and_mask_with_prior(minimap_bgr, angle_prior)?;
        let mask = trim_minimap_mask_edges(&mask)?;

        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if max_stddev < 4.0 {
            return Ok(None);
        }

        let threshold = CONFIDENCE_THRESHOLDS[rank.min(CONFIDENCE_THRESHOLDS.len() - 1)];
        // 惰性构建的 0.5x 精匹配模板包（追踪快路径仅构造 PackedZnccTemplate，不构建 ICIA/灰度）
        let mut exact_bundle: Option<Option<ExactBundleFast>> = None;
        fn get_exact_bundle<'a>(
            bundle: &'a mut Option<Option<ExactBundleFast>>,
            mini_bgr: &Mat,
            mask: &Mat,
            bgr_buf: &mut Mat,
            mk_avg_buf: &mut Mat,
            mk_buf: &mut Mat,
        ) -> Result<Option<&'a mut ExactBundleFast>, CvError> {
            if bundle.is_none() {
                *bundle = Some(TeyvatMiniMapLocalizer::build_exact_bundle_fast(
                    mini_bgr, mask, bgr_buf, mk_avg_buf, mk_buf,
                )?);
            }
            Ok(bundle.as_mut().and_then(|opt| opt.as_mut()))
        }

        // 1. 追踪快路径（prev_game_pos = Some 且已知 prev_layer_idx）：
        //    直接在 0.5x 上按 radius = 8 px 构造 Brovey 全色锐化 ROI + direct_masked_zncc_window，
        //    若 ZNCC >= 0.84 则直接返回（跳过 PreparedIciaTemplate 与 ICIA），仅当 [0.78, 0.84) 时精修。
        if let Some(prev) = prev_game_pos
            && let Some(prev_idx) = self.prev_layer_idx
            && prev_idx < self.layers.len()
            && self.ensure_sparse_fine_loaded(prev_idx).is_ok()
            && self.ensure_coarse_loaded(prev_idx).is_ok()
            && let Some(eb) = get_exact_bundle(
                &mut exact_bundle,
                &mini_bgr,
                &mask,
                &mut self.exact_130_bgr_buf,
                &mut self.exact_130_mk_avg_buf,
                &mut self.exact_130_mk_buf,
            )?
        {
            if let Some(res) = self.layers[prev_idx].exact_match_fast(
                prev_idx,
                &mut self.tile_cache,
                &mut self.exact_roi_buf,
                &mut self.exact_scratch,
                eb,
                prev,
                EXACT_FAST_TRACK_RADIUS,
                0.58,
                FAST_TRACK_SKIP_ICIA_THRESH,
            )? && res.confidence >= FAST_TRACK_ZNCC_THRESH
                && res.confidence <= 1.0
            {
                let char_angle = Self::compute_char_angle_from_mat(minimap_bgr)?;
                self.pending_layer_idx = Some(prev_idx);
                return Ok(Some(MiniMapPoseOutput {
                    base: MiniMapMatchOutput {
                        game_x: res.world.0,
                        game_y: res.world.1,
                        confidence: res.confidence,
                        floor: self.layers[prev_idx].floor,
                        camera_angle: cam_angle,
                        camera_confidence: cam_conf,
                        used_camera_prior,
                    },
                    map_scale: res.map_scale,
                    map_rotation_deg: res.map_rotation_deg,
                    character_angle: char_angle,
                }));
            }
        }

        // 2. 构建 0.2x (52×52) 纯 Rust 粗匹配模板（复用 Mat 缓冲）
        imgproc::resize(
            &mini_bgr,
            &mut self.rough_52_bgr_buf,
            Size::new(ROUGH_SIZE, ROUGH_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::resize(
            &mask,
            &mut self.rough_52_mk_avg_buf,
            Size::new(ROUGH_SIZE, ROUGH_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::threshold(
            &self.rough_52_mk_avg_buf,
            &mut self.rough_52_mk_buf,
            254.0,
            255.0,
            THRESH_BINARY,
        )?;
        let rw = ROUGH_SIZE as usize;
        let rh = ROUGH_SIZE as usize;
        let rough_bgr_bytes =
            Self::mat_to_contiguous_u8_slice(&self.rough_52_bgr_buf, rw * rh * 3)?;
        let rough_mask_bytes =
            Self::mat_to_contiguous_u8_slice(&self.rough_52_mk_buf, rw * rh)?;
        let Some(rough_tpl_raw) = PackedZnccTemplate::from_interleaved_bgr(
            &rough_bgr_bytes,
            rw,
            rh,
            rw * 3,
            &rough_mask_bytes,
            rw,
        )?
        else {
            return Ok(None);
        };
        let rough_tpl = Self::prune_to_top2_channels(rough_tpl_raw);
        let Some(rough_cv_tpl_raw) =
            PreparedZnccTemplate::from_bgr(&self.rough_52_bgr_buf, &self.rough_52_mk_buf)?
        else {
            return Ok(None);
        };
        let rough_cv_tpl = Self::prune_prepared_to_top2(rough_cv_tpl_raw);

        let mut best_layer_idx = None;
        let mut best_pos = (0.0f32, 0.0f32);
        let mut best_rough_score = f64::NEG_INFINITY;
        let mut candidates: Vec<(usize, (f32, f32), f64)> = Vec::new();
        let mut record_candidate = |idx: usize, pos: (f32, f32), score: f64| {
            if score.is_finite() {
                candidates.push((idx, pos, score));
            }
        };
        let mut best_exact: Option<(usize, ExactPoseResult)> = None;
        let mut tier0_used_pyramid = false;
        let mut tried_fast_rescue = false;
        let mut tier0_scores: Vec<(usize, f64)> = Vec::new();

        let scan_layers_parallel_fast = |layers: &[TemplateMapLayer],
                                         indices: &[usize],
                                         max_workers: usize,
                                         pyr_cv_tpl: Option<&PreparedZnccTemplate>,
                                         pyr_packed_tpl: Option<&PackedZnccTemplate>,
                                         rough_cv_tpl: &PreparedZnccTemplate,
                                         rough_tpl: &PackedZnccTemplate,
                                         tier12_mode: bool,
                                         scan_pool: &mut ScanWorkerPool,
                                         scan_scratches: &mut Vec<Mutex<RoughScanWorkerScratch>>,
                                         single_scratch: &mut RoughScanWorkerScratch|
         -> Result<Vec<(usize, (f32, f32), f64, bool)>, CvError> {
            let len = indices.len();
            if len == 0 {
                return Ok(Vec::new());
            }
            let cpu_count = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4);
            let workers = cpu_count.clamp(1, max_workers.max(1)).min(len);
            if workers <= 1 {
                let mut out = Vec::with_capacity(len);
                for &idx in indices {
                    let (pos, score, used_pyr) = if tier12_mode {
                        layers[idx].rough_match_tier12_fast(
                            pyr_cv_tpl,
                            rough_cv_tpl,
                            rough_tpl,
                            single_scratch,
                        )?
                    } else if pyr_cv_tpl.is_some() || pyr_packed_tpl.is_some() {
                        let (p, s) = layers[idx].rough_match_global_pyramid_fast(
                            pyr_cv_tpl,
                            pyr_packed_tpl,
                            rough_cv_tpl,
                            rough_tpl,
                            single_scratch,
                        )?;
                        (p, s, true)
                    } else {
                        let (p, s) = layers[idx].rough_match_global_fast(
                            rough_cv_tpl,
                            rough_tpl,
                            single_scratch,
                        )?;
                        (p, s, false)
                    };
                    out.push((idx, pos, score, used_pyr));
                }
                return Ok(out);
            }

            if scan_scratches.len() < workers {
                scan_scratches.resize_with(workers, || {
                    Mutex::new(RoughScanWorkerScratch::default())
                });
            }
            let _ocv_guard = OpenCvSingleThreadGuard::enter(workers);
            let next = AtomicUsize::new(0);
            let has_err = AtomicBool::new(false);
            let worker_err = Mutex::new(None::<CvError>);
            let worker_outs: Vec<Mutex<Vec<(usize, (f32, f32), f64, bool)>>> =
                (0..workers).map(|_| Mutex::new(Vec::new())).collect();
            let scratches_slice = &scan_scratches[..workers];
            let next_ref = &next;
            let has_err_ref = &has_err;
            let err_ref = &worker_err;
            let outs_ref = &worker_outs;
            scan_pool.execute(workers, |wid| {
                let mut local_out = Vec::new();
                let mut scratch_guard = match scratches_slice[wid].lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                loop {
                    if has_err_ref.load(Ordering::Relaxed) {
                        break;
                    }
                    let ti = next_ref.fetch_add(1, Ordering::Relaxed);
                    if ti >= len {
                        break;
                    }
                    let idx = indices[ti];
                    let res = if tier12_mode {
                        layers[idx].rough_match_tier12_fast(
                            pyr_cv_tpl,
                            rough_cv_tpl,
                            rough_tpl,
                            &mut scratch_guard,
                        )
                    } else if pyr_cv_tpl.is_some() || pyr_packed_tpl.is_some() {
                        layers[idx]
                            .rough_match_global_pyramid_fast(
                                pyr_cv_tpl,
                                pyr_packed_tpl,
                                rough_cv_tpl,
                                rough_tpl,
                                &mut scratch_guard,
                            )
                            .map(|(p, s)| (p, s, true))
                    } else {
                        layers[idx]
                            .rough_match_global_fast(
                                rough_cv_tpl,
                                rough_tpl,
                                &mut scratch_guard,
                            )
                            .map(|(p, s)| (p, s, false))
                    };
                    match res {
                        Ok((pos, score, used_pyr)) => {
                            local_out.push((idx, pos, score, used_pyr));
                        }
                        Err(e) => {
                            has_err_ref.store(true, Ordering::Relaxed);
                            let mut g = match err_ref.lock() {
                                Ok(g) => g,
                                Err(pe) => pe.into_inner(),
                            };
                            if g.is_none() {
                                *g = Some(e);
                            }
                            break;
                        }
                    }
                }
                if !local_out.is_empty() {
                    let mut out_guard = match outs_ref[wid].lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    *out_guard = local_out;
                }
            });

            if let Some(err) = worker_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
                return Err(err);
            }
            let mut merged = Vec::with_capacity(len);
            for slot in worker_outs {
                merged.extend(slot.into_inner().unwrap_or_else(|e| e.into_inner()));
            }
            Ok(merged)
        };

        match prev_game_pos {
            Some(prev) => {
                if let Some(prev_idx) = self.prev_layer_idx
                    && prev_idx < self.layers.len()
                {
                    let _ = self.ensure_coarse_loaded(prev_idx);
                }
                if let Some(prev_idx) = self.prev_layer_idx
                    && let Some(layer) = self.layers.get(prev_idx)
                    && let Some((pos, score)) =
                        layer.rough_match_local_fast(&rough_cv_tpl, &rough_tpl, prev, &mut self.rough_scratch)?
                {
                    record_candidate(prev_idx, pos, score);
                    if score > best_rough_score {
                        best_layer_idx = Some(prev_idx);
                        best_pos = pos;
                        best_rough_score = score;
                    }
                    if best_layer_idx == Some(prev_idx)
                        && best_rough_score >= ROUGH_MIN_SCORE
                        && self.ensure_sparse_fine_loaded(prev_idx).is_ok()
                        && let Some(eb) = get_exact_bundle(
                            &mut exact_bundle,
                            &mini_bgr,
                            &mask,
                            &mut self.exact_130_bgr_buf,
                            &mut self.exact_130_mk_avg_buf,
                            &mut self.exact_130_mk_buf,
                        )?
                    {
                        if let Some(res) = self.layers[prev_idx].exact_match_fast(
                            prev_idx,
                            &mut self.tile_cache,
                            &mut self.exact_roi_buf,
                            &mut self.exact_scratch,
                            eb,
                            best_pos,
                            EXACT_TRACK_RADIUS,
                            0.58,
                            FAST_TRACK_SKIP_ICIA_THRESH,
                        )? && res.confidence >= CONFIDENCE_THRESHOLDS[0]
                            && res.confidence <= 1.0
                        {
                            best_exact = Some((prev_idx, res));
                        }
                    }
                }

                if best_exact.is_none() && best_rough_score < ROUGH_EARLY_EXACT_SCORE {
                    let nearby = self.overlapping_layers(prev, ROUGH_SEARCH_RADIUS);
                    for idx in nearby {
                        if Some(idx) == self.prev_layer_idx {
                            continue;
                        }
                        if self.ensure_coarse_loaded(idx).is_err() {
                            continue;
                        }
                        if let Some((pos, score)) = self.layers[idx].rough_match_local_fast(
                            &rough_cv_tpl,
                            &rough_tpl,
                            prev,
                            &mut self.rough_scratch,
                        )? {
                            record_candidate(idx, pos, score);
                            if score > best_rough_score {
                                best_layer_idx = Some(idx);
                                best_pos = pos;
                                best_rough_score = score;
                            }
                        }
                    }
                }
            }
            None => {
                // 全局分级扫描：默认使用 0.1x OpenCV FastZnccMatcher（0 频谱缓存）；
                // 当 `tier0_fft_cache = true` 时，仅 Tier0 MapBack_* 复用 `CachedMapZncc` 频谱加速。
                let mut pyr_cv_tpl: Option<PreparedZnccTemplate> = None;
                let mut pyr_packed_tpl: Option<PackedZnccTemplate> = None;
                if self.layers.iter().any(|l| l.pyramid_matcher.is_some()) {
                    imgproc::resize(
                        &mini_bgr,
                        &mut self.pyr_26_bgr_buf,
                        Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE),
                        0.0,
                        0.0,
                        INTER_AREA,
                    )?;
                    imgproc::resize(
                        &mask,
                        &mut self.pyr_26_mk_avg_buf,
                        Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE),
                        0.0,
                        0.0,
                        INTER_AREA,
                    )?;
                    imgproc::threshold(
                        &self.pyr_26_mk_avg_buf,
                        &mut self.pyr_26_mk_buf,
                        PYR_MASK_THRESHOLD,
                        255.0,
                        THRESH_BINARY,
                    )?;
                    pyr_cv_tpl = PreparedZnccTemplate::from_bgr(
                        &self.pyr_26_bgr_buf,
                        &self.pyr_26_mk_buf,
                    )?
                    .map(Self::prune_prepared_to_top2);
                    if self.config.tier0_fft_cache
                        && self.tier_layers[0]
                            .iter()
                            .any(|&idx| self.layers[idx].cached_pyr_zncc.is_some())
                    {
                        let pw = PYR_ROUGH_SIZE as usize;
                        let ph = PYR_ROUGH_SIZE as usize;
                        let pyr_bgr_bytes =
                            Self::mat_to_contiguous_u8_slice(&self.pyr_26_bgr_buf, pw * ph * 3)?;
                        let pyr_mask_bytes =
                            Self::mat_to_contiguous_u8_slice(&self.pyr_26_mk_buf, pw * ph)?;
                        pyr_packed_tpl = PackedZnccTemplate::from_interleaved_bgr(
                            &pyr_bgr_bytes,
                            pw,
                            ph,
                            pw * 3,
                            &pyr_mask_bytes,
                            pw,
                        )?
                        .map(Self::prune_to_top2_channels);
                    }
                }

                let mut tested_exact: Option<(usize, (f32, f32))> = None;
                let max_workers = self.config.max_scan_workers.max(1);
                for tier in 0usize..3 {
                    let use_pyr = tier == 0 && (pyr_cv_tpl.is_some() || pyr_packed_tpl.is_some());
                    if use_pyr {
                        tier0_used_pyramid = true;
                    }
                    let tier_results = scan_layers_parallel_fast(
                        &self.layers,
                        &self.tier_layers[tier],
                        max_workers,
                        pyr_cv_tpl.as_ref(),
                        if tier == 0 {
                            pyr_packed_tpl.as_ref()
                        } else {
                            None
                        },
                        &rough_cv_tpl,
                        &rough_tpl,
                        tier > 0,
                        &mut self.scan_pool,
                        &mut self.scan_scratches,
                        &mut self.rough_scratch,
                    )?;

                    if tier == 0 {
                        for (idx, pos, score, _) in tier_results {
                            if score.is_finite() {
                                tier0_scores.push((idx, score));
                            }
                            record_candidate(idx, pos, score);
                            if score > best_rough_score {
                                best_layer_idx = Some(idx);
                                best_pos = pos;
                                best_rough_score = score;
                            }
                        }
                    } else {
                        let mut pyr_hits: Vec<(usize, (f32, f32), f64)> = Vec::new();
                        for (idx, pos, score, used_pyr) in tier_results {
                            if !score.is_finite() {
                                continue;
                            }
                            if used_pyr {
                                if score >= 0.35 {
                                    pyr_hits.push((idx, pos, score));
                                }
                            } else {
                                record_candidate(idx, pos, score);
                                if score > best_rough_score {
                                    best_layer_idx = Some(idx);
                                    best_pos = pos;
                                    best_rough_score = score;
                                }
                            }
                        }
                        pyr_hits.sort_by(|a, b| b.2.total_cmp(&a.2));
                        for (idx, pos_01x, _) in pyr_hits.into_iter().take(8) {
                            if self.ensure_coarse_loaded(idx).is_err() {
                                continue;
                            }
                            if let Some((pos, score)) = self.layers[idx].rough_match_local_fast(
                                &rough_cv_tpl,
                                &rough_tpl,
                                pos_01x,
                                &mut self.rough_scratch,
                            )? {
                                record_candidate(idx, pos, score);
                                if score > best_rough_score {
                                    best_layer_idx = Some(idx);
                                    best_pos = pos;
                                    best_rough_score = score;
                                }
                            }
                        }
                    }
                    if tier < 2
                        && let Some(top_idx) = best_layer_idx
                        && best_rough_score >= ROUGH_EARLY_EXACT_SCORE
                        && tested_exact != Some((top_idx, best_pos))
                    {
                        tested_exact = Some((top_idx, best_pos));
                        if self.ensure_sparse_fine_loaded(top_idx).is_ok()
                            && self.ensure_coarse_loaded(top_idx).is_ok()
                            && let Some(eb) = get_exact_bundle(
                            &mut exact_bundle,
                            &mini_bgr,
                            &mask,
                            &mut self.exact_130_bgr_buf,
                            &mut self.exact_130_mk_avg_buf,
                            &mut self.exact_130_mk_buf,
                        )? {
                            if let Some(res) = self.layers[top_idx].exact_match_fast(
                                top_idx,
                                &mut self.tile_cache,
                                &mut self.exact_roi_buf,
                                &mut self.exact_scratch,
                                eb,
                                best_pos,
                                EXACT_SEARCH_RADIUS,
                                CONFIDENCE_THRESHOLDS[0],
                                f64::INFINITY,
                            )? && res.confidence >= CONFIDENCE_THRESHOLDS[0]
                                && res.confidence <= 1.0
                            {
                                best_exact = Some((top_idx, res));
                                break;
                            }
                        }
                    }
                }
            }
        }

        if best_exact.is_none() {
            let eval_candidates = |localizer: &mut Self,
                                   eb_opt: &mut Option<Option<ExactBundleFast>>,
                                   cands: &mut Vec<(usize, (f32, f32), f64)>,
                                   top_idx: Option<usize>,
                                   top_pos: (f32, f32),
                                   top_score: f64|
             -> Result<Option<(usize, ExactPoseResult)>, CvError> {
                if top_idx.is_none() || top_score < ROUGH_MIN_SCORE {
                    return Ok(None);
                }
                cands.sort_by(|a, b| b.2.total_cmp(&a.2));
                let mut tried_layers = Vec::with_capacity(3);
                let mut ordered_candidates = Vec::with_capacity(3);
                if let Some(idx) = top_idx {
                    tried_layers.push(idx);
                    ordered_candidates.push((idx, top_pos));
                }
                for &(idx, pos, c) in cands.iter() {
                    if ordered_candidates.len() >= 3 {
                        break;
                    }
                    if c >= ROUGH_MIN_SCORE && !tried_layers.contains(&idx) {
                        tried_layers.push(idx);
                        ordered_candidates.push((idx, pos));
                    }
                }
                let Some(eb) = get_exact_bundle(
                    eb_opt,
                    &mini_bgr,
                    &mask,
                    &mut localizer.exact_130_bgr_buf,
                    &mut localizer.exact_130_mk_avg_buf,
                    &mut localizer.exact_130_mk_buf,
                )?
                else {
                    return Ok(None);
                };
                let mut found: Option<(usize, ExactPoseResult)> = None;
                for (i, &(layer_idx, rough_pos)) in ordered_candidates.iter().enumerate() {
                    if localizer.ensure_sparse_fine_loaded(layer_idx).is_err()
                        || localizer.ensure_coarse_loaded(layer_idx).is_err()
                    {
                        continue;
                    }
                    if let Some(res) = localizer.layers[layer_idx].exact_match_fast(
                        layer_idx,
                        &mut localizer.tile_cache,
                        &mut localizer.exact_roi_buf,
                        &mut localizer.exact_scratch,
                        eb,
                        rough_pos,
                        EXACT_SEARCH_RADIUS,
                        CONFIDENCE_THRESHOLDS[0],
                        f64::INFINITY,
                    )? && res.confidence >= threshold
                        && res.confidence <= 1.0
                        && found.is_none_or(|(_, ref b)| res.confidence > b.confidence)
                    {
                        found = Some((layer_idx, res));
                        if i == 0 && res.confidence >= CONFIDENCE_THRESHOLDS[0] {
                            break;
                        }
                    }
                }
                Ok(found)
            };

            best_exact = eval_candidates(
                self,
                &mut exact_bundle,
                &mut candidates,
                best_layer_idx,
                best_pos,
                best_rough_score,
            )?;

            // 若 0.1x 全图粗分很弱（< 0.45，典型为全局旋转/大幅缩放），按需构建并执行 FAST-9 + rBRIEF 救援，
            // 命中即可跳过 ~25ms 的 0.2x Tier 0 兜底扫描；未命中再继续 0.2x 兜底。
            if best_exact.is_none()
                && prev_game_pos.is_none()
                && best_rough_score < 0.45
                && !self.tier_layers[0].is_empty()
                && let Some(eb) = get_exact_bundle(
                    &mut exact_bundle,
                    &mini_bgr,
                    &mask,
                    &mut self.exact_130_bgr_buf,
                    &mut self.exact_130_mk_avg_buf,
                    &mut self.exact_130_mk_buf,
                )?
            {
                tried_fast_rescue = true;
                let q_kps = {
                    let mask_slice = eb.mask_u8.clone();
                    let gray_u8 = eb.ensure_gray_u8();
                    extract_fast_features(
                        gray_u8,
                        EXACT_SIZE as usize,
                        EXACT_SIZE as usize,
                        EXACT_SIZE as usize,
                        Some(&mask_slice),
                        10,
                        256,
                    )?
                };
                if q_kps.len() >= 6 {
                    let mut pairs = Vec::new();
                    let mut src_pts = Vec::new();
                    let mut dst_pts = Vec::new();
                    let mut layer_fits: Vec<(usize, Similarity2D)> = Vec::new();
                    let tier0_list = self.tier_layers[0].clone();
                    let transient_rescue = self.ensure_fast_rescue_batch_loaded(&tier0_list);
                    for idx in tier0_list {
                        let Some(index) = self.layers[idx]
                            .fast_rescue_index
                            .as_ref()
                            .or_else(|| transient_rescue.get(&idx))
                        else {
                            continue;
                        };
                        index.match_query(
                            &q_kps,
                            FULL_ANGLE_TOL_U8,
                            84,
                            0.86,
                            &mut self.rescue_kps_scratch,
                            &mut pairs,
                        );
                        if pairs.len() < 4 {
                            continue;
                        }
                        if pairs.len() <= 80 {
                            src_pts.clear();
                            dst_pts.clear();
                            for p in &pairs {
                                let q = q_kps[p.query_idx];
                                let t = index.pts[p.train_idx];
                                src_pts.push((q.x as f64, q.y as f64));
                                dst_pts.push((t[0] as f64, t[1] as f64));
                            }
                        } else {
                            index.hough_filter_matches(
                                &q_kps,
                                &pairs,
                                260.0,
                                &mut src_pts,
                                &mut dst_pts,
                            );
                        }
                        if src_pts.len() >= 4
                            && let Some(sim) = fit_similarity_ransac(
                                &src_pts,
                                &dst_pts,
                                4.5,
                                (0.55, 1.80),
                                None,
                            )
                            && sim.inliers >= 4
                        {
                            layer_fits.push((idx, sim));
                        }
                    }

                    layer_fits.sort_by(|a, b| b.1.inliers.cmp(&a.1.inliers));
                    let mut verified_best: Option<(usize, ExactPoseResult)> = None;
                    for (idx, sim) in layer_fits.into_iter().take(3) {
                        if self.ensure_sparse_fine_loaded(idx).is_err()
                            || self.ensure_coarse_loaded(idx).is_err()
                        {
                            continue;
                        }
                        if let Some(res) = self.layers[idx].verify_similarity_pose_at_center(
                            idx,
                            &mut self.tile_cache,
                            &mut self.rescue_roi_buf,
                            &mut self.exact_scratch,
                            eb,
                            sim,
                            (0.60, 1.65),
                        )? && res.confidence >= threshold
                            && verified_best
                                .is_none_or(|(_, ref b)| res.confidence > b.confidence)
                        {
                            verified_best = Some((idx, res));
                            if res.confidence >= CONFIDENCE_THRESHOLDS[0] {
                                break;
                            }
                        }
                    }
                    best_exact = verified_best;
                }
            }

            // 0.2x Tier 0 兜底扫描（按 `tier0_fallback_top_k` 选取，`0` 表示全部 Tier0 层；按面积 LPT 派发）
            if best_exact.is_none()
                && prev_game_pos.is_none()
                && tier0_used_pyramid
                && best_rough_score >= 0.25
            {
                let top_k = self.config.tier0_fallback_top_k;
                let mut fb_indices: Vec<usize> = if top_k == 0 || tier0_scores.is_empty() {
                    self.tier_layers[0].clone()
                } else {
                    tier0_scores.sort_by(|a, b| b.1.total_cmp(&a.1));
                    tier0_scores
                        .iter()
                        .take(top_k)
                        .map(|&(idx, _)| idx)
                        .collect()
                };
                if fb_indices.is_empty() {
                    fb_indices = self.tier_layers[0].clone();
                }
                // LPT：按粗图面积降序派发，避免最大分片落入长尾。
                fb_indices.sort_by_key(|&idx| {
                    let l = &self.layers[idx];
                    std::cmp::Reverse((l.coarse_size.0 as u64) * (l.coarse_size.1 as u64))
                });
                for &idx in &fb_indices {
                    let _ = self.ensure_coarse_loaded(idx);
                }
                let fb_len = fb_indices.len();
                let workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, self.config.max_scan_workers.max(1))
                    .min(fb_len.max(1));
                let mut fb_cands = Vec::with_capacity(fb_len);
                let mut fb_idx = None;
                let mut fb_pos = (0.0f32, 0.0f32);
                let mut fb_score = f64::NEG_INFINITY;
                if workers <= 1 {
                    for &idx in &fb_indices {
                        if let Ok((pos, score)) = self.layers[idx].rough_match_global_fast(
                            &rough_cv_tpl,
                            &rough_tpl,
                            &mut self.rough_scratch,
                        ) && score.is_finite()
                        {
                            fb_cands.push((idx, pos, score));
                            if score > fb_score {
                                fb_idx = Some(idx);
                                fb_pos = pos;
                                fb_score = score;
                            }
                        }
                    }
                } else {
                    if self.scan_scratches.len() < workers {
                        self.scan_scratches.resize_with(workers, || {
                            Mutex::new(RoughScanWorkerScratch::default())
                        });
                    }
                    let _ocv_guard = OpenCvSingleThreadGuard::enter(workers);
                    let next = AtomicUsize::new(0);
                    let worker_outs: Vec<Mutex<Vec<(usize, (f32, f32), f64)>>> =
                        (0..workers).map(|_| Mutex::new(Vec::new())).collect();
                    let next_ref = &next;
                    let outs_ref = &worker_outs;
                    let tier0_ref = &fb_indices;
                    let layers_ref = &self.layers;
                    let scratches_slice = &self.scan_scratches[..workers];
                    let rough_cv_tpl_ref = &rough_cv_tpl;
                    let rough_tpl_ref = &rough_tpl;
                    self.scan_pool.execute(workers, |wid| {
                        let mut local_out = Vec::new();
                        let mut scratch_guard = match scratches_slice[wid].lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        loop {
                            let ti = next_ref.fetch_add(1, Ordering::Relaxed);
                            if ti >= fb_len {
                                break;
                            }
                            let idx = tier0_ref[ti];
                            if let Ok((pos, score)) = layers_ref[idx].rough_match_global_fast(
                                rough_cv_tpl_ref,
                                rough_tpl_ref,
                                &mut scratch_guard,
                            ) {
                                local_out.push((idx, pos, score));
                            }
                        }
                        if !local_out.is_empty() {
                            let mut out_guard = match outs_ref[wid].lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            *out_guard = local_out;
                        }
                    });
                    for slot in worker_outs {
                        for (idx, pos, score) in
                            slot.into_inner().unwrap_or_else(|e| e.into_inner())
                        {
                            if score.is_finite() {
                                fb_cands.push((idx, pos, score));
                                if score > fb_score {
                                    fb_idx = Some(idx);
                                    fb_pos = pos;
                                    fb_score = score;
                                }
                            }
                        }
                    }
                }
                best_exact = eval_candidates(
                    self,
                    &mut exact_bundle,
                    &mut fb_cands,
                    fb_idx,
                    fb_pos,
                    fb_score,
                )?;
            }
        }

        // 3. 旋转/缩放救援：
        //    - 局部（prev_game_pos = Some）：在 >=256×256 的 0.5x ROI 上执行 Fourier-Mellin + 4-DOF ICIA；
        //    - 全局（prev_game_pos = None）：使用惰性构建的 MapBack_* 0.5x BinaryFeatureIndex（FastFeatures）
        //      做 MIH + 相似 RANSAC + 0.5x ICIA 精修（< 4ms，跳过低纹理/雾天误匹配）。
        if best_exact.is_none()
            && let Some(eb) = get_exact_bundle(
                &mut exact_bundle,
                &mini_bgr,
                &mask,
                &mut self.exact_130_bgr_buf,
                &mut self.exact_130_mk_avg_buf,
                &mut self.exact_130_mk_buf,
            )?
        {
            let scale_range = (0.60, 1.65);

            if let Some(prev) = prev_game_pos {
                let mut rescue_layers = Vec::new();
                if let Some(prev_idx) = self.prev_layer_idx
                    && prev_idx < self.layers.len()
                {
                    rescue_layers.push(prev_idx);
                }
                for idx in self.overlapping_layers(prev, ROUGH_SEARCH_RADIUS) {
                    if !rescue_layers.contains(&idx) {
                        rescue_layers.push(idx);
                    }
                }
                rescue_layers.sort_by_key(|&idx| {
                    let is_prev = Some(idx) == self.prev_layer_idx;
                    (!is_prev, self.layers[idx].layer_tier())
                });
                rescue_layers.truncate(4);

                let _ = eb.ensure_planes();
                let _ = eb.ensure_gray_f32();
                let q_planes = eb.planes.as_ref().unwrap();
                let q_plane_refs = [&q_planes[0][..], &q_planes[1][..], &q_planes[2][..]];
                let query_gray_f32 = eb.gray_f32.as_deref().unwrap();
                let mask_exact_u8 = &eb.mask_u8;

                for idx in rescue_layers {
                    if self.ensure_sparse_fine_loaded(idx).is_err()
                        || self.ensure_coarse_loaded(idx).is_err()
                    {
                        continue;
                    }
                    if let Some(res) = self.layers[idx].rescue_local_fourier_mellin(
                        idx,
                        &mut self.tile_cache,
                        &mut self.rescue_roi_buf,
                        &mut self.exact_scratch,
                        query_gray_f32,
                        mask_exact_u8,
                        Some(&q_plane_refs),
                        prev,
                        280,
                        scale_range,
                    )? && res.confidence >= threshold
                    {
                        best_exact = Some((idx, res));
                        break;
                    }
                }
            } else if !tried_fast_rescue {
                let q_kps = {
                    let mask_slice = eb.mask_u8.clone();
                    let gray_u8 = eb.ensure_gray_u8();
                    extract_fast_features(
                        gray_u8,
                        EXACT_SIZE as usize,
                        EXACT_SIZE as usize,
                        EXACT_SIZE as usize,
                        Some(&mask_slice),
                        10,
                        256,
                    )?
                };
                if q_kps.len() >= 6 {
                    let mut pairs = Vec::new();
                    let mut src_pts = Vec::new();
                    let mut dst_pts = Vec::new();
                    let mut layer_fits: Vec<(usize, Similarity2D)> = Vec::new();
                    let tier0_list = self.tier_layers[0].clone();
                    let transient_rescue = self.ensure_fast_rescue_batch_loaded(&tier0_list);
                    for idx in tier0_list {
                        let Some(index) = self.layers[idx]
                            .fast_rescue_index
                            .as_ref()
                            .or_else(|| transient_rescue.get(&idx))
                        else {
                            continue;
                        };
                        index.match_query(
                            &q_kps,
                            FULL_ANGLE_TOL_U8,
                            84,
                            0.86,
                            &mut self.rescue_kps_scratch,
                            &mut pairs,
                        );
                        if pairs.len() < 4 {
                            continue;
                        }
                        if pairs.len() <= 80 {
                            src_pts.clear();
                            dst_pts.clear();
                            for p in &pairs {
                                let q = q_kps[p.query_idx];
                                let t = index.pts[p.train_idx];
                                src_pts.push((q.x as f64, q.y as f64));
                                dst_pts.push((t[0] as f64, t[1] as f64));
                            }
                        } else {
                            index.hough_filter_matches(
                                &q_kps,
                                &pairs,
                                260.0,
                                &mut src_pts,
                                &mut dst_pts,
                            );
                        }
                        if src_pts.len() >= 4
                            && let Some(sim) = fit_similarity_ransac(
                                &src_pts,
                                &dst_pts,
                                4.5,
                                (0.55, 1.80),
                                None,
                            )
                            && sim.inliers >= 4
                        {
                            layer_fits.push((idx, sim));
                        }
                    }

                    layer_fits.sort_by(|a, b| b.1.inliers.cmp(&a.1.inliers));
                    let mut verified_best: Option<(usize, ExactPoseResult)> = None;
                    for (idx, sim) in layer_fits.into_iter().take(3) {
                        if self.ensure_sparse_fine_loaded(idx).is_err()
                            || self.ensure_coarse_loaded(idx).is_err()
                        {
                            continue;
                        }
                        if let Some(res) = self.layers[idx].verify_similarity_pose_at_center(
                            idx,
                            &mut self.tile_cache,
                            &mut self.rescue_roi_buf,
                            &mut self.exact_scratch,
                            eb,
                            sim,
                            scale_range,
                        )? && res.confidence >= threshold
                            && verified_best
                                .is_none_or(|(_, ref b)| res.confidence > b.confidence)
                        {
                            verified_best = Some((idx, res));
                            if res.confidence >= CONFIDENCE_THRESHOLDS[0] {
                                break;
                            }
                        }
                    }
                    best_exact = verified_best;
                }

                // 仅针对合成/极小测试图（Tier 0 粗图总面积 <= 250,000 px）保留微型 FM 回退，真实提瓦特图直接跳过。
                let total_tier0_coarse_pixels: usize = self.tier_layers[0]
                    .iter()
                    .map(|&idx| {
                        let (cw, ch) = self.layers[idx].coarse_size;
                        cw * ch
                    })
                    .sum();
                if best_exact.is_none() && total_tier0_coarse_pixels <= 250_000 {
                    let mut rough_gray_f32 = vec![0.0f32; rw * rh];
                    for i in 0..(rw * rh) {
                        let p = i * 3;
                        rough_gray_f32[i] = 0.114 * (rough_bgr_bytes[p] as f32)
                            + 0.587 * (rough_bgr_bytes[p + 1] as f32)
                            + 0.299 * (rough_bgr_bytes[p + 2] as f32);
                    }
                    let mut hits: Vec<(usize, f32, f32, f32)> = Vec::new();
                    let tier0_list = self.tier_layers[0].clone();
                    for idx in tier0_list {
                        if self.ensure_coarse_loaded(idx).is_err() {
                            continue;
                        }
                        let layer = &self.layers[idx];
                        let (cw, ch) = layer.coarse_size;
                        if cw < 96 || ch < 96 {
                            continue;
                        }
                        let Ok(planes) = layer.coarse_planes() else {
                            continue;
                        };
                        let (pb, pg, pr) = (planes[0], planes[1], planes[2]);
                        let tw = cw.min(128);
                        let th = ch.min(128);
                        let mut ys: Vec<usize> = (0..=ch.saturating_sub(th)).step_by(64).collect();
                        if ys.last().copied() != Some(ch - th) {
                            ys.push(ch - th);
                        }
                        let mut xs: Vec<usize> = (0..=cw.saturating_sub(tw)).step_by(64).collect();
                        if xs.last().copied() != Some(cw - tw) {
                            xs.push(cw - tw);
                        }
                        let mut tile_buf = Vec::with_capacity(tw * th);
                        for &ty in &ys {
                            for &tx in &xs {
                                tile_buf.clear();
                                for y in ty..(ty + th) {
                                    let row = y * cw + tx;
                                    for x in 0..tw {
                                        let i = row + x;
                                        tile_buf.push(
                                            0.114 * (pb[i] as f32)
                                                + 0.587 * (pg[i] as f32)
                                                + 0.299 * (pr[i] as f32),
                                        );
                                    }
                                }
                                if let Some((pose, zncc)) = fourier_mellin_similarity(
                                    &rough_gray_f32,
                                    rw,
                                    rh,
                                    Some(&rough_mask_bytes),
                                    &tile_buf,
                                    tw,
                                    th,
                                    scale_range,
                                ) && zncc >= 0.45
                                {
                                    let q_cx = (rw as f64 - 1.0) * 0.5;
                                    let q_cy = (rh as f64 - 1.0) * 0.5;
                                    let (cx_t, cy_t) = pose.map_point(q_cx, q_cy);
                                    let gx = layer.left
                                        - ((tx as f32) + cx_t as f32 + 0.5)
                                            * ROUGH_ZOOM
                                            / layer.scale;
                                    let gy = layer.top
                                        - ((ty as f32) + cy_t as f32 + 0.5)
                                            * ROUGH_ZOOM
                                            / layer.scale;
                                    hits.push((idx, gx, gy, zncc));
                                }
                            }
                        }
                    }
                    hits.sort_by(|a, b| b.3.total_cmp(&a.3));
                    let _ = eb.ensure_planes();
                    let _ = eb.ensure_gray_f32();
                    let q_planes = eb.planes.as_ref().unwrap();
                    let q_plane_refs = [&q_planes[0][..], &q_planes[1][..], &q_planes[2][..]];
                    let query_gray_f32 = eb.gray_f32.as_deref().unwrap();
                    let mask_exact_u8 = &eb.mask_u8;
                    for (idx, wx, wy, _) in hits.into_iter().take(4) {
                        if self.ensure_sparse_fine_loaded(idx).is_err()
                            || self.ensure_coarse_loaded(idx).is_err()
                        {
                            continue;
                        }
                        if let Some(res) = self.layers[idx].rescue_local_fourier_mellin(
                            idx,
                            &mut self.tile_cache,
                            &mut self.rescue_roi_buf,
                            &mut self.exact_scratch,
                            query_gray_f32,
                            mask_exact_u8,
                            Some(&q_plane_refs),
                            (wx, wy),
                            280,
                            scale_range,
                        )? && res.confidence >= threshold
                        {
                            best_exact = Some((idx, res));
                            break;
                        }
                    }
                }
            }
        }

        let Some((layer_idx, res)) = best_exact else {
            return Ok(None);
        };
        let char_angle = Self::compute_char_angle_from_mat(minimap_bgr)?;
        self.pending_layer_idx = Some(layer_idx);
        Ok(Some(MiniMapPoseOutput {
            base: MiniMapMatchOutput {
                game_x: res.world.0,
                game_y: res.world.1,
                confidence: res.confidence,
                floor: self.layers[layer_idx].floor,
                camera_angle: cam_angle,
                camera_confidence: cam_conf,
                used_camera_prior,
            },
            map_scale: res.map_scale,
            map_rotation_deg: res.map_rotation_deg,
            character_angle: char_angle,
        }))
    }

    /// 基线版小地图定位（保留原始 OpenCV `FastZnccMatcher` + `integral2` + `match_template` 实现）。
    pub(crate) fn locate_with_angle_prior_baseline(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        if let Some((px, py)) = prev_game_pos
            && (!px.is_finite() || !py.is_finite() || px.abs() > 1e6 || py.abs() > 1e6)
        {
            return Ok(None);
        }
        self.ensure_loaded()?;
        // Fast reject completely flat frames (black/white loading screens) before mask extraction.
        let mut raw_mean = core::Scalar::default();
        let mut raw_stddev = core::Scalar::default();
        core::mean_std_dev(minimap_bgr, &mut raw_mean, &mut raw_stddev, &core::no_array())?;
        if raw_stddev[0].max(raw_stddev[1]).max(raw_stddev[2]) < 1.0 {
            return Ok(None);
        }
        let (mini_bgr, mask, cam_angle, cam_conf, used_camera_prior) = self
            .preprocessor
            .get_minimap_and_mask_with_prior(minimap_bgr, angle_prior)?;
        let mask = trim_minimap_mask_edges(&mask)?;

        // Reject solid black/white/loading frames whose minimap circle lacks terrain contrast;
        // otherwise TM_SQDIFF can falsely match uniform ocean/cloud patches at high confidence.
        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if max_stddev < 4.0 {
            return Ok(None);
        }

        let mut mini_rough = Mat::default();
        let mut mask_rough_avg = Mat::default();
        let mut mask_rough = Mat::default();
        imgproc::resize(
            &mini_bgr,
            &mut mini_rough,
            Size::new(ROUGH_SIZE, ROUGH_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        // 等价 min-pooling：仅当目标块内源掩膜像素全为 255 时保留，避免被遮罩的接缝残差混入粗匹配。
        imgproc::resize(
            &mask,
            &mut mask_rough_avg,
            Size::new(ROUGH_SIZE, ROUGH_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::threshold(&mask_rough_avg, &mut mask_rough, 254.0, 255.0, THRESH_BINARY)?;
        let Some(rough_tpl) = PreparedZnccTemplate::from_bgr(&mini_rough, &mask_rough)? else {
            return Ok(None);
        };

        let mut best_layer_idx = None;
        let mut best_pos = (0.0f32, 0.0f32);
        let mut best_rough_score = f64::NEG_INFINITY;
        // Track top rough candidates so overlapping underground/surface layers don't fail
        // exact_match solely because a coarser 52x52 overlapping layer scored slightly higher.
        let mut candidates: Vec<(usize, (f32, f32), f64)> = Vec::new();
        let mut record_candidate = |idx: usize, pos: (f32, f32), score: f64| {
            if score.is_finite() {
                candidates.push((idx, pos, score));
            }
        };
        let threshold = CONFIDENCE_THRESHOLDS[rank.min(CONFIDENCE_THRESHOLDS.len() - 1)];
        let mut exact_tpl: Option<Option<(PreparedZnccTemplate, LazyGrayTemplate)>> = None;
        let build_exact_tpl =
            || -> Result<Option<(PreparedZnccTemplate, LazyGrayTemplate)>, CvError> {
                let mut mini_exact_bgr = Mat::default();
                let mut mk_avg = Mat::default();
                let mut mk = Mat::default();
                imgproc::resize(
                    &mini_bgr,
                    &mut mini_exact_bgr,
                    Size::new(EXACT_SIZE, EXACT_SIZE),
                    0.0,
                    0.0,
                    INTER_AREA,
                )?;
                imgproc::resize(
                    &mask,
                    &mut mk_avg,
                    Size::new(EXACT_SIZE, EXACT_SIZE),
                    0.0,
                    0.0,
                    INTER_AREA,
                )?;
                imgproc::threshold(&mk_avg, &mut mk, 254.0, 255.0, THRESH_BINARY)?;
                let Some(color_tpl) = PreparedZnccTemplate::from_bgr(&mini_exact_bgr, &mk)? else {
                    return Ok(None);
                };
                Ok(Some((color_tpl, LazyGrayTemplate::new(mini_exact_bgr, mk))))
            };
        let mut best_exact: Option<(usize, (f32, f32), f64)> = None;
        let mut tier0_used_pyramid = false;

        let scan_layers_parallel = |layers: &[TemplateMapLayer],
                                    indices: &[usize],
                                    max_workers: usize,
                                    pyr_tpl: Option<&PreparedZnccTemplate>,
                                    rough_tpl: &PreparedZnccTemplate|
         -> Result<Vec<(usize, (f32, f32), f64)>, CvError> {
            let len = indices.len();
            if len == 0 {
                return Ok(Vec::new());
            }
            let cpu_count = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4);
            let workers = cpu_count.clamp(1, max_workers).min(len);
            if workers <= 1 {
                let mut out = Vec::with_capacity(len);
                for &idx in indices {
                    let (pos, score) = match pyr_tpl {
                        Some(pt) => layers[idx].rough_match_global_pyramid(pt, rough_tpl)?,
                        None => layers[idx].rough_match_global(rough_tpl)?,
                    };
                    out.push((idx, pos, score));
                }
                return Ok(out);
            }
            let next = AtomicUsize::new(0);
            let worker_err = std::sync::Mutex::new(None::<CvError>);
            let slots: Vec<std::sync::Mutex<Option<(usize, (f32, f32), f64)>>> =
                (0..len).map(|_| std::sync::Mutex::new(None)).collect();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        if worker_err.lock().unwrap().is_some() {
                            break;
                        }
                        let ti = next.fetch_add(1, Ordering::Relaxed);
                        if ti >= len {
                            break;
                        }
                        let idx = indices[ti];
                        let res = match pyr_tpl {
                            Some(pt) => layers[idx].rough_match_global_pyramid(pt, rough_tpl),
                            None => layers[idx].rough_match_global(rough_tpl),
                        };
                        match res {
                            Ok((pos, score)) => {
                                *slots[ti].lock().unwrap() = Some((idx, pos, score));
                            }
                            Err(e) => {
                                let mut g = worker_err.lock().unwrap();
                                if g.is_none() {
                                    *g = Some(e);
                                }
                                break;
                            }
                        }
                    });
                }
            });
            if let Some(err) = worker_err.into_inner().unwrap() {
                return Err(err);
            }
            Ok(slots
                .into_iter()
                .filter_map(|m| m.into_inner().unwrap())
                .collect())
        };

        match prev_game_pos {
            Some(prev) => {
                if let Some(prev_idx) = self.prev_layer_idx
                    && prev_idx < self.layers.len()
                {
                    let _ = self.ensure_coarse_loaded(prev_idx);
                }
                if let Some(prev_idx) = self.prev_layer_idx
                    && let Some(layer) = self.layers.get(prev_idx)
                    && let Some((pos, score)) = layer.rough_match_local(&rough_tpl, prev)?
                {
                    record_candidate(prev_idx, pos, score);
                    if score > best_rough_score {
                        best_layer_idx = Some(prev_idx);
                        best_pos = pos;
                        best_rough_score = score;
                    }

                    // Tracking-state fast path: if previous layer clears the rough floor,
                    // immediately run tight exact ZNCC verification (radius 5 @ 0.5x = 10u).
                    if best_layer_idx == Some(prev_idx) && best_rough_score >= ROUGH_MIN_SCORE {
                        let tpl_opt = match &mut exact_tpl {
                            Some(t) => t,
                            None => exact_tpl.insert(build_exact_tpl()?),
                        };
                        if let Some((tpl, lazy_gray)) = tpl_opt
                            && let Some((exact_pos, exact_conf)) = self.run_exact_match_for_layer(
                                prev_idx,
                                tpl,
                                &mut ExactGraySource::Lazy(lazy_gray),
                                best_pos,
                                EXACT_TRACK_RADIUS,
                            )?
                            && exact_conf >= CONFIDENCE_THRESHOLDS[0]
                            && exact_conf <= 1.0
                        {
                            best_exact = Some((prev_idx, exact_pos, exact_conf));
                        }
                    }
                }

                if best_exact.is_none() && best_rough_score < ROUGH_EARLY_EXACT_SCORE {
                    let nearby = self.overlapping_layers(prev, ROUGH_SEARCH_RADIUS);
                    for idx in nearby {
                        if Some(idx) == self.prev_layer_idx {
                            continue;
                        }
                        if self.ensure_coarse_loaded(idx).is_err() {
                            continue;
                        }
                        if let Some((pos, score)) =
                            self.layers[idx].rough_match_local(&rough_tpl, prev)?
                        {
                            record_candidate(idx, pos, score);
                            if score > best_rough_score {
                                best_layer_idx = Some(idx);
                                best_pos = pos;
                                best_rough_score = score;
                            }
                        }
                    }
                }
            }
            None => {
                // Tiered global scan using pre-partitioned tier lists:
                // MapBack_* (0.1x 金字塔极速初筛) -> other surface -> LayeredMap_*.
                // 仅当 exact_match 确认 >= CONFIDENCE_THRESHOLDS[0] 时才早停，避免地表粗匹配假命中漏掉地下层。
                let mut pyr_tpl: Option<PreparedZnccTemplate> = None;
                if self.tier_layers[0]
                    .iter()
                    .any(|&idx| self.layers[idx].pyramid_matcher.is_some())
                {
                    let mut m26 = Mat::default();
                    let mut mk26_avg = Mat::default();
                    let mut mk26 = Mat::default();
                    imgproc::resize(
                        &mini_bgr,
                        &mut m26,
                        Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE),
                        0.0,
                        0.0,
                        INTER_AREA,
                    )?;
                    imgproc::resize(
                        &mask,
                        &mut mk26_avg,
                        Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE),
                        0.0,
                        0.0,
                        INTER_AREA,
                    )?;
                    imgproc::threshold(
                        &mk26_avg,
                        &mut mk26,
                        PYR_MASK_THRESHOLD,
                        255.0,
                        THRESH_BINARY,
                    )?;
                    pyr_tpl = PreparedZnccTemplate::from_bgr(&m26, &mk26)?;
                }

                let mut tested_exact: Option<(usize, (f32, f32))> = None;
                for tier in 0usize..3 {
                    let use_pyr = tier == 0 && pyr_tpl.is_some();
                    if use_pyr {
                        tier0_used_pyramid = true;
                    }
                    let max_workers = if tier == 0 { 4 } else { 6 };
                    let tier_results = scan_layers_parallel(
                        &self.layers,
                        &self.tier_layers[tier],
                        max_workers,
                        pyr_tpl.as_ref(),
                        &rough_tpl,
                    )?;

                    for (idx, pos, score) in tier_results {
                        record_candidate(idx, pos, score);
                        if score > best_rough_score {
                            best_layer_idx = Some(idx);
                            best_pos = pos;
                            best_rough_score = score;
                        }
                    }
                    if tier < 2
                        && let Some(top_idx) = best_layer_idx
                        && best_rough_score >= ROUGH_EARLY_EXACT_SCORE
                        && tested_exact != Some((top_idx, best_pos))
                    {
                        tested_exact = Some((top_idx, best_pos));
                        let tpl_opt = match &mut exact_tpl {
                            Some(t) => t,
                            None => exact_tpl.insert(build_exact_tpl()?),
                        };
                        if let Some((tpl, lazy_gray)) = tpl_opt
                            && let Some((exact_pos, exact_conf)) = self.run_exact_match_for_layer(
                                top_idx,
                                tpl,
                                &mut ExactGraySource::Lazy(lazy_gray),
                                best_pos,
                                EXACT_SEARCH_RADIUS,
                            )?
                            && exact_conf >= CONFIDENCE_THRESHOLDS[0]
                            && exact_conf <= 1.0
                        {
                            best_exact = Some((top_idx, exact_pos, exact_conf));
                            break;
                        }
                    }
                }
            }
        }

        if best_exact.is_none() {
            // 若全局扫描在 0.1x 金字塔 + tier 1/2 均未命中强置信度，按候选尝试精排；
            // 若仍失败且 tier 0 仅扫了 0.1x 金字塔，再兜底补扫 tier 0 的 0.2x 完整粗图，确保零召回损失。
            let mut eval_candidates = |localizer: &mut Self,
                                       cands: &mut Vec<(usize, (f32, f32), f64)>,
                                       top_idx: Option<usize>,
                                       top_pos: (f32, f32),
                                       top_score: f64|
             -> Result<Option<(usize, (f32, f32), f64)>, CvError> {
                if top_idx.is_none() || top_score < ROUGH_MIN_SCORE {
                    return Ok(None);
                }
                cands.sort_by(|a, b| b.2.total_cmp(&a.2));
                let mut tried_layers = Vec::with_capacity(3);
                let mut ordered_candidates = Vec::with_capacity(3);
                if let Some(idx) = top_idx {
                    tried_layers.push(idx);
                    ordered_candidates.push((idx, top_pos));
                }
                for &(idx, pos, c) in cands.iter() {
                    if ordered_candidates.len() >= 3 {
                        break;
                    }
                    if c >= ROUGH_MIN_SCORE && !tried_layers.contains(&idx) {
                        tried_layers.push(idx);
                        ordered_candidates.push((idx, pos));
                    }
                }
                let tpl_opt = match &mut exact_tpl {
                    Some(t) => t,
                    None => exact_tpl.insert(build_exact_tpl()?),
                };
                let Some((tpl, lazy_gray)) = tpl_opt else {
                    return Ok(None);
                };
                let mut found: Option<(usize, (f32, f32), f64)> = None;
                for (i, &(layer_idx, rough_pos)) in ordered_candidates.iter().enumerate() {
                    if let Some((exact_pos, exact_conf)) = localizer.run_exact_match_for_layer(
                        layer_idx,
                        tpl,
                        &mut ExactGraySource::Lazy(lazy_gray),
                        rough_pos,
                        EXACT_SEARCH_RADIUS,
                    )? && exact_conf >= threshold
                        && exact_conf <= 1.0
                        && found.is_none_or(|(_, _, bc)| exact_conf > bc)
                    {
                        found = Some((layer_idx, exact_pos, exact_conf));
                        if i == 0 && exact_conf >= CONFIDENCE_THRESHOLDS[0] {
                            break;
                        }
                    }
                }
                Ok(found)
            };

            best_exact = eval_candidates(
                self,
                &mut candidates,
                best_layer_idx,
                best_pos,
                best_rough_score,
            )?;

            if best_exact.is_none() && tier0_used_pyramid {
                let mut fb_cands = Vec::with_capacity(self.tier_layers[0].len());
                let mut fb_idx = None;
                let mut fb_pos = (0.0f32, 0.0f32);
                let mut fb_score = f64::NEG_INFINITY;
                let tier0_list = self.tier_layers[0].clone();
                for idx in tier0_list {
                    if self.ensure_coarse_loaded(idx).is_err() {
                        continue;
                    }
                    if let Ok((pos, score)) = self.layers[idx].rough_match_global(&rough_tpl)
                        && score.is_finite()
                    {
                        fb_cands.push((idx, pos, score));
                        if score > fb_score {
                            fb_idx = Some(idx);
                            fb_pos = pos;
                            fb_score = score;
                        }
                    }
                }
                best_exact = eval_candidates(self, &mut fb_cands, fb_idx, fb_pos, fb_score)?;
            }
        }

        let Some((layer_idx, exact_pos, final_conf)) = best_exact else {
            return Ok(None);
        };
        let layer = &self.layers[layer_idx];

        self.pending_layer_idx = Some(layer_idx);
        Ok(Some(MiniMapMatchOutput {
            game_x: exact_pos.0,
            game_y: exact_pos.1,
            confidence: final_conf,
            floor: layer.floor,
            camera_angle: cam_angle,
            camera_confidence: cam_conf,
            used_camera_prior,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn teyvat_map_dir_for_tests() -> PathBuf {
        crate::assets::teyvat_map_dir_override().unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("assets")
                .join("Map")
                .join("Teyvat")
        })
    }

    #[test]
    fn loads_surface_layers() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("mapback_info.json").exists() {
            return;
        }
        let mut localizer =
            TeyvatMiniMapLocalizer::new(dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();
        assert!(localizer.loaded_layer_count() >= 5);
    }

    fn failed_log_dir_for_tests() -> PathBuf {
        let target = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target");
        let release = target.join("release").join("log").join("failed");
        if release.is_dir() {
            release
        } else {
            target.join("debug").join("log").join("failed")
        }
    }

    #[test]
    fn locates_real_world_minimap_captures_with_surface_and_city_layers() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("mapback_info.json").exists() {
            return;
        }
        let failed_dir = failed_log_dir_for_tests();
        let samples = [
            (
                failed_dir.join("20261125-102225_221-bigmap_sift_fail-4.png"),
                9685.8f32,
                -1621.2f32,
            ),
            (
                failed_dir.join("20261125-102148_054-bigmap_sift_fail-3.png"),
                4645.5f32,
                3467.9f32,
            ),
        ];
        let mut localizer =
            TeyvatMiniMapLocalizer::new(dir, LayerLoadScope::SurfaceOnly).unwrap();
        for (path, ex, ey) in samples {
            if !path.exists() {
                continue;
            }
            let full = imread(&*path.to_string_lossy(), opencv::imgcodecs::IMREAD_COLOR).unwrap();
            let mm = crate::matchers::extract_minimap_bgr(&full).unwrap();
            let out = localizer
                .locate(&mm, None, 2)
                .unwrap()
                .expect("expected surface+city+patch minimap match");
            assert!(
                (out.game_x - ex).abs() < 5.0 && (out.game_y - ey).abs() < 5.0,
                "expected near ({ex}, {ey}), got ({}, {})",
                out.game_x,
                out.game_y
            );
        }
    }

    #[test]
    fn rejects_uniform_loading_screen_frames() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("mapback_info.json").exists() {
            return;
        }
        let mut localizer =
            TeyvatMiniMapLocalizer::new(dir, LayerLoadScope::SurfaceOnly).unwrap();
        let white = Mat::new_rows_cols_with_default(
            212,
            212,
            core::CV_8UC3,
            opencv::core::Scalar::all(255.0),
        )
        .unwrap();
        let black = Mat::new_rows_cols_with_default(
            212,
            212,
            core::CV_8UC3,
            opencv::core::Scalar::all(0.0),
        )
        .unwrap();
        assert!(localizer.locate(&white, None, 2).unwrap().is_none());
        assert!(localizer.locate(&black, None, 2).unwrap().is_none());
    }

    #[test]
    fn loads_all_layers_including_layered_maps_and_measures_perf() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("layer_map_info.json").exists() {
            return;
        }
        let t0 = Instant::now();
        let mut localizer =
            TeyvatMiniMapLocalizer::new(dir, LayerLoadScope::AllLayers).unwrap();
        localizer.ensure_loaded().unwrap();
        let load_ms = t0.elapsed().as_secs_f32() * 1000.0;
        let count = localizer.loaded_layer_count();
        let stats = localizer.memory_stats();
        let raw_half_mb: f64 = localizer
            .layers
            .iter()
            .filter_map(|l| l.sparse_fine.as_ref())
            .map(|s| s.uncompressed_bytes())
            .sum::<usize>() as f64
            / (1024.0 * 1024.0);
        let mib = |b: usize| b as f64 / (1024.0 * 1024.0);
        println!(
            "AllLayers loaded {count} layers in {load_ms:.1}ms (pyramid={:.2} MiB, coarse={:.2} MiB, sparse_fine={:.2} MiB, rescue={:.2} MiB, tile_cache={:.2} MiB, tier0_fft={:.2} MiB, total={:.2} MiB, raw_half={raw_half_mb:.2} MiB)",
            mib(stats.pyramid_bytes),
            mib(stats.coarse_bytes),
            mib(stats.sparse_fine_bytes),
            mib(stats.rescue_bytes),
            mib(stats.tile_cache_bytes),
            mib(stats.tier0_fft_cache_bytes),
            mib(stats.total_bytes())
        );
        assert!(
            count > 100,
            "expected > 100 layers with AllLayers, got {count}"
        );

        let sample = failed_log_dir_for_tests().join("20261125-102148_054-bigmap_sift_fail-3.png");
        if sample.exists() {
            let full = imread(&*sample.to_string_lossy(), IMREAD_COLOR).unwrap();
            let mm = crate::matchers::extract_minimap_bgr(&full).unwrap();
            let t1 = Instant::now();
            let out_global = localizer.locate(&mm, None, 2).unwrap().unwrap();
            let g_ms = t1.elapsed().as_secs_f32() * 1000.0;
            let t2 = Instant::now();
            let out_local = localizer
                .locate(&mm, Some((4645.5, 3467.9)), 2)
                .unwrap()
                .unwrap();
            let l_ms = t2.elapsed().as_secs_f32() * 1000.0;
            println!(
                "AllLayers locate: global={g_ms:.1}ms ({:.1},{:.1}) local={l_ms:.1}ms ({:.1},{:.1})",
                out_global.game_x, out_global.game_y, out_local.game_x, out_local.game_y
            );
        }
    }

    #[test]
    fn loads_snezhnaya_template_match_studio_manifests_and_locates_domain() {
        let local_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("Map")
            .join("Teyvat");
        let dir = if local_assets.join("template_match_studio_mapback.json").is_file() {
            local_assets
        } else {
            teyvat_map_dir_for_tests()
        };
        if !dir.join("template_match_studio_mapback.json").is_file() {
            return;
        }

        // 1. SurfaceOnly 应加载 template_match_studio_mapback / cities，跳过地下 LayeredMap_*。
        let mut surface =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        surface.ensure_loaded().unwrap();
        assert!(surface.has_layer("MapBack_06"), "missing MapBack_06 in SurfaceOnly");
        assert!(surface.has_layer("MapBack_07"), "missing MapBack_07 (Snezhnaya) in SurfaceOnly");
        assert!(surface.has_layer("City_560"), "missing Snezhnaya City_560 in SurfaceOnly");
        assert!(
            !surface.has_layer("LayeredMap_14_-1"),
            "underground LayeredMap_14_-1 should not be loaded in SurfaceOnly"
        );

        // 2. AllLayers 应同时加载地表、城市与地下分层（含至冬）。
        let mut all = TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::AllLayers).unwrap();
        all.ensure_loaded().unwrap();
        assert!(all.has_layer("MapBack_07"), "missing MapBack_07 in AllLayers");
        assert!(all.has_layer("LayeredMap_14_-1"), "missing Snezhnaya LayeredMap_14_-1 in AllLayers");

        // 3. 验证至冬秘境「逆悬的冰河」坐标 (7471.0, 8919.8) 在 MapBack_07 范围内可被模板匹配定位。
        let mapback07 = all
            .layers
            .iter()
            .find(|l| l.layer_id == "MapBack_07")
            .expect("MapBack_07 loaded");
        let (target_x, target_y) = (7471.0f32, 8919.8f32);
        let (ex, ey) = mapback07.world_to_map(target_x, target_y, 1.0);
        let (gw, gh) = mapback07.gray_size;
        assert!(
            ex > 200 && ex + 200 < gw && ey > 200 && ey + 200 < gh,
            "Snezhnaya domain (7471.0, 8919.8) mapped to ({ex}, {ey}), outside MapBack_07 ({gw}x{gh})"
        );

        let full_color = imread(
            &*dir.join("MapBack_07_color.webp").to_string_lossy(),
            IMREAD_COLOR,
        )
        .unwrap();
        let (rx, ry) = mapback07.world_to_map(target_x, target_y, ROUGH_ZOOM);
        // 真实 212x212 小地图经 MiniMapPreprocessor 中心裁切为 156x156（对应 130x130@0.5x 精图），
        // 因此完整 212x212 在 1/5 粗图上约对应 52 * 212 / 156 ≈ 71x71。
        let rough_outer = ((ROUGH_SIZE as f32) * 212.0 / 156.0).round() as i32;
        let crop_rect = Rect::new(
            rx - rough_outer / 2,
            ry - rough_outer / 2,
            rough_outer,
            rough_outer,
        );
        let crop_small = Mat::roi(&full_color, crop_rect).unwrap().clone_pointee();
        let mut fake_minimap = Mat::default();
        imgproc::resize(
            &crop_small,
            &mut fake_minimap,
            Size::new(212, 212),
            0.0,
            0.0,
            INTER_CUBIC,
        )
        .unwrap();

        let out = all
            .locate(&fake_minimap, Some((target_x, target_y)), 2)
            .unwrap()
            .expect("expected Snezhnaya domain minimap to match on MapBack_07");
        assert!(
            (out.game_x - target_x).abs() < 10.0 && (out.game_y - target_y).abs() < 10.0,
            "expected near ({target_x}, {target_y}), got ({}, {}) conf={}",
            out.game_x,
            out.game_y,
            out.confidence
        );
    }

    #[test]
    fn half_res_sparse_tile_subpix_crosses_tile_boundary_with_center_mask() {
        use opencv::core::{CV_8UC1, MatTraitManual, Point, Scalar};
        use opencv::imgcodecs::imwrite;

        // 奇数尺寸 601x601（0.5x 后为 300x300，仍非 256 整数倍，且强制验证 world_cell_bounds 使用原尺寸）。
        let (gw, gh) = (601i32, 601i32);
        let mut gray = Mat::new_rows_cols_with_default(gh, gw, CV_8UC1, Scalar::all(0.0)).unwrap();
        {
            let data = gray.data_typed_mut::<u8>().unwrap();
            for y in 40..560 {
                for x in 40..560 {
                    // 低对比度连续地形（类似须弥沙丘）叠加弱纹理，验证保留中心掩码下的亚像素精度。
                    let dune = ((x as f32 * 0.08).sin() * 14.0 + (y as f32 * 0.065).cos() * 12.0)
                        + ((x * 5 + y * 3) as f32 * 0.11).sin() * 6.0;
                    let ridge = (((x * 13) ^ (y * 29)) & 0x1f) as f32 * 0.45;
                    let v = (140.0 + dune + ridge).clamp(40.0, 220.0);
                    data[y * gw as usize + x] = v as u8;
                }
            }
        }
        let mut color = Mat::default();
        imgproc::cvt_color(
            &gray,
            &mut color,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut color_coarse = Mat::default();
        imgproc::resize(
            &color,
            &mut color_coarse,
            Size::new(gw / 5, gh / 5),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_half_sparse_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[{"LayerId":"MapBack_Synthetic","Floor":0,"Scale":1.0,"Name":"Synthetic","Left":300.0,"Top":300.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        let params = opencv::core::Vector::<i32>::new();
        imwrite(
            dir.join("MapBack_Synthetic_color.webp").as_os_str(),
            &color_coarse,
            &params,
        )
        .unwrap();
        imwrite(
            dir.join("MapBack_Synthetic_gray.png").as_os_str(),
            &gray,
            &params,
        )
        .unwrap();

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();
        localizer.ensure_sparse_fine_loaded(0).unwrap();
        assert_eq!(localizer.layers[0].gray_size, (gw, gh));
        assert_eq!(localizer.layers[0].sparse_fine.as_ref().unwrap().width, gw / 2);
        assert_eq!(localizer.layers[0].sparse_fine.as_ref().unwrap().height, gh / 2);
        // world_cell_bounds 必须基于原图尺寸 (601x601 -> [-301, 300])，不能缩水成 0.5x。
        assert_eq!(localizer.layers[0].world_cell_bounds(), (-1, 0, -1, 0));

        // 选取跨越 0.5x 256px 瓦片边界的 260x260 原图区域（0.5x 下为 [165..295, 162..292]）。
        let full_crop_x = 330i32;
        let full_crop_y = 324i32;
        let full_tpl = Mat::roi(&gray, Rect::new(full_crop_x, full_crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut mini_exact = Mat::default();
        imgproc::resize(
            &full_tpl,
            &mut mini_exact,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();

        // 在模板中心写入极亮的伪造玩家箭头/UI，并同步挖掉中心掩码 mask_exact；
        // 若掩码失效，低对比度沙丘上的 TM_SQDIFF 必然被中心亮块拖偏。
        let mut mask_exact =
            Mat::new_rows_cols_with_default(EXACT_SIZE, EXACT_SIZE, CV_8UC1, Scalar::all(255.0))
                .unwrap();
        imgproc::circle(
            &mut mini_exact,
            Point::new(EXACT_SIZE / 2, EXACT_SIZE / 2),
            12,
            Scalar::all(255.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();
        imgproc::circle(
            &mut mask_exact,
            Point::new(EXACT_SIZE / 2, EXACT_SIZE / 2),
            14,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        let expected_world = (
            300.0 - (full_crop_x as f32 + 130.0),
            300.0 - (full_crop_y as f32 + 130.0),
        );
        let rough_world = (expected_world.0 + 4.0, expected_world.1 - 3.0);

        let exact_tpl = PreparedZnccTemplate::from_bgr(&mini_exact, &mask_exact)
            .unwrap()
            .unwrap();
        let out = localizer
            .run_exact_match_for_layer(
                0,
                &exact_tpl,
                &mut ExactGraySource::None,
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .expect("0.5x sparse exact_match should succeed");

        let dx = (out.0.0 - expected_world.0).abs();
        let dy = (out.0.1 - expected_world.1).abs();
        let half_px_err = dx.max(dy) / EXACT_ZOOM;
        assert!(
            half_px_err < 0.5 && dx < 1.0 && dy < 1.0,
            "0.5x subpix error too large: expected={expected_world:?} got={:?} half_px_err={half_px_err:.3}",
            out.0
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pansharpened_exact_zncc_recovers_color_and_survives_channel_saturation() {
        use opencv::core::{CV_8UC1, CV_8UC3, Point, Scalar};
        use opencv::imgcodecs::imwrite;

        // 构造含明显色度反差（蓝水/绿草/暖岩）的 600x600 合成彩色地形，按真实资产规范只落盘
        // 0.2x 彩色粗图与 1.0x BT.601 灰度精图，验证 Brovey 全色锐化 3 通道精匹配。
        let (gw, gh) = (600i32, 600i32);
        let mut color_hi =
            Mat::new_rows_cols_with_default(gh, gw, CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = color_hi.data_bytes_mut().unwrap();
            for y in 0..gh as usize {
                for x in 0..gw as usize {
                    let ridge = ((x as f32 * 0.09).sin() * 28.0 + (y as f32 * 0.075).cos() * 24.0)
                        + ((x * 5 + y * 3) as f32 * 0.13).sin() * 14.0;
                    // 左上为蓝水（高 B 低 R/G），中右为绿草（高 G），下侧为暖色岩地（高 R/G）
                    let (base_b, base_g, base_r) = if x < 310 && y < 310 {
                        (185.0, 110.0, 55.0)
                    } else if y < 360 {
                        (70.0, 175.0, 85.0)
                    } else {
                        (80.0, 145.0, 190.0)
                    };
                    let idx = (y * gw as usize + x) * 3;
                    data[idx] = (base_b + ridge).clamp(15.0, 240.0) as u8;
                    data[idx + 1] = (base_g + ridge * 0.85).clamp(15.0, 240.0) as u8;
                    data[idx + 2] = (base_r + ridge * 0.9).clamp(15.0, 240.0) as u8;
                }
            }
        }
        let mut gray_hi = Mat::default();
        imgproc::cvt_color(
            &color_hi,
            &mut gray_hi,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut color_coarse = Mat::default();
        imgproc::resize(
            &color_hi,
            &mut color_coarse,
            Size::new(gw / 5, gh / 5),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_pansharpen_exact_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[{"LayerId":"MapBack_PanTest","Floor":0,"Scale":1.0,"Name":"PanTest","Left":300.0,"Top":300.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        let params = opencv::core::Vector::<i32>::new();
        imwrite(
            dir.join("MapBack_PanTest_color.webp").as_os_str(),
            &color_coarse,
            &params,
        )
        .unwrap();
        imwrite(
            dir.join("MapBack_PanTest_gray.png").as_os_str(),
            &gray_hi,
            &params,
        )
        .unwrap();

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();

        let (crop_x, crop_y) = (190i32, 180i32);
        let patch_hi = Mat::roi(&color_hi, Rect::new(crop_x, crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut mini_bgr = Mat::default();
        imgproc::resize(
            &patch_hi,
            &mut mini_bgr,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut mask =
            Mat::new_rows_cols_with_default(EXACT_SIZE, EXACT_SIZE, CV_8UC1, Scalar::all(255.0))
                .unwrap();
        imgproc::circle(
            &mut mask,
            Point::new(EXACT_SIZE / 2, EXACT_SIZE / 2),
            12,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        let expected_world = (
            300.0 - (crop_x as f32 + 130.0),
            300.0 - (crop_y as f32 + 130.0),
        );
        let rough_world = (expected_world.0 + 6.0, expected_world.1 - 5.0);

        // 1. 强红雾 + R 通道完全过曝饱和（R=255）
        let mut red_sat = mini_bgr.try_clone().unwrap();
        {
            let src = mini_bgr.data_bytes().unwrap();
            let dst = red_sat.data_bytes_mut().unwrap();
            for i in 0..(src.len() / 3) {
                let p = i * 3;
                dst[p] = (0.55 * src[p] as f32 + 20.0).clamp(0.0, 255.0) as u8;
                dst[p + 1] = (0.45 * src[p + 1] as f32 + 40.0).clamp(0.0, 255.0) as u8;
                dst[p + 2] = 255;
            }
        }
        let tpl_red = PreparedZnccTemplate::from_bgr(&red_sat, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(tpl_red.active_channels.len(), 2);
        let (pos_red, score_red) = localizer
            .run_exact_match_for_layer(
                0,
                &tpl_red,
                &mut ExactGraySource::None,
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .expect("R-saturated pansharpened exact match should succeed");
        assert!(
            score_red > 0.90
                && (pos_red.0 - expected_world.0).abs() < 1.0
                && (pos_red.1 - expected_world.1).abs() < 1.0,
            "R-saturated exact match degraded: pos={pos_red:?} expected={expected_world:?} score={score_red:.4}"
        );

        // 2. 极端双通道打爆（G=255, R=255，仅 B 通道存活）：
        // 传统 BT.601 灰度精匹配在蓝水/绿草反差下会严重崩坏，而全色锐化仍可精确锁定 B 通道。
        let mut b_only = mini_bgr.try_clone().unwrap();
        {
            let dst = b_only.data_bytes_mut().unwrap();
            for i in 0..(dst.len() / 3) {
                let p = i * 3;
                dst[p + 1] = 255;
                dst[p + 2] = 255;
            }
        }
        let tpl_b = PreparedZnccTemplate::from_bgr(&b_only, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(tpl_b.active_channels.len(), 1);
        assert_eq!(tpl_b.active_channels[0].0, 0);
        assert_eq!(tpl_b.source_channels, 3);
        let (pos_b, score_b) = localizer
            .run_exact_match_for_layer(
                0,
                &tpl_b,
                &mut ExactGraySource::None,
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .expect("B-only pansharpened exact match should succeed");
        assert!(
            score_b > 0.85
                && (pos_b.0 - expected_world.0).abs() < 1.5
                && (pos_b.1 - expected_world.1).abs() < 1.5,
            "B-only exact match degraded: pos={pos_b:?} expected={expected_world:?} score={score_b:.4}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn energy_weighted_zncc_and_dual_gray_survive_noisy_low_variance_channel_and_rim_artifacts() {
        use opencv::core::{CV_8UC1, CV_8UC3, Scalar};
        use opencv::imgcodecs::imwrite;

        // 构造类似纳塔草地+悬崖的合成地形：G/R 通道纹理清晰，B 通道对比度低；
        // 再向小地图叠加顶部深色指南针弧边、外圈蓝边透底与弱蓝通道噪声，验证能量加权 ZNCC + 掩膜内收 + 双证据灰度终审。
        let (gw, gh) = (600i32, 600i32);
        let mut color_hi =
            Mat::new_rows_cols_with_default(gh, gw, CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = color_hi.data_bytes_mut().unwrap();
            for y in 0..gh as usize {
                for x in 0..gw as usize {
                    let cliff = if (x as i32 - y as i32).abs() < 45 { 55.0 } else { 0.0 };
                    let wave = ((x as f32 * 0.075).sin() * 24.0 + (y as f32 * 0.068).cos() * 22.0)
                        + ((x * 5 + y * 3) as f32 * 0.12).sin() * 12.0;
                    let idx = (y * gw as usize + x) * 3;
                    // 低方差 B 通道（草地特性），高方差 G/R 通道
                    data[idx] = (62.0 + wave * 0.18 + cliff * 0.15).clamp(10.0, 240.0) as u8;
                    data[idx + 1] = (138.0 + wave + cliff * 0.7).clamp(10.0, 240.0) as u8;
                    data[idx + 2] = (112.0 + wave * 0.8 + cliff * 0.9).clamp(10.0, 240.0) as u8;
                }
            }
        }
        let mut gray_hi = Mat::default();
        imgproc::cvt_color(
            &color_hi,
            &mut gray_hi,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut color_coarse = Mat::default();
        imgproc::resize(
            &color_hi,
            &mut color_coarse,
            Size::new(gw / 5, gh / 5),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_energy_zncc_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[{"LayerId":"MapBack_EnergyTest","Floor":0,"Scale":1.0,"Name":"EnergyTest","Left":300.0,"Top":300.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        let params = opencv::core::Vector::<i32>::new();
        imwrite(
            dir.join("MapBack_EnergyTest_color.webp").as_os_str(),
            &color_coarse,
            &params,
        )
        .unwrap();
        imwrite(
            dir.join("MapBack_EnergyTest_gray.png").as_os_str(),
            &gray_hi,
            &params,
        )
        .unwrap();

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();

        let (crop_x, crop_y) = (170i32, 170i32);
        let patch_hi = Mat::roi(&color_hi, Rect::new(crop_x, crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut mini_exact = Mat::default();
        imgproc::resize(
            &patch_hi,
            &mut mini_exact,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        // 污染 B 通道（模拟弱蓝通道叠加透底蓝光）与局域 R 通道（模拟橙红边界光带）
        {
            let dst = mini_exact.data_bytes_mut().unwrap();
            for y in 0..EXACT_SIZE as usize {
                for x in 0..EXACT_SIZE as usize {
                    let p = (y * EXACT_SIZE as usize + x) * 3;
                    let b_noise = (((x * 19 + y * 7) % 23) as i32 - 11) * 2;
                    dst[p] = (dst[p] as i32 + b_noise).clamp(0, 255) as u8;
                    if (28..42).contains(&y) {
                        dst[p + 2] = dst[p + 2].saturating_add(55);
                    }
                }
            }
        }
        let mut mask =
            Mat::new_rows_cols_with_default(EXACT_SIZE, EXACT_SIZE, CV_8UC1, Scalar::all(255.0))
                .unwrap();
        imgproc::circle(
            &mut mask,
            core::Point::new(EXACT_SIZE / 2, EXACT_SIZE / 2),
            10,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        let color_tpl = PreparedZnccTemplate::from_bgr(&mini_exact, &mask)
            .unwrap()
            .unwrap();
        // 确认 G 通道获得显著高于弱 B 通道的能量权重
        let w_b = color_tpl
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 0)
            .map_or(0.0, |(_, w, _)| *w);
        let w_g = color_tpl
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 1)
            .map_or(0.0, |(_, w, _)| *w);
        assert!(
            w_g > w_b * 2.0,
            "expected G channel energy weight ({w_g:.3}) > 2x weak B ({w_b:.3})"
        );

        let mut mini_gray = Mat::default();
        imgproc::cvt_color(
            &mini_exact,
            &mut mini_gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let gray_tpl = PreparedZnccTemplate::from_bgr(&mini_gray, &mask)
            .unwrap()
            .unwrap();

        let expected_world = (
            300.0 - (crop_x as f32 + 130.0),
            300.0 - (crop_y as f32 + 130.0),
        );
        let rough_world = (expected_world.0 + 4.0, expected_world.1 - 4.0);
        let (pos, score) = localizer
            .run_exact_match_for_layer(
                0,
                &color_tpl,
                &mut ExactGraySource::Prepared(&gray_tpl),
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .expect("energy-weighted + dual-gray exact match should succeed");
        assert!(
            score >= 0.78
                && (pos.0 - expected_world.0).abs() < 1.5
                && (pos.1 - expected_world.1).abs() < 1.5,
            "expected high-confidence accurate match, got pos={pos:?} expected={expected_world:?} score={score:.4}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn build_synthetic_terrain_bgr(gw: i32, gh: i32, phase: f32) -> Mat {
        let mut color_hi =
            Mat::new_rows_cols_with_default(gh, gw, core::CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = color_hi.data_bytes_mut().unwrap();
            for y in 0..gh as usize {
                for x in 0..gw as usize {
                    let fx = x as f32;
                    let fy = y as f32;
                    let ridge1 =
                        ((fx * 0.065 + phase).sin() * 24.0 + (fy * 0.058 - phase).cos() * 22.0)
                            + ((fx * 0.14 - fy * 0.11 + phase).sin() * 14.0);
                    let ridge2 =
                        ((fx * 0.032 + fy * 0.041 + phase * 1.7).cos() * 20.0)
                            + ((((x * 13 + y * 29) % 31) as f32 - 15.0) * 1.1);
                    let idx = (y * gw as usize + x) * 3;
                    data[idx] = (122.0 + ridge1 * 0.75 + ridge2 * 0.55).clamp(25.0, 230.0) as u8;
                    data[idx + 1] =
                        (134.0 + ridge1 * 0.90 - ridge2 * 0.40).clamp(25.0, 230.0) as u8;
                    data[idx + 2] =
                        (118.0 - ridge1 * 0.50 + ridge2 * 0.85).clamp(25.0, 230.0) as u8;
                }
            }
        }
        color_hi
    }

    fn write_synthetic_layer_assets(
        dir: &Path,
        layer_id: &str,
        color_hi: &Mat,
    ) {
        use opencv::imgcodecs::imwrite;

        let mut gray_hi = Mat::default();
        imgproc::cvt_color(
            color_hi,
            &mut gray_hi,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut color_coarse = Mat::default();
        imgproc::resize(
            color_hi,
            &mut color_coarse,
            Size::new(color_hi.cols() / 5, color_hi.rows() / 5),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let params = opencv::core::Vector::<i32>::new();
        imwrite(
            dir.join(format!("{layer_id}_color.webp")).as_os_str(),
            &color_coarse,
            &params,
        )
        .unwrap();
        imwrite(
            dir.join(format!("{layer_id}_gray.png")).as_os_str(),
            &gray_hi,
            &params,
        )
        .unwrap();
    }

    /// 对 BGR 图像施加近似等亮度色度扰动（`0.114*dB + 0.587*dG + 0.299*dR ≈ 0`）：
    /// 保持 BT.601 灰度几乎不变的同时可控拉低彩色三通道 ZNCC 分数。
    fn apply_isoluminant_chroma_noise(src: &Mat, amp: f32, freq: f32) -> Mat {
        let mut out = src.try_clone().unwrap();
        let rows = out.rows() as usize;
        let cols = out.cols() as usize;
        let data = out.data_bytes_mut().unwrap();
        for y in 0..rows {
            for x in 0..cols {
                let p = (y * cols + x) * 3;
                let wave = ((x as f32 * freq).sin() * (y as f32 * (freq * 1.13)).cos())
                    + (((x as f32 * (freq * 0.71) + y as f32 * (freq * 0.89)).sin()) * 0.65);
                let delta = wave * amp;
                // dB = +delta, dR = +delta, dG = -(0.114 + 0.299) / 0.587 * delta
                let db = delta;
                let dr = delta;
                let dg = -(0.413 / 0.587) * delta;
                data[p] = (data[p] as f32 + db).clamp(0.0, 255.0) as u8;
                data[p + 1] = (data[p + 1] as f32 + dg).clamp(0.0, 255.0) as u8;
                data[p + 2] = (data[p + 2] as f32 + dr).clamp(0.0, 255.0) as u8;
            }
        }
        out
    }

    #[test]
    fn trim_minimap_mask_edges_scales_proportionally_and_pyramid_mask_not_over_eroded() {
        use opencv::core::CV_8UC1;

        // 1. 基准 156x156 掩膜：顶部 y < 10 与外圈 r > 70 被裁除，内部核心圆完整保留
        let full_156 =
            Mat::new_rows_cols_with_default(156, 156, CV_8UC1, Scalar::all(255.0)).unwrap();
        let trimmed_156 = trim_minimap_mask_edges(&full_156).unwrap();
        assert_eq!(*trimmed_156.at_2d::<u8>(5, 78).unwrap(), 0);
        assert_eq!(*trimmed_156.at_2d::<u8>(9, 78).unwrap(), 0);
        assert_eq!(*trimmed_156.at_2d::<u8>(78, 152).unwrap(), 0);
        assert_eq!(*trimmed_156.at_2d::<u8>(152, 78).unwrap(), 0);
        assert_eq!(*trimmed_156.at_2d::<u8>(78, 78).unwrap(), 255);
        assert_eq!(*trimmed_156.at_2d::<u8>(15, 78).unwrap(), 255);
        assert_eq!(*trimmed_156.at_2d::<u8>(140, 78).unwrap(), 255);

        // 2. 小尺寸等比例内收：不发生硬编码 `- 8` / `.max(16)` 越界
        for size in [4i32, 20, 32, 64] {
            let m =
                Mat::new_rows_cols_with_default(size, size, CV_8UC1, Scalar::all(255.0)).unwrap();
            let t = trim_minimap_mask_edges(&m).unwrap();
            assert_eq!(t.rows(), size);
            assert_eq!(t.cols(), size);
            assert_eq!(*t.at_2d::<u8>(size / 2, size / 2).unwrap(), 255);
            assert_eq!(*t.at_2d::<u8>(0, 0).unwrap(), 0);
        }
        let m32 = Mat::new_rows_cols_with_default(32, 32, CV_8UC1, Scalar::all(255.0)).unwrap();
        let t32 = trim_minimap_mask_edges(&m32).unwrap();
        // 32px 下 rim = 32 * 8 / 156 = 1 -> radius = 15，边界 (16, 0) 被内收裁掉
        assert_eq!(*t32.at_2d::<u8>(0, 16).unwrap(), 0);
        assert_eq!(*t32.at_2d::<u8>(16, 0).unwrap(), 0);

        // 3. 26x26 金字塔掩膜二值化门限 190.0 相比 254.0 显著减少 6x6 min-pooling 过度侵蚀
        let mut realistic_mask = trimmed_156.try_clone().unwrap();
        imgproc::circle(
            &mut realistic_mask,
            core::Point::new(78, 78),
            16,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();
        imgproc::circle(
            &mut realistic_mask,
            core::Point::new(105, 65),
            7,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        let mut mk26_avg = Mat::default();
        imgproc::resize(
            &realistic_mask,
            &mut mk26_avg,
            Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut mk26_strict = Mat::default();
        let mut mk26_relaxed = Mat::default();
        imgproc::threshold(&mk26_avg, &mut mk26_strict, 254.0, 255.0, THRESH_BINARY).unwrap();
        imgproc::threshold(
            &mk26_avg,
            &mut mk26_relaxed,
            PYR_MASK_THRESHOLD,
            255.0,
            THRESH_BINARY,
        )
        .unwrap();
        let nz_strict = core::count_non_zero(&mk26_strict).unwrap();
        let nz_relaxed = core::count_non_zero(&mk26_relaxed).unwrap();
        assert!(
            nz_relaxed > nz_strict && nz_relaxed >= 250,
            "expected relaxed 26x26 mask ({nz_relaxed}) > strict ({nz_strict}) and >= 250 px"
        );
    }

    /// 由 `260x260` 地图块合成逼真的 `212x212` 游戏小地图（含中心 `156x156` 区域内与
    /// `MiniMapPreprocessor::process2` 互逆的半透明白色视角扇区，保证端到端测试准确模拟真实反混合路径）。
    fn render_synthetic_minimap_212(patch_260: &Mat, cam_angle_deg: f32) -> Mat {
        let mut mini_156 = Mat::default();
        imgproc::resize(
            patch_260,
            &mut mini_156,
            Size::new(156, 156),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        {
            let d = mini_156.data_bytes_mut().unwrap();
            for y in 0..156usize {
                for x in 0..156usize {
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let r = dx.hypot(dy);
                    let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                    let diff = ((ang - cam_angle_deg + 540.0).rem_euclid(360.0) - 180.0).abs();
                    if diff <= 45.5 {
                        let a2 = ((137.0 + 1.43 * r).min(255.0)) / 255.0;
                        let p = (y * 156 + x) * 3;
                        for c in 0..3 {
                            let v = (d[p + c] as f32) * a2 + 255.0 * (1.0 - a2);
                            d[p + c] = v.clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            }
        }
        let mut minimap_212 = Mat::new_rows_cols_with_default(
            212,
            212,
            core::CV_8UC3,
            Scalar::new(20.0, 20.0, 20.0, 0.0),
        )
        .unwrap();
        {
            let mut center_roi =
                Mat::roi_mut(&mut minimap_212, Rect::new(28, 28, 156, 156)).unwrap();
            mini_156.copy_to(&mut center_roi).unwrap();
        }
        minimap_212
    }

    #[test]
    fn locate_with_angle_prior_clips_top_compass_arc_and_outer_rim_artifacts() {
        let (gw, gh) = (600i32, 600i32);
        let color_hi = build_synthetic_terrain_bgr(gw, gh, 0.4);

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_rim_clip_e2e_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[{"LayerId":"MapBack_RimClip","Floor":0,"Scale":1.0,"Name":"RimClip","Left":300.0,"Top":300.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        write_synthetic_layer_assets(&dir, "MapBack_RimClip", &color_hi);

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();

        let (crop_x, crop_y) = (170i32, 170i32);
        let expected_world = (
            300.0 - (crop_x as f32 + 130.0),
            300.0 - (crop_y as f32 + 130.0),
        );
        let patch_hi = Mat::roi(&color_hi, Rect::new(crop_x, crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut minimap_212 = render_synthetic_minimap_212(&patch_hi, 0.0);

        // 在中心 156x156 有效区内植入强烈的顶部指南针深蓝弧边（y < 10）与外圈晕影伪影（r >= 71），
        // 验证端到端 locate_with_angle_prior 通过 trim_minimap_mask_edges 将其完整裁除。
        {
            let d = minimap_212.data_bytes_mut().unwrap();
            for y in 0..156usize {
                for x in 0..156usize {
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let r = dx.hypot(dy);
                    let p = ((y + 28) * 212 + (x + 28)) * 3;
                    if y < 10 {
                        // 顶部深蓝「N」指南针弧边
                        d[p] = 180;
                        d[p + 1] = 20;
                        d[p + 2] = 10;
                    } else if r >= 71.0 {
                        // 外圈亮青/高饱和透底伪影
                        d[p] = 250;
                        d[p + 1] = 245;
                        d[p + 2] = 15;
                    }
                }
            }
        }

        // 全局定位（含 0.1x 金字塔 + 0.5x 精匹配）
        let global_out = localizer
            .locate_with_angle_prior(&minimap_212, None, 2, Some(0.0))
            .unwrap()
            .expect("global locate_with_angle_prior should succeed despite top compass + rim artifacts");
        assert!(
            (global_out.game_x - expected_world.0).abs() < 3.0
                && (global_out.game_y - expected_world.1).abs() < 3.0
                && global_out.confidence >= CONFIDENCE_THRESHOLDS[0],
            "global locate degraded: out={global_out:?} expected={expected_world:?}"
        );

        localizer.commit_last_layer();
        let local_out = localizer
            .locate_with_angle_prior(
                &minimap_212,
                Some((expected_world.0 + 4.0, expected_world.1 - 3.0)),
                2,
                Some(0.0),
            )
            .unwrap()
            .expect("local locate_with_angle_prior should succeed");
        assert!(
            (local_out.game_x - expected_world.0).abs() < 3.0
                && (local_out.game_y - expected_world.1).abs() < 3.0
                && local_out.confidence >= CONFIDENCE_THRESHOLDS[0],
            "local locate degraded: out={local_out:?} expected={expected_world:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dual_gray_fallback_recalls_marginal_color_hit_with_cap_and_lazy_build() {
        use opencv::core::CV_8UC1;

        let (gw, gh) = (600i32, 600i32);
        let color_hi = build_synthetic_terrain_bgr(gw, gh, 1.1);

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_dual_gray_recall_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[{"LayerId":"MapBack_DualRecall","Floor":0,"Scale":1.0,"Name":"DualRecall","Left":300.0,"Top":300.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        write_synthetic_layer_assets(&dir, "MapBack_DualRecall", &color_hi);

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();

        let (crop_x, crop_y) = (170i32, 170i32);
        let expected_world = (
            300.0 - (crop_x as f32 + 130.0),
            300.0 - (crop_y as f32 + 130.0),
        );
        let rough_world = (expected_world.0 + 3.0, expected_world.1 - 2.0);
        let patch_hi = Mat::roi(&color_hi, Rect::new(crop_x, crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut mini_clean = Mat::default();
        imgproc::resize(
            &patch_hi,
            &mut mini_clean,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut mask =
            Mat::new_rows_cols_with_default(EXACT_SIZE, EXACT_SIZE, CV_8UC1, Scalar::all(255.0))
                .unwrap();
        imgproc::circle(
            &mut mask,
            core::Point::new(EXACT_SIZE / 2, EXACT_SIZE / 2),
            10,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        // 1. >= 0.76 彩色热路径：LazyGrayTemplate 绝不构建，零额外开销
        let clean_tpl = PreparedZnccTemplate::from_bgr(&mini_clean, &mask)
            .unwrap()
            .unwrap();
        let mut lazy_hot = LazyGrayTemplate::new(mini_clean.try_clone().unwrap(), mask.try_clone().unwrap());
        let (_, hot_score) = localizer
            .run_exact_match_for_layer(
                0,
                &clean_tpl,
                &mut ExactGraySource::Lazy(&mut lazy_hot),
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(hot_score >= CONFIDENCE_THRESHOLDS[0], "hot_score={hot_score:.4}");
        assert!(
            lazy_hot.built.is_none(),
            "hot path >= 0.76 must not construct gray_tpl"
        );

        // 2. 边际彩色正例（0.45 <= val < 0.76）+ 等亮度扰动：灰度兜底触发召回，且分值严格封顶 0.759
        let mini_marginal = apply_isoluminant_chroma_noise(&mini_clean, 30.0, 0.27);
        let marginal_tpl = PreparedZnccTemplate::from_bgr(&mini_marginal, &mask)
            .unwrap()
            .unwrap();
        let (_, color_only_score) = localizer
            .run_exact_match_for_layer(
                0,
                &marginal_tpl,
                &mut ExactGraySource::None,
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(
            color_only_score >= DUAL_GRAY_COLOR_FLOOR
                && color_only_score < CONFIDENCE_THRESHOLDS[0],
            "expected marginal color score in [0.45, 0.76), got {color_only_score:.4}"
        );

        let mut lazy_marginal =
            LazyGrayTemplate::new(mini_marginal.try_clone().unwrap(), mask.try_clone().unwrap());
        let (dual_pos, dual_score) = localizer
            .run_exact_match_for_layer(
                0,
                &marginal_tpl,
                &mut ExactGraySource::Lazy(&mut lazy_marginal),
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(
            lazy_marginal.built.is_some(),
            "marginal color score should lazily build gray_tpl"
        );
        assert!(
            dual_score > color_only_score && dual_score <= DUAL_GRAY_SCORE_CAP + 1e-9,
            "dual gray score must improve over {color_only_score:.4} and cap at {DUAL_GRAY_SCORE_CAP:.4}, got {dual_score:.4}"
        );
        assert!(
            (dual_score - DUAL_GRAY_SCORE_CAP).abs() < 1e-5,
            "expected strong gray evidence to hit cap 0.759, got {dual_score:.6}"
        );
        assert!(
            (dual_pos.0 - expected_world.0).abs() < 1.5
                && (dual_pos.1 - expected_world.1).abs() < 1.5,
            "dual recall position inaccurate: got={dual_pos:?} expected={expected_world:?}"
        );

        // 3. 掩膜内灰度标准差 < 4.0（等亮度纯色度变化）：LazyGrayTemplate 拒绝构建以防放大量化噪声
        let mut flat_base = Mat::new_rows_cols_with_default(
            EXACT_SIZE,
            EXACT_SIZE,
            core::CV_8UC3,
            Scalar::new(128.0, 128.0, 128.0, 0.0),
        )
        .unwrap();
        flat_base = apply_isoluminant_chroma_noise(&flat_base, 35.0, 0.25);
        let mut lazy_low_gray = LazyGrayTemplate::new(flat_base, mask);
        assert!(
            lazy_low_gray.get_or_build().unwrap().is_none(),
            "low grayscale stddev (< 4.0) must refuse building gray_tpl"
        );
        assert!(matches!(lazy_low_gray.built, Some(None)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dual_gray_fallback_rejects_low_color_score_and_spatial_offset() {
        use opencv::core::CV_8UC1;

        let (gw, gh) = (600i32, 600i32);
        let color_hi = build_synthetic_terrain_bgr(gw, gh, 2.3);

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_dual_gray_reject_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[{"LayerId":"MapBack_DualReject","Floor":0,"Scale":1.0,"Name":"DualReject","Left":300.0,"Top":300.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        write_synthetic_layer_assets(&dir, "MapBack_DualReject", &color_hi);

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();

        let (crop_x, crop_y) = (170i32, 170i32);
        let expected_world = (
            300.0 - (crop_x as f32 + 130.0),
            300.0 - (crop_y as f32 + 130.0),
        );
        let rough_world = (expected_world.0 + 2.0, expected_world.1 - 2.0);
        let patch_hi = Mat::roi(&color_hi, Rect::new(crop_x, crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut mini_clean = Mat::default();
        imgproc::resize(
            &patch_hi,
            &mut mini_clean,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut mask =
            Mat::new_rows_cols_with_default(EXACT_SIZE, EXACT_SIZE, CV_8UC1, Scalar::all(255.0))
                .unwrap();
        imgproc::circle(
            &mut mask,
            core::Point::new(EXACT_SIZE / 2, EXACT_SIZE / 2),
            10,
            Scalar::all(0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        // 反例 1：Brovey 彩色分低于底线（< 0.45），即使灰度纹理完全一致也不得触发灰度兜底
        let mini_bad_color = apply_isoluminant_chroma_noise(&mini_clean, 95.0, 0.29);
        let bad_color_tpl = PreparedZnccTemplate::from_bgr(&mini_bad_color, &mask)
            .unwrap()
            .unwrap();
        let mut lazy_bad =
            LazyGrayTemplate::new(mini_bad_color.try_clone().unwrap(), mask.try_clone().unwrap());
        let (_, bad_score) = localizer
            .run_exact_match_for_layer(
                0,
                &bad_color_tpl,
                &mut ExactGraySource::Lazy(&mut lazy_bad),
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(
            bad_score < DUAL_GRAY_COLOR_FLOOR,
            "expected low color score < 0.45, got {bad_score:.4}"
        );
        assert!(
            lazy_bad.built.is_none(),
            "color score below 0.45 must skip lazy gray fallback completely"
        );

        // 反例 2：彩色分在边际区间 [0.45, 0.76)，但灰度峰与彩色峰偏移 5 px（> 2.5 px），必须拒收
        let mini_marginal = apply_isoluminant_chroma_noise(&mini_clean, 30.0, 0.27);
        let marginal_tpl = PreparedZnccTemplate::from_bgr(&mini_marginal, &mask)
            .unwrap()
            .unwrap();
        let (color_pos, color_score) = localizer
            .run_exact_match_for_layer(
                0,
                &marginal_tpl,
                &mut ExactGraySource::None,
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(
            color_score >= DUAL_GRAY_COLOR_FLOOR && color_score < CONFIDENCE_THRESHOLDS[0],
            "expected marginal color score, got {color_score:.4}"
        );

        // 构造偏移 5px@0.5x（10px@1.0x）的强匹配灰度模板
        let shifted_patch = Mat::roi(&color_hi, Rect::new(crop_x + 10, crop_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let mut shifted_small = Mat::default();
        imgproc::resize(
            &shifted_patch,
            &mut shifted_small,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut shifted_gray = Mat::default();
        imgproc::cvt_color(
            &shifted_small,
            &mut shifted_gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let shifted_gray_tpl = PreparedZnccTemplate::from_bgr(&shifted_gray, &mask)
            .unwrap()
            .unwrap();

        let (offset_pos, offset_score) = localizer
            .run_exact_match_for_layer(
                0,
                &marginal_tpl,
                &mut ExactGraySource::Prepared(&shifted_gray_tpl),
                rough_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(
            (offset_score - color_score).abs() < 1e-6
                && (offset_pos.0 - color_pos.0).abs() < 1e-4
                && (offset_pos.1 - color_pos.1).abs() < 1e-4,
            "spatially shifted gray peak (> 2.5px) must be rejected: color=({color_pos:?}, {color_score:.4}) got=({offset_pos:?}, {offset_score:.4})"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dual_gray_fallback_never_overrides_pure_color_tier_or_hijacks_early_stop() {
        let (gw, gh) = (600i32, 600i32);
        // Tier 2 真实地下层：干净彩色地形，查询位置在 (210, 160) -> 世界坐标 (-40, 10)
        let tier2_map = build_synthetic_terrain_bgr(gw, gh, 3.1);
        let (true_x, true_y) = (210i32, 160i32);
        let expected_tier2_world = (
            300.0 - (true_x as f32 + 130.0),
            300.0 - (true_y as f32 + 130.0),
        );
        let true_patch = Mat::roi(&tier2_map, Rect::new(true_x, true_y, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();

        // Tier 0 地表诱饵层：背景为另一地形，但在 (160, 180) 植入施加了高频等亮度色度扰动的同款块：
        // - 0.1x/0.2x 粗匹配时高频色度噪声被平滑掉，粗匹配分 >= 0.68 触发 Tier 0 早停精排检查；
        // - 0.5x 精匹配时 Brovey 彩色分落入边际区间 [0.45, 0.76)，灰度兜底给出封顶 0.759；
        // - 因为 0.759 < 0.76，绝不能触发 Tier 0 早停，也绝不能反超 Tier 2 的纯彩色 >= 0.76 命中。
        let mut tier0_map = build_synthetic_terrain_bgr(gw, gh, 0.2);
        let perturbed_patch = apply_isoluminant_chroma_noise(&true_patch, 52.0, 0.26);
        {
            let mut dst = Mat::roi_mut(&mut tier0_map, Rect::new(160, 180, 260, 260)).unwrap();
            perturbed_patch.copy_to(&mut dst).unwrap();
        }

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_dual_gray_tier_inversion_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[
            {"LayerId":"MapBack_00","Floor":0,"Scale":1.0,"Name":"SurfaceDecoy","Left":300.0,"Top":300.0,"IsOverSize":true},
            {"LayerId":"LayeredMap_01_-1","Floor":-1,"Scale":1.0,"Name":"UndergroundTrue","Left":300.0,"Top":300.0,"IsOverSize":true}
        ]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        write_synthetic_layer_assets(&dir, "MapBack_00", &tier0_map);
        write_synthetic_layer_assets(&dir, "LayeredMap_01_-1", &tier2_map);

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::AllLayers).unwrap();
        localizer.ensure_loaded().unwrap();
        assert_eq!(localizer.loaded_layer_count(), 2);

        // 构造逼真的 212x212 查询小地图（含视角扇区，中心 156x156 对应 true_patch）
        let minimap_212 = render_synthetic_minimap_212(&true_patch, 0.0);

        // 先验证 Tier 0 诱饵层在纯彩色下确实处于边际区间且灰度兜底封顶 0.759
        let tier0_idx = localizer
            .layers
            .iter()
            .position(|l| l.layer_id == "MapBack_00")
            .unwrap();
        let decoy_world = (300.0 - (160.0 + 130.0), 300.0 - (180.0 + 130.0));
        let (mini_proc, mask_raw, _, _, _) = localizer
            .preprocessor
            .get_minimap_and_mask_with_prior(&minimap_212, Some(0.0))
            .unwrap();
        let mask_trim = trim_minimap_mask_edges(&mask_raw).unwrap();
        let mut mini_ex = Mat::default();
        let mut mk_avg = Mat::default();
        let mut mk_ex = Mat::default();
        imgproc::resize(
            &mini_proc,
            &mut mini_ex,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        imgproc::resize(
            &mask_trim,
            &mut mk_avg,
            Size::new(EXACT_SIZE, EXACT_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        imgproc::threshold(&mk_avg, &mut mk_ex, 254.0, 255.0, THRESH_BINARY).unwrap();
        let color_tpl = PreparedZnccTemplate::from_bgr(&mini_ex, &mk_ex)
            .unwrap()
            .unwrap();
        let (_, t0_color_score) = localizer
            .run_exact_match_for_layer(
                tier0_idx,
                &color_tpl,
                &mut ExactGraySource::None,
                decoy_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        let mut t0_lazy = LazyGrayTemplate::new(mini_ex, mk_ex);
        let (_, t0_dual_score) = localizer
            .run_exact_match_for_layer(
                tier0_idx,
                &color_tpl,
                &mut ExactGraySource::Lazy(&mut t0_lazy),
                decoy_world,
                EXACT_SEARCH_RADIUS,
            )
            .unwrap()
            .unwrap();
        assert!(
            t0_color_score >= DUAL_GRAY_COLOR_FLOOR && t0_color_score < CONFIDENCE_THRESHOLDS[0],
            "Tier 0 decoy color score should be marginal [0.45, 0.76), got {t0_color_score:.4}"
        );
        assert!(
            t0_dual_score > t0_color_score && t0_dual_score <= DUAL_GRAY_SCORE_CAP + 1e-9,
            "Tier 0 decoy dual gray score should be capped at 0.759, got {t0_dual_score:.4}"
        );

        // 端到端全局定位：Tier 2 纯彩色命中（>= 0.76）必须胜出，绝不能被 Tier 0 的 0.759 灰度兜底截胡或反超
        let out = localizer
            .locate_with_angle_prior(&minimap_212, None, 2, Some(0.0))
            .unwrap()
            .expect("global locate should return Tier 2 pure-color match");
        assert_eq!(
            out.floor, -1,
            "Tier 0 gray fallback must not hijack early-stop or override Tier 2 pure-color layer; got {out:?}"
        );
        assert!(
            out.confidence >= CONFIDENCE_THRESHOLDS[0]
                && (out.game_x - expected_tier2_world.0).abs() < 3.0
                && (out.game_y - expected_tier2_world.1).abs() < 3.0,
            "expected Tier 2 accurate high-conf match near {expected_tier2_world:?}, got {out:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locate_pose_view_recovers_scale_rotation_and_character_angle() {
        let (gw, gh) = (1000i32, 1000i32);
        // 构造含局部非周期高斯丘陵、多频道路与悬崖边界的合成彩色地形（真实模拟提瓦特地表）
        let mut color_hi =
            Mat::new_rows_cols_with_default(gh, gw, core::CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = color_hi.data_bytes_mut().unwrap();
            let mut rng = 0x5EED_9876_1234_ABCDu64;
            let mut blobs = Vec::with_capacity(64);
            for _ in 0..64 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let bx = 120.0 + ((rng & 0xFFFF) as f32 / 65535.0) * 760.0;
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let by = 120.0 + ((rng & 0xFFFF) as f32 / 65535.0) * 760.0;
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let amp = if (rng & 1) == 0 { 55.0 } else { -48.0 };
                let rad2 = 400.0 + ((rng & 0xFF) as f32) * 8.0;
                blobs.push((bx, by, amp, rad2));
            }
            for y in 0..gh as usize {
                for x in 0..gw as usize {
                    let fx = x as f32;
                    let fy = y as f32;
                    let mut h_val = 0.0f32;
                    for &(bx, by, amp, rad2) in &blobs {
                        let d2 = (fx - bx) * (fx - bx) + (fy - by) * (fy - by);
                        if d2 < rad2 * 4.5 {
                            h_val += amp * (-d2 / rad2).exp();
                        }
                    }
                    let road = if ((fx - 490.0) * 0.6 + (fy - 510.0) * 0.8).abs() < 14.0 {
                        35.0
                    } else {
                        0.0
                    };
                    let tex = (fx * 0.13).sin() * 14.0 + (fy * 0.17).cos() * 12.0;
                    let idx = (y * gw as usize + x) * 3;
                    data[idx] = (115.0 + h_val * 0.7 + tex * 0.8 - road * 0.6).clamp(18.0, 238.0) as u8;
                    data[idx + 1] = (132.0 + h_val * 0.9 + tex + road * 0.4).clamp(18.0, 238.0) as u8;
                    data[idx + 2] = (120.0 + h_val * 0.5 + tex * 0.6 + road).clamp(18.0, 238.0) as u8;
                }
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_pose_rescue_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let manifest = r#"[
            {"LayerId":"MapBack_PoseTest","Floor":0,"Scale":1.0,"Name":"PoseTest","Left":500.0,"Top":500.0,"IsOverSize":true},
            {"LayerId":"LayeredMap_Tiny_-1","Floor":-1,"Scale":1.0,"Name":"TinyGuard","Left":500.0,"Top":500.0,"IsOverSize":true}
        ]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        write_synthetic_layer_assets(&dir, "MapBack_PoseTest", &color_hi);

        // 同时构造一个 0.2x 仅 30×30 (< 52px, >= 26px) 的极小层验证小图层防缩放护栏不会 panic
        let tiny_hi = build_synthetic_terrain_bgr(150, 150, 1.5);
        write_synthetic_layer_assets(&dir, "LayeredMap_Tiny_-1", &tiny_hi);

        let mut localizer =
            TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::AllLayers).unwrap();
        localizer.ensure_loaded().unwrap();

        let target_cx = 480.0f32;
        let target_cy = 520.0f32;
        let expected_world = (500.0 - target_cx, 500.0 - target_cy);

        let warp_minimap_212 = |rot_deg: f32, map_scale_gt: f32, char_deg: f32| -> Mat {
            // map_scale_gt = 260 / world_span => 156px crop spans 260 / map_scale_gt world units
            let s_q_to_hi = 260.0 / (156.0 * map_scale_gt);
            let rad = rot_deg.to_radians();
            let (sin_t, cos_t) = rad.sin_cos();
            let qcx = 77.5f32;
            let qcy = 77.5f32;
            let mut mini_156 = Mat::new_rows_cols_with_default(
                156,
                156,
                core::CV_8UC3,
                Scalar::all(0.0),
            )
            .unwrap();
            let src_bytes = color_hi.data_bytes().unwrap();
            let dst_bytes = mini_156.data_bytes_mut().unwrap();
            for y in 0..156usize {
                for x in 0..156usize {
                    let dx = x as f32 - qcx;
                    let dy = y as f32 - qcy;
                    let sx = target_cx + s_q_to_hi * (cos_t * dx - sin_t * dy);
                    let sy = target_cy + s_q_to_hi * (sin_t * dx + cos_t * dy);
                    let ix = sx.round().clamp(0.0, (gw - 1) as f32) as usize;
                    let iy = sy.round().clamp(0.0, (gh - 1) as f32) as usize;
                    let sp = (iy * gw as usize + ix) * 3;
                    let dp = (y * 156 + x) * 3;
                    dst_bytes[dp] = src_bytes[sp];
                    dst_bytes[dp + 1] = src_bytes[sp + 1];
                    dst_bytes[dp + 2] = src_bytes[sp + 2];
                }
            }
            // 叠加与 MiniMapPreprocessor 互逆的 0° 白色视角扇区
            for y in 0..156usize {
                for x in 0..156usize {
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let r = dx.hypot(dy);
                    let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                    let diff = ((ang - 0.0 + 540.0).rem_euclid(360.0) - 180.0).abs();
                    if diff <= 45.5 {
                        let a2 = ((137.0 + 1.43 * r).min(255.0)) / 255.0;
                        let dp = (y * 156 + x) * 3;
                        for c in 0..3 {
                            let v = (dst_bytes[dp + c] as f32) * a2 + 255.0 * (1.0 - a2);
                            dst_bytes[dp + c] = v.clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            }
            let mut canvas = Mat::new_rows_cols_with_default(
                212,
                212,
                core::CV_8UC3,
                Scalar::new(20.0, 20.0, 20.0, 0.0),
            )
            .unwrap();
            {
                let mut roi = Mat::roi_mut(&mut canvas, Rect::new(28, 28, 156, 156)).unwrap();
                mini_156.copy_to(&mut roi).unwrap();
            }
            // 在中心绘制蓝色玩家箭头
            let c = canvas.data_bytes_mut().unwrap();
            let crad = char_deg.to_radians();
            let (cs, cc) = crad.sin_cos();
            for y in 86..126usize {
                for x in 86..126usize {
                    let dx = x as f32 - 106.0;
                    let dy = y as f32 - 106.0;
                    let u = cc * dx + cs * dy;
                    let v = (-cs * dx + cc * dy).abs();
                    if u >= -5.0 && u <= 13.0 {
                        let hw = 7.0 * (13.0 - u) / 18.0;
                        if v <= hw {
                            let p = (y * 212 + x) * 3;
                            c[p] = 255;
                            c[p + 1] = 225;
                            c[p + 2] = 4;
                        }
                    }
                }
            }
            canvas
        };

        fn make_view(m: &Mat) -> crate::ImageView<'_> {
            crate::ImageView::try_new(
                m.data_bytes().unwrap(),
                m.cols() as u32,
                m.rows() as u32,
                m.mat_step()[0],
                crate::ImageFormat::Bgr24,
            )
            .unwrap()
        }

        // 1. 常规全局 + 追踪快路径
        let m_norm = warp_minimap_212(0.0, 1.0, 42.0);
        let pose_g = localizer
            .locate_pose_view(make_view(&m_norm), None, 2, Some(0.0))
            .unwrap()
            .expect("global canonical locate_pose_view");
        assert!((pose_g.base.game_x - expected_world.0).abs() < 3.0);
        assert!((pose_g.base.game_y - expected_world.1).abs() < 3.0);
        assert!((pose_g.map_scale - 1.0).abs() < 0.05, "scale={}", pose_g.map_scale);
        assert!(pose_g.map_rotation_deg.abs() < 2.0, "rot={}", pose_g.map_rotation_deg);
        let c_ang = pose_g.character_angle.expect("character_angle");
        assert!(
            crate::math_loc::shortest_angle_diff_deg(c_ang, 42.0).abs() < 5.0,
            "char_angle={c_ang}"
        );

        localizer.commit_last_layer();
        let pose_t = localizer
            .locate_pose_view(
                make_view(&m_norm),
                Some((expected_world.0 + 3.0, expected_world.1 - 3.0)),
                2,
                Some(0.0),
            )
            .unwrap()
            .expect("tracking fast-path locate_pose_view");
        assert!((pose_t.base.game_x - expected_world.0).abs() < 2.5);
        assert!((pose_t.base.game_y - expected_world.1).abs() < 2.5);

        // 2. 局部与全局旋转缩放救援（-35° & 1.20x 放大）
        let m_rot_scale = warp_minimap_212(-35.0, 1.20, -110.0);
        let pose_local_rescue = localizer
            .locate_pose_view(
                make_view(&m_rot_scale),
                Some((expected_world.0 + 8.0, expected_world.1 - 6.0)),
                2,
                Some(0.0),
            )
            .unwrap()
            .expect("local scale/rotation rescue");
        assert!(
            (pose_local_rescue.base.game_x - expected_world.0).abs() < 4.0
                && (pose_local_rescue.base.game_y - expected_world.1).abs() < 4.0,
            "local rescue pos={:?} expected={expected_world:?} conf={:.4} scale={:.3} rot={:.2}",
            (pose_local_rescue.base.game_x, pose_local_rescue.base.game_y),
            pose_local_rescue.base.confidence,
            pose_local_rescue.map_scale,
            pose_local_rescue.map_rotation_deg
        );
        assert!(
            (pose_local_rescue.map_scale - 1.20).abs() < 0.08,
            "local rescue map_scale={}",
            pose_local_rescue.map_scale
        );
        assert!(
            crate::math_loc::shortest_angle_diff_deg(pose_local_rescue.map_rotation_deg, -35.0).abs() < 3.0,
            "local rescue rot={}",
            pose_local_rescue.map_rotation_deg
        );

        let pose_global_rescue = localizer
            .locate_pose_view(make_view(&m_rot_scale), None, 2, Some(0.0))
            .unwrap()
            .expect("global scale/rotation rescue");
        assert!(
            (pose_global_rescue.base.game_x - expected_world.0).abs() < 5.0
                && (pose_global_rescue.base.game_y - expected_world.1).abs() < 5.0,
            "global rescue pos={:?} expected={expected_world:?}",
            (pose_global_rescue.base.game_x, pose_global_rescue.base.game_y)
        );
        assert!(
            (pose_global_rescue.map_scale - 1.20).abs() < 0.10,
            "global rescue map_scale={}",
            pose_global_rescue.map_scale
        );
        assert!(
            crate::math_loc::shortest_angle_diff_deg(pose_global_rescue.map_rotation_deg, -35.0).abs() < 4.0,
            "global rescue rot={}",
            pose_global_rescue.map_rotation_deg
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_finite_and_extreme_prev_game_pos_without_panic() {
        let _ = TemplateMapLayer::search_rect(i32::MIN, i32::MAX, 50, 130);
        let _ = TemplateMapLayer::search_rect(i32::MAX, i32::MIN, 50, 130);

        let terrain = build_synthetic_terrain_bgr(400, 400, 1.0);
        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_teyvat_nonfinite_prev_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = r#"[{"LayerId":"MapBack_00","Floor":0,"Scale":1.0,"Name":"Test","Left":200.0,"Top":200.0,"IsOverSize":true}]"#;
        fs::write(dir.join("mapback_info.json"), manifest).unwrap();
        write_synthetic_layer_assets(&dir, "MapBack_00", &terrain);

        let mut localizer = TeyvatMiniMapLocalizer::new(&dir, LayerLoadScope::SurfaceOnly).unwrap();
        localizer.ensure_loaded().unwrap();

        let patch = Mat::roi(&terrain, Rect::new(70, 70, 260, 260))
            .unwrap()
            .try_clone()
            .unwrap();
        let minimap = render_synthetic_minimap_212(&patch, 0.0);
        let view = crate::ImageView::try_new(
            minimap.data_bytes().unwrap(),
            212,
            212,
            minimap.mat_step()[0],
            crate::ImageFormat::Bgr24,
        )
        .unwrap();

        // 先正常定位并提交 prev_layer_idx，确保若无边界保护会直接走入追踪快路径算术溢出
        assert!(localizer.locate_pose_view(view, None, 2, Some(0.0)).unwrap().is_some());
        localizer.commit_last_layer();

        for bad_pos in [
            (f32::INFINITY, 0.0),
            (f32::NAN, f32::NEG_INFINITY),
            (1e9, -1e9),
        ] {
            assert!(
                localizer
                    .locate_pose_view(view, Some(bad_pos), 2, Some(0.0))
                    .unwrap()
                    .is_none(),
                "locate_pose_view must safely return Ok(None) for {bad_pos:?}"
            );
            assert!(
                localizer
                    .locate_baseline_view(view, Some(bad_pos), 2, Some(0.0))
                    .unwrap()
                    .is_none(),
                "locate_baseline_view must safely return Ok(None) for {bad_pos:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
