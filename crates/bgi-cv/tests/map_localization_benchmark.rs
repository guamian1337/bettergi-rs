//! 可复现的小地图与大地图「基线 vs 新实现」基准对比评测（Milestone M4）。
//!
//! - 固定随机种子 `0xB61_2026_0001`，在完全相同的输入上对比以下 5 组实现：
//!   1. `TeyvatMiniMapLocalizer`: `locate_baseline_view` vs `locate_pose_view`
//!   2. `MiniMapSiftLocalizer`: `locate_baseline_view` vs `locate_pose_view`
//!   3. `BigMapSiftMatcher`: `locate_big_map_rect_baseline_view` vs `locate_big_map_pose_view` (+ `locate_big_map_pose_stateless_view` 一致性)
//!   4. `SubMapSiftMatcher`: `locate_big_map_rect_baseline_view` vs `locate_big_map_pose_view` (+ `locate_minimap_baseline_view` vs `locate_minimap_pose_view`)
//!   5. 角色朝向: `compute_character_orientation_baseline_view` vs `compute_character_orientation_f32_view` (+ `MiniMapPreprocessor` 视角朝向)
//! - 同时覆盖真实 `assets/Map/` 数据集（磁盘存在时）与零外部依赖合成真值数据集（CI 永不静默跳过）。
//!
//! 运行命令：
//! `cargo test --release -p bgi-cv --test map_localization_benchmark -- --nocapture`

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bgi_cv::math_loc::{
    BigMapMatchSource, BigMapPoseOutput, MiniMapPoseOutput, shortest_angle_diff_deg,
};
use bgi_cv::orientation::{
    MiniMapPreprocessor, compute_character_orientation_baseline_view,
    compute_character_orientation_f32_view,
};
use bgi_cv::sift_map::{
    BIGMAP_256_SCALE_TO_2048, BigMapSiftMatcher, MiniMapSiftLocalizer, SceneMapKind,
    SubMapSiftMatcher,
};
use bgi_cv::teyvat_minimap::{
    LayerLoadScope, LazyLoadStats, MapLocConfig, MapMemoryStats, MapPerfPreset,
    TeyvatMiniMapLocalizer,
};
use bgi_cv::{CvImage, ImageFormat, OwnedImage};
use opencv::core::{self, Mat, MatTraitConst, MatTraitConstManual, Size};
use opencv::imgcodecs::imwrite;
use opencv::imgproc::{self, INTER_AREA};
use opencv::prelude::MatTraitManual;
use serde::Deserialize;

const BENCH_SEED: u64 = 0xB61_2026_0001;

// ============================================================================
// 确定性随机数与统计/表格打印工具
// ============================================================================

#[derive(Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32)
    }

    fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

struct TempBenchDir(PathBuf);

impl TempBenchDir {
    fn new(prefix: &str) -> Self {
        let p = std::env::temp_dir().join(format!("{prefix}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default, Clone)]
struct BenchStats {
    latencies_ms: Vec<f64>,
    pos_errors: Vec<f64>,
    total_cases: usize,
    successes: usize,
    cam_angle_errs: Vec<f64>,
    char_angle_errs: Vec<f64>,
    map_rot_errs: Vec<f64>,
    map_scale_rel_errs: Vec<f64>,
    bigmap_rot_errs: Vec<f64>,
    bigmap_zoom_errs: Vec<f64>,
    bigmap_scale_rel_errs: Vec<f64>,
}

impl BenchStats {
    fn mean(xs: &[f64]) -> f64 {
        if xs.is_empty() {
            0.0
        } else {
            xs.iter().sum::<f64>() / (xs.len() as f64)
        }
    }

    fn percentile(xs: &[f64], p: f64) -> f64 {
        if xs.is_empty() {
            return 0.0;
        }
        let mut sorted = xs.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let idx = ((sorted.len() as f64) * p).ceil() as usize;
        sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
    }

    fn p50(xs: &[f64]) -> f64 {
        Self::percentile(xs, 0.50)
    }

    fn p95(xs: &[f64]) -> f64 {
        Self::percentile(xs, 0.95)
    }

    fn max_val(xs: &[f64]) -> f64 {
        xs.iter().copied().fold(0.0f64, f64::max)
    }

    fn mean_ms(&self) -> f64 {
        Self::mean(&self.latencies_ms)
    }

    fn p50_ms(&self) -> f64 {
        Self::p50(&self.latencies_ms)
    }

    fn p95_ms(&self) -> f64 {
        Self::p95(&self.latencies_ms)
    }

    fn max_ms(&self) -> f64 {
        Self::max_val(&self.latencies_ms)
    }

    fn mean_pos_err(&self) -> f64 {
        Self::mean(&self.pos_errors)
    }

    fn p95_pos_err(&self) -> f64 {
        Self::p95(&self.pos_errors)
    }

    fn success_rate(&self) -> f64 {
        if self.total_cases == 0 {
            0.0
        } else {
            (self.successes as f64) / (self.total_cases as f64)
        }
    }
}

fn matched_pos_means(
    base_errs: &[Option<f64>],
    new_errs: &[Option<f64>],
) -> (f64, f64, usize) {
    let mut b_sum = 0.0f64;
    let mut n_sum = 0.0f64;
    let mut cnt = 0usize;
    for (b, n) in base_errs.iter().zip(new_errs.iter()) {
        if let (Some(be), Some(ne)) = (b, n) {
            b_sum += *be;
            n_sum += *ne;
            cnt += 1;
        }
    }
    if cnt == 0 {
        (0.0, 0.0, 0)
    } else {
        (b_sum / (cnt as f64), n_sum / (cnt as f64), cnt)
    }
}

fn print_latency_dist_row(name: &str, s: &BenchStats) {
    println!(
        "| {name:<34} | {:>5} | {:>7.2} | {:>7.2} | {:>7.2} | {:>7.2} |",
        s.total_cases,
        s.mean_ms(),
        s.p50_ms(),
        s.p95_ms(),
        s.max_ms(),
    );
}

fn print_latency_dist_header(title: &str) {
    println!("\n=== {title} ===");
    println!(
        "| {:<34} | {:>5} | {:>7} | {:>7} | {:>7} | {:>7} |",
        "Subset (New path)", "N", "Mean ms", "P50 ms", "P95 ms", "Max ms"
    );
    println!(
        "|{:-<36}|{:-<7}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|",
        "", "", "", "", "", ""
    );
}

fn resolve_failed_frames_dir() -> Option<PathBuf> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let dbg = base.join("target").join("debug").join("log").join("failed");
    if dbg.is_dir() {
        return Some(dbg);
    }
    let rel = base.join("target").join("release").join("log").join("failed");
    if rel.is_dir() {
        return Some(rel);
    }
    None
}

fn bench_phase_mark(name: &str, start: Instant) {
    println!("[PHASE {:>7.2}s] {name}", start.elapsed().as_secs_f64());
}

fn bench_preset_label() -> String {
    match std::env::var("BGI_BENCH_PRESET")
        .ok()
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("low") | Some("low_memory") | Some("lowmemory") => "low".to_string(),
        Some("high") | Some("high_speed") | Some("highspeed") => "high".to_string(),
        Some("balanced") | None | Some("") => "balanced".to_string(),
        Some(other) => other.to_string(),
    }
}

fn bench_config_from_env(scope_override: Option<LayerLoadScope>) -> MapLocConfig {
    let preset = match std::env::var("BGI_BENCH_PRESET")
        .ok()
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("low") | Some("low_memory") | Some("lowmemory") => MapPerfPreset::LowMemory,
        Some("high") | Some("high_speed") | Some("highspeed") => MapPerfPreset::HighSpeed,
        _ => MapPerfPreset::Balanced,
    };
    let mut cfg = MapLocConfig::from_preset(preset);
    if let Some(scope) = scope_override {
        cfg.load_scope = scope;
    }
    if let Ok(v) = std::env::var("BGI_BENCH_WORKERS")
        && let Ok(n) = v.trim().parse::<usize>()
    {
        cfg.max_scan_workers = n.max(1);
    }
    if let Ok(v) = std::env::var("BGI_BENCH_COARSE_MIB")
        && let Ok(n) = v.trim().parse::<usize>()
    {
        cfg.coarse_budget_bytes = n * 1024 * 1024;
    }
    if let Ok(v) = std::env::var("BGI_BENCH_SPARSE_MIB")
        && let Ok(n) = v.trim().parse::<usize>()
    {
        cfg.sparse_fine_budget_bytes = n * 1024 * 1024;
    }
    if let Ok(v) = std::env::var("BGI_BENCH_TIER0_FFT") {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => cfg.tier0_fft_cache = true,
            "0" | "false" | "off" | "no" => cfg.tier0_fft_cache = false,
            _ => {}
        }
    }
    if let Ok(v) = std::env::var("BGI_BENCH_TOP_K")
        && let Ok(n) = v.trim().parse::<usize>()
    {
        cfg.tier0_fallback_top_k = n;
    }
    cfg
}

fn print_memory_stats(label: &str, stats: &MapMemoryStats) {
    let mib = |b: usize| b as f64 / (1024.0 * 1024.0);
    println!(
        "[MEM] {label}: total={:.2} MiB (pyramid={:.2}, coarse={:.2}, sparse_fine={:.2}, rescue={:.2}, tile_cache={:.2}, tier0_fft={:.2})",
        mib(stats.total_bytes()),
        mib(stats.pyramid_bytes),
        mib(stats.coarse_bytes),
        mib(stats.sparse_fine_bytes),
        mib(stats.rescue_bytes),
        mib(stats.tile_cache_bytes),
        mib(stats.tier0_fft_cache_bytes),
    );
}

fn print_lazy_stats(label: &str, st: &LazyLoadStats) {
    println!(
        "[LAZY] {label}: total={} ({:.1}ms) | sparse={} ({:.1}ms), coarse={} ({:.1}ms), rescue={} ({:.1}ms, reused_sparse={})",
        st.total_loads(),
        st.total_ms(),
        st.sparse_fine_loads,
        st.sparse_fine_ms,
        st.coarse_loads,
        st.coarse_ms,
        st.rescue_loads,
        st.rescue_ms,
        st.rescue_reused_sparse,
    );
}

fn print_comparison_row(name: &str, base: &BenchStats, new_s: &BenchStats) {
    let speedup = if new_s.mean_ms() > 1e-6 {
        base.mean_ms() / new_s.mean_ms()
    } else {
        0.0
    };
    println!(
        "| {name:<34} | {:>7.2} | {:>7.2} | {:>7.2} | {:>7.2} | {:>6.2}x | {:>6.1}% | {:>6.1}% | {:>7.2} | {:>7.2} | {:>7.2} |",
        base.mean_ms(),
        base.p95_ms(),
        new_s.mean_ms(),
        new_s.p95_ms(),
        speedup,
        base.success_rate() * 100.0,
        new_s.success_rate() * 100.0,
        base.mean_pos_err(),
        new_s.mean_pos_err(),
        new_s.p95_pos_err(),
    );
}

fn print_table_header(title: &str) {
    println!("\n=== {title} ===");
    println!(
        "| {:<34} | {:>7} | {:>7} | {:>7} | {:>7} | {:>7} | {:>7} | {:>7} | {:>7} | {:>7} | {:>7} |",
        "Pairing / Subset",
        "Base ms",
        "BaseP95",
        "New ms",
        "NewP95m",
        "Speedup",
        "Base OK",
        "New OK",
        "BaseErr",
        "NewErr",
        "NewP95",
    );
    println!(
        "|{:-<36}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|",
        "", "", "", "", "", "", "", "", "", "", ""
    );
}

// ============================================================================
// 图像合成与重采样辅助（纯 Rust + CvImage，保持精确亚像素几何真值）
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LayerInfoItem {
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

#[inline]
fn sample_u8_bilinear(data: &[u8], w: usize, h: usize, ch: usize, x: f64, y: f64, c: usize) -> f32 {
    let cx = x.clamp(0.0, (w - 1) as f64);
    let cy = y.clamp(0.0, (h - 1) as f64);
    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = (cx - x0 as f64) as f32;
    let fy = (cy - y0 as f64) as f32;
    let v00 = data[(y0 * w + x0) * ch + c] as f32;
    let v10 = data[(y0 * w + x1) * ch + c] as f32;
    let v01 = data[(y1 * w + x0) * ch + c] as f32;
    let v11 = data[(y1 * w + x1) * ch + c] as f32;
    v00 * (1.0 - fx) * (1.0 - fy)
        + v10 * fx * (1.0 - fy)
        + v01 * (1.0 - fx) * fy
        + v11 * fx * fy
}

#[derive(Clone, Copy)]
enum MinimapAugment {
    None,
    RedFog,
    PurpleFog,
    SatRedChannel,
}

/// 从 `1.0x` 地图（彩色或 Brovey 重建色度）按给定中心 `(map_cx, map_cy)`、缩放倍率 `crop_scale`（`>1` 放大）、
/// 旋转角 `rot_deg`、镜头视角扇区 `cam_angle_deg` 与角色箭头角 `char_angle_deg` 生成 `212×212` `Bgr24` 小地图。
#[allow(clippy::too_many_arguments)]
fn render_minimap_212_from_1x(
    hi_bgr: &[u8],
    hi_w: usize,
    hi_h: usize,
    map_cx: f64,
    map_cy: f64,
    crop_scale: f32,
    rot_deg: f32,
    cam_angle_deg: f32,
    char_angle_deg: Option<f32>,
    augment: MinimapAugment,
) -> OwnedImage {
    // 156px 标准小地图对应 260px @ 1.0x；放大 crop_scale 倍时每屏幕像素跨越 260 / (156 * crop_scale) px
    let s_q_to_hi = 260.0 / (156.0 * (crop_scale as f64));
    let rad = (rot_deg as f64).to_radians();
    let (sin_t, cos_t) = rad.sin_cos();
    let qcx = 77.5f64;
    let qcy = 77.5f64;

    let mut mini_156 = vec![0u8; 156 * 156 * 3];
    for y in 0..156usize {
        for x in 0..156usize {
            let dx = x as f64 - qcx;
            let dy = y as f64 - qcy;
            let sx = map_cx + s_q_to_hi * (cos_t * dx - sin_t * dy);
            let sy = map_cy + s_q_to_hi * (sin_t * dx + cos_t * dy);
            let b = sample_u8_bilinear(hi_bgr, hi_w, hi_h, 3, sx, sy, 0);
            let g = sample_u8_bilinear(hi_bgr, hi_w, hi_h, 3, sx, sy, 1);
            let r = sample_u8_bilinear(hi_bgr, hi_w, hi_h, 3, sx, sy, 2);
            let (nb, ng, nr) = match augment {
                MinimapAugment::None => (b, g, r),
                MinimapAugment::RedFog => (b * 0.70 + 18.0, g * 0.72 + 22.0, r * 0.90 + 48.0),
                MinimapAugment::PurpleFog => (b * 0.92 + 44.0, g * 0.68 + 18.0, r * 0.88 + 42.0),
                MinimapAugment::SatRedChannel => (b * 0.78 + 12.0, g * 0.75 + 16.0, 255.0),
            };
            let dp = (y * 156 + x) * 3;
            mini_156[dp] = nb.clamp(0.0, 255.0) as u8;
            mini_156[dp + 1] = ng.clamp(0.0, 255.0) as u8;
            mini_156[dp + 2] = nr.clamp(0.0, 255.0) as u8;
        }
    }

    // 叠加与 MiniMapPreprocessor::process2 互逆的白色半透明镜头视角扇区
    for y in 0..156usize {
        for x in 0..156usize {
            let dx = x as f32 - 78.0;
            let dy = y as f32 - 78.0;
            let r = dx.hypot(dy);
            let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
            let diff = ((ang - cam_angle_deg + 540.0).rem_euclid(360.0) - 180.0).abs();
            if diff <= 45.5 {
                let a2 = ((137.0 + 1.43 * r).min(255.0)) / 255.0;
                let dp = (y * 156 + x) * 3;
                for c in 0..3 {
                    let v = (mini_156[dp + c] as f32) * a2 + 255.0 * (1.0 - a2);
                    mini_156[dp + c] = v.clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    let mut canvas = vec![24u8; 212 * 212 * 3];
    for y in 0..156usize {
        let src_row = &mini_156[y * 156 * 3..(y + 1) * 156 * 3];
        let dst_row = &mut canvas[((y + 28) * 212 + 28) * 3..((y + 28) * 212 + 28 + 156) * 3];
        dst_row.copy_from_slice(src_row);
    }

    if let Some(char_deg) = char_angle_deg {
        draw_player_arrow_bgr(&mut canvas, 212, 212, char_deg, false);
    }

    OwnedImage::from_tight(canvas, 212, 212, ImageFormat::Bgr24).unwrap()
}

/// 在图像中心绘制蓝色角色三角箭头（`obtuse = true` 时为宽底钝角三角形）。
fn draw_player_arrow_bgr(buf: &mut [u8], w: usize, h: usize, angle_deg: f32, obtuse: bool) {
    let cx = (w as f32) * 0.5;
    let cy = (h as f32) * 0.5;
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let (base_half, tip_len, base_back, notch_depth) = if obtuse {
        (15.5f32, 7.5f32, 3.5f32, 0.0f32)
    } else {
        (8.0f32, 14.0f32, 6.0f32, 4.0f32)
    };

    let y0 = (cy as usize).saturating_sub(22);
    let y1 = (cy as usize + 23).min(h);
    let x0 = (cx as usize).saturating_sub(22);
    let x1 = (cx as usize + 23).min(w);

    for y in y0..y1 {
        for x in x0..x1 {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let u = cos_a * dx + sin_a * dy;
            let v = (-sin_a * dx + cos_a * dy).abs();
            let in_arrow = if u >= -base_back && u <= tip_len {
                let frac = (tip_len - u) / (tip_len + base_back);
                let hw = base_half * frac;
                let notch_u = -base_back + notch_depth * (1.0 - (v / base_half.max(1.0)).min(1.0));
                v <= hw && u >= notch_u
            } else {
                false
            };
            let off = (y * w + x) * 3;
            if in_arrow {
                buf[off] = 255;
                buf[off + 1] = 225;
                buf[off + 2] = 4;
            } else {
                let near = if u >= -base_back - 1.5 && u <= tip_len + 1.5 {
                    let frac = ((tip_len + 1.5) - u) / (tip_len + base_back + 3.0);
                    let hw = (base_half + 1.5) * frac;
                    let notch_u = -base_back - 1.5
                        + notch_depth * (1.0 - (v / (base_half + 1.5)).min(1.0));
                    v <= hw && u >= notch_u
                } else {
                    false
                };
                if near {
                    buf[off] = 16;
                    buf[off + 1] = 18;
                    buf[off + 2] = 22;
                }
            }
        }
    }
}

/// 由 `0.2x` 彩色图与 `1.0x` 灰度图通过 Brovey 全色锐化重建 `1.0x` BGR 底图，用于高保真真实小地图裁剪。
fn reconstruct_1x_bgr_brovey(color_02x: &OwnedImage, gray_1x: &OwnedImage) -> Vec<u8> {
    let gw = gray_1x.width() as usize;
    let gh = gray_1x.height() as usize;
    let cw = color_02x.width() as usize;
    let ch = color_02x.height() as usize;
    let mut out = vec![0u8; gw * gh * 3];
    for y in 0..gh {
        let cy = (y as f64 + 0.5) * 0.2 - 0.5;
        for x in 0..gw {
            let cx = (x as f64 + 0.5) * 0.2 - 0.5;
            let b_lo = sample_u8_bilinear(color_02x.data(), cw, ch, 3, cx, cy, 0);
            let g_lo = sample_u8_bilinear(color_02x.data(), cw, ch, 3, cx, cy, 1);
            let r_lo = sample_u8_bilinear(color_02x.data(), cw, ch, 3, cx, cy, 2);
            let y_lo = 0.114 * b_lo + 0.587 * g_lo + 0.299 * r_lo;
            let y_hi = gray_1x.data()[y * gw + x] as f32;
            let gain = (y_hi + 8.0) / (y_lo + 8.0);
            let p = (y * gw + x) * 3;
            out[p] = (b_lo * gain).clamp(0.0, 255.0) as u8;
            out[p + 1] = (g_lo * gain).clamp(0.0, 255.0) as u8;
            out[p + 2] = (r_lo * gain).clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// 生成 `1920×1080` 灰度大地图测试帧，并在 `ui_mask_480x270` 对应的边角 HUD 区域绘制模拟界面遮挡。
fn render_bigmap_1080p_gray(
    map_gray: &[u8],
    mw: usize,
    mh: usize,
    cx: f64,
    cy: f64,
    scale_map_per_quarter_px: f64,
    rot_deg: f64,
    luma_scale: f32,
    apply_sim_hud: bool,
) -> OwnedImage {
    let w = 1920usize;
    let h = 1080usize;
    let mut out = vec![0u8; w * h];
    let rad = rot_deg.to_radians();
    let (sin_t, cos_t) = rad.sin_cos();
    let s = scale_map_per_quarter_px * 0.25;
    let a = s * cos_t;
    let b = s * sin_t;
    let qcx = 959.5f64;
    let qcy = 539.5f64;

    for y in 0..h {
        let dy = y as f64 - qcy;
        let row = &mut out[y * w..(y + 1) * w];
        for x in 0..w {
            let dx = x as f64 - qcx;
            let sx = cx + (a * dx - b * dy);
            let sy = cy + (b * dx + a * dy);
            let v = if sx >= 0.0 && sy >= 0.0 && sx <= (mw - 1) as f64 && sy <= (mh - 1) as f64 {
                sample_u8_bilinear(map_gray, mw, mh, 1, sx, sy, 0) * luma_scale
            } else {
                0.0
            };
            row[x] = v.clamp(0.0, 255.0) as u8;
        }
    }

    if apply_sim_hud {
        // 与 build_bigmap_ui_mask_480x270 对应的 HUD 角落区域绘制真实感按钮/栏位，验证掩膜过滤有效
        let hud_rects = [
            (0usize, 0usize, 400usize, 360usize, 34u8),    // 左上横幅
            (980, 0, 1920, 90, 225u8),                      // 右上状态栏
            (0, 270, 76, 750, 210u8),                       // 左侧缩放滑条
            (16, 980, 90, 1072, 220u8),                     // 左下设置齿轮
            (1550, 950, 1912, 1072, 215u8),                 // 右下切区钮
        ];
        for (x0, y0, x1, y1, val) in hud_rects {
            for y in y0..y1.min(h) {
                let row = &mut out[y * w..(y + 1) * w];
                for x in x0..x1.min(w) {
                    if ((x + y) & 15) < 4 {
                        row[x] = val;
                    }
                }
            }
        }
    }

    OwnedImage::from_tight(out, w as u32, h as u32, ImageFormat::Gray8).unwrap()
}

fn build_synthetic_terrain_bgr(gw: i32, gh: i32, phase: f32, seed: u64) -> Mat {
    let mut color_hi =
        Mat::new_rows_cols_with_default(gh, gw, core::CV_8UC3, core::Scalar::all(0.0)).unwrap();
    let mut rng = SplitMix64::new(seed);
    let mut blobs = Vec::with_capacity(96);
    for _ in 0..96 {
        let bx = rng.range_f32(80.0, gw as f32 - 80.0);
        let by = rng.range_f32(80.0, gh as f32 - 80.0);
        let amp = if (rng.next_u64() & 1) == 0 { 68.0 } else { -58.0 };
        let r2 = rng.range_f32(220.0, 2400.0);
        blobs.push((bx, by, amp, r2));
    }
    let data = color_hi.data_bytes_mut().unwrap();
    for y in 0..gh as usize {
        let fy = y as f32;
        for x in 0..gw as usize {
            let fx = x as f32;
            let mut h_val = 0.0f32;
            for &(bx, by, amp, r2) in &blobs {
                let d2 = (fx - bx) * (fx - bx) + (fy - by) * (fy - by);
                if d2 < r2 * 4.2 {
                    h_val += amp * (-d2 / r2).exp();
                }
            }
            let road = if ((fx - gw as f32 * 0.48) * 0.6 + (fy - gh as f32 * 0.52) * 0.8).abs()
                < 14.0
            {
                36.0
            } else {
                0.0
            };
            let tex = (fx * 0.12 + phase).sin() * 14.0 + (fy * 0.15 - phase).cos() * 12.0;
            let idx = (y * gw as usize + x) * 3;
            data[idx] = (115.0 + h_val * 0.72 + tex * 0.8 - road * 0.6).clamp(18.0, 238.0) as u8;
            data[idx + 1] =
                (132.0 + h_val * 0.90 + tex + road * 0.4).clamp(18.0, 238.0) as u8;
            data[idx + 2] =
                (120.0 + h_val * 0.52 + tex * 0.6 + road).clamp(18.0, 238.0) as u8;
        }
    }
    color_hi
}

fn write_synthetic_layer_assets(dir: &Path, layer_id: &str, color_hi: &Mat) {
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
    let params = core::Vector::<i32>::new();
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

fn patch_variance(data: &[u8], w: usize, x0: usize, y0: usize, pw: usize, ph: usize) -> (f64, f64) {
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut cnt = 0usize;
    for y in (y0..y0 + ph).step_by(4) {
        let row = &data[y * w..];
        for x in (x0..x0 + pw).step_by(4) {
            let v = row[x] as f64;
            sum += v;
            sum_sq += v * v;
            cnt += 1;
        }
    }
    let n = cnt.max(1) as f64;
    let mean = sum / n;
    let std = (sum_sq / n - mean * mean).max(0.0).sqrt();
    (mean, std)
}

fn patch_variance_bgr(data: &[u8], w: usize, x0: usize, y0: usize, pw: usize, ph: usize) -> f64 {
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut cnt = 0usize;
    for y in (y0..y0 + ph).step_by(4) {
        for x in (x0..x0 + pw).step_by(4) {
            let p = (y * w + x) * 3;
            let lum = 0.114 * (data[p] as f64)
                + 0.587 * (data[p + 1] as f64)
                + 0.299 * (data[p + 2] as f64);
            sum += lum;
            sum_sq += lum * lum;
            cnt += 1;
        }
    }
    let n = cnt.max(1) as f64;
    let mean = sum / n;
    (sum_sq / n - mean * mean).max(0.0).sqrt()
}

// ============================================================================
// 测试用例数据结构
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum MinimapCaseKind {
    TrackingStep,
    GlobalSurface,
    GlobalAllLayers,
    HardFogOrSat,
    HardScaled,
    HardRotated,
}

struct MinimapCase {
    label: String,
    kind: MinimapCaseKind,
    scope: LayerLoadScope,
    image: OwnedImage,
    prev_pos: Option<(f32, f32)>,
    gt_x: f32,
    gt_y: f32,
    gt_floor: i32,
    gt_cam_angle: f32,
    gt_char_angle: Option<f32>,
    gt_map_scale: f32,
    gt_map_rot: f32,
    reset_before: bool,
    commit_after: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BigMapCaseKind {
    GlobalNormal,
    HardLowTexture,
    HardDark,
    HardZoom1,
    HardRotated,
    TrackSequence,
    TrackZoomJump,
}

struct BigMapCase {
    label: String,
    kind: BigMapCaseKind,
    image: OwnedImage,
    gt_x: f32,
    gt_y: f32,
    gt_zoom: f32,
    gt_scale: f32,
    gt_rot_deg: f32,
    reset_before: bool,
    check_stateless: bool,
}

fn map_root_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("Map")
}

fn load_layer_infos(dir: &Path, scope: LayerLoadScope) -> Vec<LayerInfoItem> {
    let mut manifests: Vec<PathBuf> = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| match scope {
                        LayerLoadScope::AllLayers => true,
                        LayerLoadScope::SurfaceOnly => {
                            let lower = n.to_ascii_lowercase();
                            !lower.contains("layer_map") && !lower.contains("layers")
                        }
                    })
        })
        .collect();
    manifests.sort();

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for jp in manifests {
        let Ok(txt) = fs::read_to_string(&jp) else {
            continue;
        };
        let Ok(items) = serde_json::from_str::<Vec<LayerInfoItem>>(&txt) else {
            continue;
        };
        for item in items {
            if scope == LayerLoadScope::SurfaceOnly
                && (item.floor != 0 || item.layer_id.starts_with("LayeredMap_"))
            {
                continue;
            }
            if seen.insert(item.layer_id.clone()) {
                out.push(item);
            }
        }
    }
    out
}

fn find_textured_centers_1x(
    hi_bgr: &[u8],
    w: usize,
    h: usize,
    rng: &mut SplitMix64,
    needed: usize,
    margin: usize,
    min_std: f64,
) -> Vec<(usize, usize)> {
    let mut pts = Vec::new();
    if w <= margin * 2 + 64 || h <= margin * 2 + 64 {
        return pts;
    }
    for _ in 0..300 {
        if pts.len() >= needed {
            break;
        }
        let cx = margin + ((rng.next_u64() as usize) % (w - margin * 2));
        let cy = margin + ((rng.next_u64() as usize) % (h - margin * 2));
        let std = patch_variance_bgr(
            hi_bgr,
            w,
            cx.saturating_sub(120),
            cy.saturating_sub(120),
            240,
            240,
        );
        if std >= min_std
            && pts.iter().all(|&(px, py): &(usize, usize)| {
                ((px as isize - cx as isize).abs() + (py as isize - cy as isize).abs()) >= 220
            })
        {
            pts.push((cx, cy));
        }
    }
    pts
}

fn load_layer_hi_bgr(dir: &Path, info: &LayerInfoItem) -> Option<(Vec<u8>, usize, usize)> {
    let color_path = dir.join(format!("{}_color.webp", info.layer_id));
    let gray_ext = if info.is_over_size { "png" } else { "webp" };
    let gray_path = dir.join(format!("{}_gray.{gray_ext}", info.layer_id));
    if !color_path.is_file() || !gray_path.is_file() {
        return None;
    }
    let color_img = CvImage::imread_color(&color_path).ok()?.to_owned_image().ok()?;
    let gray_img = CvImage::imread_gray(&gray_path).ok()?.to_owned_image().ok()?;
    let w = gray_img.width() as usize;
    let h = gray_img.height() as usize;
    let hi = reconstruct_1x_bgr_brovey(&color_img, &gray_img);
    Some((hi, w, h))
}

fn build_real_minimap_corpus(teyvat_dir: &Path, rng: &mut SplitMix64) -> Vec<MinimapCase> {
    let mut cases = Vec::new();
    let infos = load_layer_infos(teyvat_dir, LayerLoadScope::AllLayers);

    // 1. MapBack_0..5 & MapBack_07 (Snezhnaya)
    let mapback_ids = [
        "MapBack_0",
        "MapBack_1",
        "MapBack_2",
        "MapBack_3",
        "MapBack_4",
        "MapBack_5",
        "MapBack_07",
    ];
    let mut mapback_loaded = Vec::new();
    for id in mapback_ids {
        if let Some(info) = infos.iter().find(|i| i.layer_id == id)
            && let Some((hi, w, h)) = load_layer_hi_bgr(teyvat_dir, info)
        {
            mapback_loaded.push((info.clone(), hi, w, h));
        }
    }

    // 1A. 12 帧连续局部追踪序列（±8u 步进 + 镜头视角锥 + 玩家蓝箭头）
    if let Some((info, hi, w, h)) = mapback_loaded
        .iter()
        .find(|(i, _, _, _)| i.layer_id == "MapBack_1")
        .or_else(|| mapback_loaded.first())
    {
        let centers = find_textured_centers_1x(hi, *w, *h, rng, 1, 320, 22.0);
        if let Some(&(cx0, cy0)) = centers.first() {
            let mut cur_cx = cx0 as f64;
            let mut cur_cy = cy0 as f64;
            let mut prev_world: Option<(f32, f32)> = None;
            for step in 0..12 {
                let wx = info.left - (cur_cx as f32) / info.scale;
                let wy = info.top - (cur_cy as f32) / info.scale;
                let cam_ang = (step as f32 * 29.0 + 15.0).rem_euclid(360.0);
                let char_ang = ((step as f32 * 33.0 - 140.0) + 180.0).rem_euclid(360.0) - 180.0;
                let img = render_minimap_212_from_1x(
                    hi,
                    *w,
                    *h,
                    cur_cx,
                    cur_cy,
                    1.0,
                    0.0,
                    cam_ang,
                    Some(char_ang),
                    MinimapAugment::None,
                );
                cases.push(MinimapCase {
                    label: format!("{}_track_{step}", info.layer_id),
                    kind: MinimapCaseKind::TrackingStep,
                    scope: LayerLoadScope::SurfaceOnly,
                    image: img,
                    prev_pos: prev_world,
                    gt_x: wx,
                    gt_y: wy,
                    gt_floor: info.floor,
                    gt_cam_angle: cam_ang,
                    gt_char_angle: Some(char_ang),
                    gt_map_scale: info.scale,
                    gt_map_rot: 0.0,
                    reset_before: step == 0,
                    commit_after: true,
                });
                prev_world = Some((wx, wy));
                cur_cx += rng.range_f32(-8.0, 8.0) as f64;
                cur_cy += rng.range_f32(-8.0, 8.0) as f64;
            }
        }
    }

    // 1B. MapBack 全局重定位 + Hard cases（雾效/通道饱和/缩放/旋转）
    let mut hard_idx = 0usize;
    for (info, hi, w, h) in &mapback_loaded {
        let centers = find_textured_centers_1x(hi, *w, *h, rng, 4, 280, 20.0);
        for (ci, &(cx, cy)) in centers.iter().enumerate() {
            let wx = info.left - (cx as f32) / info.scale;
            let wy = info.top - (cy as f32) / info.scale;
            let cam_ang = rng.range_f32(5.0, 355.0);
            let char_ang = rng.range_f32(-170.0, 175.0);
            let (kind, crop_scale, rot_deg, aug, prev_pos) = match (hard_idx + ci) % 6 {
                0 => (
                    MinimapCaseKind::GlobalSurface,
                    1.0,
                    0.0,
                    MinimapAugment::None,
                    None,
                ),
                1 => {
                    let a = match hard_idx % 3 {
                        0 => MinimapAugment::RedFog,
                        1 => MinimapAugment::PurpleFog,
                        _ => MinimapAugment::SatRedChannel,
                    };
                    (MinimapCaseKind::HardFogOrSat, 1.0, 0.0, a, None)
                }
                2 => {
                    let s = [0.80f32, 0.90, 1.15, 1.25][hard_idx % 4];
                    (
                        MinimapCaseKind::HardScaled,
                        s,
                        0.0,
                        MinimapAugment::None,
                        Some((wx + 6.0, wy - 6.0)),
                    )
                }
                3 => {
                    let r = [-45.0f32, -24.0, 28.0, 45.0, 90.0, 180.0][hard_idx % 6];
                    (
                        MinimapCaseKind::HardRotated,
                        1.0,
                        r,
                        MinimapAugment::None,
                        Some((wx - 5.0, wy + 7.0)),
                    )
                }
                4 => {
                    let s = [0.85f32, 1.18][hard_idx % 2];
                    let r = [-30.0f32, 35.0, 90.0][hard_idx % 3];
                    (
                        MinimapCaseKind::HardRotated,
                        s,
                        r,
                        MinimapAugment::None,
                        None,
                    )
                }
                _ => (
                    MinimapCaseKind::GlobalSurface,
                    1.0,
                    0.0,
                    MinimapAugment::None,
                    None,
                ),
            };
            hard_idx += 1;
            let img = render_minimap_212_from_1x(
                hi,
                *w,
                *h,
                cx as f64,
                cy as f64,
                crop_scale,
                rot_deg,
                cam_ang,
                Some(char_ang),
                aug,
            );
            cases.push(MinimapCase {
                label: format!("{}_{ci}", info.layer_id),
                kind,
                scope: LayerLoadScope::SurfaceOnly,
                image: img,
                prev_pos,
                gt_x: wx,
                gt_y: wy,
                gt_floor: info.floor,
                gt_cam_angle: cam_ang,
                gt_char_angle: Some(char_ang),
                gt_map_scale: info.scale * crop_scale,
                gt_map_rot: rot_deg,
                reset_before: prev_pos.is_none(),
                commit_after: false,
            });
        }
    }

    // 2. City_* 图层（Scale = 3.0，测试高精度主城定位与 map_scale = 3.0）
    let mut city_added = 0usize;
    for info in infos.iter().filter(|i| i.layer_id.starts_with("City_")) {
        if city_added >= 10 {
            break;
        }
        let Some((hi, w, h)) = load_layer_hi_bgr(teyvat_dir, info) else {
            continue;
        };
        let centers = find_textured_centers_1x(&hi, w, h, rng, 1, 200, 18.0);
        if let Some(&(cx, cy)) = centers.first() {
            let wx = info.left - (cx as f32) / info.scale;
            let wy = info.top - (cy as f32) / info.scale;
            let cam_ang = rng.range_f32(10.0, 350.0);
            let char_ang = rng.range_f32(-170.0, 175.0);
            let (kind, s, r) = if city_added % 3 == 1 {
                (MinimapCaseKind::HardScaled, 1.15, 0.0)
            } else if city_added % 3 == 2 {
                (MinimapCaseKind::HardRotated, 1.0, 22.0)
            } else {
                (MinimapCaseKind::GlobalSurface, 1.0, 0.0)
            };
            let prev_pos = if kind == MinimapCaseKind::GlobalSurface {
                None
            } else {
                Some((wx + 4.0, wy - 4.0))
            };
            let img = render_minimap_212_from_1x(
                &hi,
                w,
                h,
                cx as f64,
                cy as f64,
                s,
                r,
                cam_ang,
                Some(char_ang),
                MinimapAugment::None,
            );
            cases.push(MinimapCase {
                label: info.layer_id.clone(),
                kind,
                scope: LayerLoadScope::SurfaceOnly,
                image: img,
                prev_pos,
                gt_x: wx,
                gt_y: wy,
                gt_floor: info.floor,
                gt_cam_angle: cam_ang,
                gt_char_angle: Some(char_ang),
                gt_map_scale: info.scale * s,
                gt_map_rot: r,
                reset_before: prev_pos.is_none(),
                commit_after: false,
            });
            city_added += 1;
        }
    }

    // 3. LayeredMap_* 地下分层（AllLayers 全局重定位，Scale = 2.0）
    let mut layered_added = 0usize;
    for info in infos
        .iter()
        .filter(|i| i.layer_id.starts_with("LayeredMap_") && i.floor < 0)
    {
        if layered_added >= 10 {
            break;
        }
        let Some((hi, w, h)) = load_layer_hi_bgr(teyvat_dir, info) else {
            continue;
        };
        if w < 520 || h < 520 {
            continue;
        }
        let centers = find_textured_centers_1x(&hi, w, h, rng, 1, 200, 18.0);
        if let Some(&(cx, cy)) = centers.first() {
            let wx = info.left - (cx as f32) / info.scale;
            let wy = info.top - (cy as f32) / info.scale;
            let cam_ang = rng.range_f32(10.0, 350.0);
            let char_ang = rng.range_f32(-170.0, 175.0);
            let img = render_minimap_212_from_1x(
                &hi,
                w,
                h,
                cx as f64,
                cy as f64,
                1.0,
                0.0,
                cam_ang,
                Some(char_ang),
                MinimapAugment::None,
            );
            cases.push(MinimapCase {
                label: info.layer_id.clone(),
                kind: MinimapCaseKind::GlobalAllLayers,
                scope: LayerLoadScope::AllLayers,
                image: img,
                prev_pos: None,
                gt_x: wx,
                gt_y: wy,
                gt_floor: info.floor,
                gt_cam_angle: cam_ang,
                gt_char_angle: Some(char_ang),
                gt_map_scale: info.scale,
                gt_map_rot: 0.0,
                reset_before: true,
                commit_after: false,
            });
            layered_added += 1;
        }
    }

    cases
}

fn build_synthetic_minimap_corpus(rng: &mut SplitMix64) -> (TempBenchDir, Vec<MinimapCase>) {
    let tmp = TempBenchDir::new("bgi_cv_bench_minimap_synth");
    let map0 = build_synthetic_terrain_bgr(1200, 1200, 0.3, BENCH_SEED ^ 1);
    let map1 = build_synthetic_terrain_bgr(1200, 1200, 1.7, BENCH_SEED ^ 2);
    let city0 = build_synthetic_terrain_bgr(900, 900, 2.9, BENCH_SEED ^ 3);
    let layer_u = build_synthetic_terrain_bgr(900, 900, 4.1, BENCH_SEED ^ 4);

    let manifest = r#"[
        {"LayerId":"MapBack_0","Floor":0,"Scale":1.0,"Name":"Synth0","Left":600.0,"Top":600.0,"IsOverSize":true},
        {"LayerId":"MapBack_1","Floor":0,"Scale":1.0,"Name":"Synth1","Left":-1400.0,"Top":600.0,"IsOverSize":true},
        {"LayerId":"City_9001","Floor":0,"Scale":3.0,"Name":"SynthCity","Left":2000.0,"Top":2000.0,"IsOverSize":true},
        {"LayerId":"LayeredMap_9002_-1","Floor":-1,"Scale":2.0,"Name":"SynthUnder","Left":-3000.0,"Top":-3000.0,"IsOverSize":true}
    ]"#;
    fs::write(tmp.path().join("mapback_info.json"), manifest).unwrap();
    write_synthetic_layer_assets(tmp.path(), "MapBack_0", &map0);
    write_synthetic_layer_assets(tmp.path(), "MapBack_1", &map1);
    write_synthetic_layer_assets(tmp.path(), "City_9001", &city0);
    write_synthetic_layer_assets(tmp.path(), "LayeredMap_9002_-1", &layer_u);

    let mut cases = Vec::new();
    let specs = [
        ("MapBack_0", &map0, 0i32, 1.0f32, 600.0f32, 600.0f32, LayerLoadScope::SurfaceOnly),
        ("MapBack_1", &map1, 0, 1.0, -1400.0, 600.0, LayerLoadScope::SurfaceOnly),
        ("City_9001", &city0, 0, 3.0, 2000.0, 2000.0, LayerLoadScope::SurfaceOnly),
        ("LayeredMap_9002_-1", &layer_u, -1, 2.0, -3000.0, -3000.0, LayerLoadScope::AllLayers),
    ];

    // 8 帧连续追踪序列 + 16 帧全局/雾效/缩放/旋转硬用例 = 24 帧
    let (id0, m0, fl0, sc0, l0, t0, _) = specs[0];
    let hi0 = m0.data_bytes().unwrap();
    let w0 = m0.cols() as usize;
    let h0 = m0.rows() as usize;
    let mut cx = 560.0f64;
    let mut cy = 580.0f64;
    let mut prev = None;
    for step in 0..8 {
        let wx = l0 - (cx as f32) / sc0;
        let wy = t0 - (cy as f32) / sc0;
        let cam_ang = (step as f32 * 40.0 + 10.0).rem_euclid(360.0);
        let char_ang = ((step as f32 * 45.0 - 150.0) + 180.0).rem_euclid(360.0) - 180.0;
        let img = render_minimap_212_from_1x(
            hi0,
            w0,
            h0,
            cx,
            cy,
            1.0,
            0.0,
            cam_ang,
            Some(char_ang),
            MinimapAugment::None,
        );
        cases.push(MinimapCase {
            label: format!("synth_{id0}_track_{step}"),
            kind: MinimapCaseKind::TrackingStep,
            scope: LayerLoadScope::SurfaceOnly,
            image: img,
            prev_pos: prev,
            gt_x: wx,
            gt_y: wy,
            gt_floor: fl0,
            gt_cam_angle: cam_ang,
            gt_char_angle: Some(char_ang),
            gt_map_scale: sc0,
            gt_map_rot: 0.0,
            reset_before: step == 0,
            commit_after: true,
        });
        prev = Some((wx, wy));
        cx += rng.range_f32(-8.0, 8.0) as f64;
        cy += rng.range_f32(-8.0, 8.0) as f64;
    }

    let variants = [
        (MinimapCaseKind::GlobalSurface, 1.0f32, 0.0f32, MinimapAugment::None, false),
        (MinimapCaseKind::HardFogOrSat, 1.0, 0.0, MinimapAugment::RedFog, false),
        (MinimapCaseKind::HardScaled, 1.20, 0.0, MinimapAugment::None, true),
        (MinimapCaseKind::HardRotated, 0.85, -32.0, MinimapAugment::None, true),
    ];
    for (si, &(id, m, fl, sc, left, top, scope)) in specs.iter().enumerate() {
        let hi = m.data_bytes().unwrap();
        let w = m.cols() as usize;
        let h = m.rows() as usize;
        for (vi, &(kind, cs, rot, aug, use_hint)) in variants.iter().enumerate() {
            let cx_p = (w as f64) * 0.45 + ((vi as f64) - 1.5) * 45.0;
            let cy_p = (h as f64) * 0.48 + ((si as f64) - 1.5) * 35.0;
            let wx = left - (cx_p as f32) / sc;
            let wy = top - (cy_p as f32) / sc;
            let cam_ang = rng.range_f32(5.0, 355.0);
            let char_ang = rng.range_f32(-170.0, 175.0);
            let eff_kind = if scope == LayerLoadScope::AllLayers && kind == MinimapCaseKind::GlobalSurface {
                MinimapCaseKind::GlobalAllLayers
            } else {
                kind
            };
            let prev_pos = if use_hint && scope == LayerLoadScope::SurfaceOnly {
                Some((wx + 5.0, wy - 5.0))
            } else {
                None
            };
            let img = render_minimap_212_from_1x(
                hi,
                w,
                h,
                cx_p,
                cy_p,
                cs,
                rot,
                cam_ang,
                Some(char_ang),
                aug,
            );
            cases.push(MinimapCase {
                label: format!("synth_{id}_v{vi}"),
                kind: eff_kind,
                scope,
                image: img,
                prev_pos,
                gt_x: wx,
                gt_y: wy,
                gt_floor: fl,
                gt_cam_angle: cam_ang,
                gt_char_angle: Some(char_ang),
                gt_map_scale: sc * cs,
                gt_map_rot: rot,
                reset_before: prev_pos.is_none(),
                commit_after: false,
            });
        }
    }

    (tmp, cases)
}

// ============================================================================
// BigMap / SubMap 测试集构建
// ============================================================================

fn build_real_teyvat_bigmap_corpus(
    teyvat_dir: &Path,
    coord: bgi_cv::sift_map::TeyvatCoordTransform,
    rng: &mut SplitMix64,
) -> Vec<BigMapCase> {
    let path = teyvat_dir.join("Teyvat_0_256.png");
    let Ok(full_cv) = CvImage::imread_gray(&path) else {
        return Vec::new();
    };
    let Ok(full) = full_cv.to_owned_image() else {
        return Vec::new();
    };
    let mw = full.width() as usize;
    let mh = full.height() as usize;
    if mh < 4864 {
        return Vec::new();
    }

    let mut cases = Vec::new();

    // 1. 搜索高纹理陆地（zoom ∈ [1.2, 5.5]）与低纹理海域/沙漠（stddev ∈ [5.0, 14.0]）
    let mut land_pts = Vec::new();
    let mut low_tex_pts = Vec::new();
    for _ in 0..800 {
        let cx = 680 + ((rng.next_u64() as usize) % (mw - 1360));
        let cy = 680 + ((rng.next_u64() as usize) % (mh - 1360));
        let (mean, std) = patch_variance(full.data(), mw, cx - 220, cy - 125, 440, 250);
        if mean < 18.0 {
            continue;
        }
        if std >= 24.0 && land_pts.len() < 16 {
            land_pts.push((cx as f64, cy as f64));
        } else if (5.2..=14.0).contains(&std) && mean > 35.0 && low_tex_pts.len() < 4 {
            low_tex_pts.push((cx as f64, cy as f64));
        }
        if land_pts.len() >= 16 && low_tex_pts.len() >= 4 {
            break;
        }
    }

    // 保底蒙德高纹理区
    if land_pts.is_empty() {
        land_pts.push((2520.0, 660.0));
    }

    // 1A. 正常全局定位（8 帧，覆盖 zoom ∈ [1.25, 5.2]，含模拟 HUD 遮挡）
    let zooms = [1.25f64, 1.65, 2.05, 2.361, 2.85, 3.45, 4.30, 5.20];
    for (i, &z) in zooms.iter().enumerate() {
        let (cx, cy) = land_pts[i % land_pts.len()];
        let s256 = z / 2.361;
        let img = render_bigmap_1080p_gray(full.data(), mw, mh, cx, cy, s256, 0.0, 1.0, true);
        let (gx, gy) = coord.image_to_game((cx as f32) * BIGMAP_256_SCALE_TO_2048, (cy as f32) * BIGMAP_256_SCALE_TO_2048);
        cases.push(BigMapCase {
            label: format!("teyvat_global_z{z:.2}"),
            kind: BigMapCaseKind::GlobalNormal,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: z as f32,
            gt_scale: (2.361 / z) as f32,
            gt_rot_deg: 0.0,
            reset_before: true,
            check_stateless: i % 2 == 0,
        });
    }

    // 1B. Hard Cases: 低纹理海域/沙漠、暗图 (luma < 60)、zoom ~ 1.0、旋转 ±30°
    for (i, &(cx, cy)) in low_tex_pts.iter().enumerate() {
        let z = 2.361f64;
        let img = render_bigmap_1080p_gray(full.data(), mw, mh, cx, cy, 1.0, 0.0, 1.0, true);
        let (gx, gy) = coord.image_to_game((cx as f32) * BIGMAP_256_SCALE_TO_2048, (cy as f32) * BIGMAP_256_SCALE_TO_2048);
        cases.push(BigMapCase {
            label: format!("teyvat_lowtex_{i}"),
            kind: BigMapCaseKind::HardLowTexture,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: z as f32,
            gt_scale: 1.0,
            gt_rot_deg: 0.0,
            reset_before: true,
            check_stateless: false,
        });
    }

    for i in 0..3 {
        let (cx, cy) = land_pts[(i + 2) % land_pts.len()];
        let z = 2.20 + (i as f64) * 0.45;
        let img = render_bigmap_1080p_gray(full.data(), mw, mh, cx, cy, z / 2.361, 0.0, 0.25, true);
        let (gx, gy) = coord.image_to_game((cx as f32) * BIGMAP_256_SCALE_TO_2048, (cy as f32) * BIGMAP_256_SCALE_TO_2048);
        cases.push(BigMapCase {
            label: format!("teyvat_dark_{i}"),
            kind: BigMapCaseKind::HardDark,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: z as f32,
            gt_scale: (2.361 / z) as f32,
            gt_rot_deg: 0.0,
            reset_before: true,
            check_stateless: false,
        });
    }

    for (i, &z) in [1.05f64, 1.12].iter().enumerate() {
        let (cx, cy) = land_pts[(i + 5) % land_pts.len()];
        let img = render_bigmap_1080p_gray(full.data(), mw, mh, cx, cy, z / 2.361, 0.0, 1.0, true);
        let (gx, gy) = coord.image_to_game((cx as f32) * BIGMAP_256_SCALE_TO_2048, (cy as f32) * BIGMAP_256_SCALE_TO_2048);
        cases.push(BigMapCase {
            label: format!("teyvat_zoom1_{i}"),
            kind: BigMapCaseKind::HardZoom1,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: z as f32,
            gt_scale: (2.361 / z) as f32,
            gt_rot_deg: 0.0,
            reset_before: true,
            check_stateless: false,
        });
    }

    for (i, &rot) in [-28.0f64, -14.0, 19.0, 30.0].iter().enumerate() {
        let (cx, cy) = (2520.0, 660.0);
        let z = 2.55;
        let img = render_bigmap_1080p_gray(full.data(), mw, mh, cx, cy, z / 2.361, rot, 1.0, true);
        let (gx, gy) = coord.image_to_game((cx as f32) * BIGMAP_256_SCALE_TO_2048, (cy as f32) * BIGMAP_256_SCALE_TO_2048);
        cases.push(BigMapCase {
            label: format!("teyvat_rot_{rot:.0}_{i}"),
            kind: BigMapCaseKind::HardRotated,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: z as f32,
            gt_scale: (2.361 / z) as f32,
            gt_rot_deg: rot as f32,
            reset_before: true,
            check_stateless: i == 0,
        });
    }

    // 1C. 10 帧平滑平移+缩放追踪序列 + 突跳 5.9 -> 2.4 缩放恢复
    let mut seq_cx = 2500.0f64;
    let mut seq_cy = 650.0f64;
    let mut seq_z = 2.20f64;
    for step in 0..10 {
        let img = render_bigmap_1080p_gray(
            full.data(),
            mw,
            mh,
            seq_cx,
            seq_cy,
            seq_z / 2.361,
            0.0,
            1.0,
            true,
        );
        let (gx, gy) = coord.image_to_game(
            (seq_cx as f32) * BIGMAP_256_SCALE_TO_2048,
            (seq_cy as f32) * BIGMAP_256_SCALE_TO_2048,
        );
        cases.push(BigMapCase {
            label: format!("teyvat_seq_{step}"),
            kind: BigMapCaseKind::TrackSequence,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: seq_z as f32,
            gt_scale: (2.361 / seq_z) as f32,
            gt_rot_deg: 0.0,
            reset_before: step == 0,
            check_stateless: false,
        });
        seq_cx += 18.0;
        seq_cy += 12.0;
        seq_z += 0.10;
    }

    // 突跳: 5.9 -> 2.4
    for (ji, &jz) in [5.9f64, 2.4].iter().enumerate() {
        let img = render_bigmap_1080p_gray(
            full.data(),
            mw,
            mh,
            2540.0 + (ji as f64) * 15.0,
            675.0,
            jz / 2.361,
            0.0,
            1.0,
            true,
        );
        let (gx, gy) = coord.image_to_game(
            (2540.0 + (ji as f32) * 15.0) * BIGMAP_256_SCALE_TO_2048,
            675.0 * BIGMAP_256_SCALE_TO_2048,
        );
        cases.push(BigMapCase {
            label: format!("teyvat_zoomjump_{jz:.1}"),
            kind: if ji == 0 {
                BigMapCaseKind::TrackSequence
            } else {
                BigMapCaseKind::TrackZoomJump
            },
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: jz as f32,
            gt_scale: (2.361 / jz) as f32,
            gt_rot_deg: 0.0,
            reset_before: ji == 0,
            check_stateless: false,
        });
    }

    cases
}

fn build_submap_cases_for_image(
    name: &str,
    full: &OwnedImage,
    coord: bgi_cv::sift_map::TeyvatCoordTransform,
    max_zoom: f64,
) -> Vec<BigMapCase> {
    let mw = full.width() as usize;
    let mh = full.height() as usize;
    let cx = (mw as f64) * 0.5;
    let cy = (mh as f64) * 0.5;
    let mut cases = Vec::new();

    let configs = [
        (format!("{name}_z1.35"), BigMapCaseKind::GlobalNormal, 1.35f64, 0.0f64, 1.0f32, true),
        (format!("{name}_z{max_zoom:.1}"), BigMapCaseKind::GlobalNormal, max_zoom, 0.0, 1.0, true),
        (format!("{name}_rot_n20"), BigMapCaseKind::HardRotated, 2.20, -20.0, 1.0, true),
        (format!("{name}_dark"), BigMapCaseKind::HardDark, 2.10, 0.0, 0.25, true),
        (format!("{name}_track_0"), BigMapCaseKind::TrackSequence, 2.20, 0.0, 1.0, true),
        (format!("{name}_track_1"), BigMapCaseKind::TrackSequence, 2.28, 0.0, 1.0, false),
    ];

    for (idx, (label, kind, z, rot, luma, reset)) in configs.into_iter().enumerate() {
        let shift = if idx == 5 { 22.0 } else { 0.0 };
        let px = cx + shift;
        let py = cy - shift * 0.6;
        let s_1024 = 4.0 * z / 2.361;
        let img = render_bigmap_1080p_gray(full.data(), mw, mh, px, py, s_1024, rot, luma, true);
        let (gx, gy) = coord.image_to_game(px as f32, py as f32);
        cases.push(BigMapCase {
            label,
            kind,
            image: img,
            gt_x: gx,
            gt_y: gy,
            gt_zoom: z as f32,
            gt_scale: (2.361 / z) as f32,
            gt_rot_deg: rot as f32,
            reset_before: reset,
            check_stateless: idx == 0,
        });
    }

    cases
}

// ============================================================================
// 主基准评测入口
// ============================================================================

#[test]
fn reproducible_baseline_vs_new_benchmark() {
    let bench_t0 = Instant::now();
    bench_phase_mark("start", bench_t0);
    let mut rng = SplitMix64::new(BENCH_SEED);
    let root = map_root_dir();
    let teyvat_dir = root.join("Teyvat");
    let has_real_teyvat = teyvat_dir.join("mapback_info.json").is_file()
        && teyvat_dir.join("layer_map_info.json").is_file();

    // ------------------------------------------------------------------------
    // Pairing 1: TeyvatMiniMapLocalizer (Real >= 60 + Synthetic 24)
    // ------------------------------------------------------------------------
    let (synth_mm_dir, synth_mm_cases) = build_synthetic_minimap_corpus(&mut rng);
    let real_mm_cases = if has_real_teyvat {
        build_real_minimap_corpus(&teyvat_dir, &mut rng)
    } else {
        Vec::new()
    };
    bench_phase_mark(
        &format!(
            "corpus_built (synth_mm={}, real_mm={})",
            synth_mm_cases.len(),
            real_mm_cases.len()
        ),
        bench_t0,
    );
    if has_real_teyvat {
        assert!(
            real_mm_cases.len() >= 60,
            "expected >= 60 real minimap benchmark cases, got {}",
            real_mm_cases.len()
        );
    }

    let mut mm_all_base = BenchStats::default();
    let mut mm_all_new = BenchStats::default();
    let mut mm_track_base = BenchStats::default();
    let mut mm_track_new = BenchStats::default();
    let mut mm_global_base = BenchStats::default();
    let mut mm_global_new = BenchStats::default();
    let mut mm_global_new_steady = BenchStats::default();
    let mut mm_global_new_cold = BenchStats::default();
    let mut mm_canon_base = BenchStats::default();
    let mut mm_canon_new = BenchStats::default();
    let mut mm_base_matched_errs: Vec<Option<f64>> = Vec::new();
    let mut mm_new_matched_errs: Vec<Option<f64>> = Vec::new();

    let run_minimap_suite = |dir: &Path,
                             cases: &[MinimapCase],
                             mm_all_base: &mut BenchStats,
                             mm_all_new: &mut BenchStats,
                             mm_track_base: &mut BenchStats,
                             mm_track_new: &mut BenchStats,
                             mm_global_base: &mut BenchStats,
                             mm_global_new: &mut BenchStats,
                             mm_global_new_steady: &mut BenchStats,
                             mm_global_new_cold: &mut BenchStats,
                             mm_canon_base: &mut BenchStats,
                             mm_canon_new: &mut BenchStats,
                             mm_base_matched_errs: &mut Vec<Option<f64>>,
                             mm_new_matched_errs: &mut Vec<Option<f64>>| {
        for &scope in &[LayerLoadScope::SurfaceOnly, LayerLoadScope::AllLayers] {
            let scoped_cases: Vec<&MinimapCase> =
                cases.iter().filter(|c| c.scope == scope).collect();
            if scoped_cases.is_empty() {
                continue;
            }
            let cfg = bench_config_from_env(Some(scope));
            let load_t0 = Instant::now();
            let mut loc_base = TeyvatMiniMapLocalizer::with_config(dir, cfg.clone()).unwrap();
            loc_base.ensure_loaded().unwrap();
            let base_load_ms = load_t0.elapsed().as_secs_f64() * 1000.0;
            let load_t1 = Instant::now();
            let mut loc_new = TeyvatMiniMapLocalizer::with_config(dir, cfg.clone()).unwrap();
            loc_new.ensure_loaded().unwrap();
            let new_load_ms = load_t1.elapsed().as_secs_f64() * 1000.0;
            println!(
                "[LOAD] Minimap {:?} preset={} workers={} coarse={}MiB sparse={}MiB tier0_fft={} top_k={} ({} layers): base={base_load_ms:.1}ms, new={new_load_ms:.1}ms",
                scope,
                bench_preset_label(),
                cfg.max_scan_workers,
                cfg.coarse_budget_bytes / (1024 * 1024),
                cfg.sparse_fine_budget_bytes / (1024 * 1024),
                cfg.tier0_fft_cache,
                cfg.tier0_fallback_top_k,
                loc_new.loaded_layer_count(),
            );

            // 预热 1 次消除首帧懒缓存构造毛刺，再按统一输入循环评测
            let warm_view = scoped_cases[0].image.as_view();
            let _ = loc_base.locate_baseline_view(warm_view, None, 2, Some(scoped_cases[0].gt_cam_angle));
            let _ = loc_new.locate_pose_view(warm_view, None, 2, Some(scoped_cases[0].gt_cam_angle));
            loc_base.reset_last_layer();
            loc_new.reset_last_layer();
            loc_new.reset_lazy_load_stats();

            for case in scoped_cases {
                if case.reset_before {
                    loc_base.reset_last_layer();
                    loc_new.reset_last_layer();
                }
                let view = case.image.as_view();
                let is_canonical = (case.gt_map_rot).abs() < 1e-3
                    && matches!(
                        case.kind,
                        MinimapCaseKind::TrackingStep
                            | MinimapCaseKind::GlobalSurface
                            | MinimapCaseKind::GlobalAllLayers
                    );

                // Baseline
                let t0 = Instant::now();
                let base_res = loc_base
                    .locate_baseline_view(view, case.prev_pos, 2, Some(case.gt_cam_angle))
                    .unwrap();
                let base_ms = t0.elapsed().as_secs_f64() * 1000.0;
                if case.commit_after && base_res.is_some() {
                    loc_base.commit_last_layer();
                }

                // New
                let lazy_before = loc_new.lazy_load_stats().total_loads();
                let t1 = Instant::now();
                let new_res = loc_new
                    .locate_pose_view(view, case.prev_pos, 2, Some(case.gt_cam_angle))
                    .unwrap();
                let new_ms = t1.elapsed().as_secs_f64() * 1000.0;
                let triggered_lazy = loc_new.lazy_load_stats().total_loads() > lazy_before;
                if case.commit_after && new_res.is_some() {
                    loc_new.commit_last_layer();
                }

                let base_err = base_res.and_then(|o| {
                    let e = ((o.game_x - case.gt_x) as f64).hypot((o.game_y - case.gt_y) as f64);
                    if o.floor == case.gt_floor && e < 25.0 {
                        Some(e)
                    } else {
                        None
                    }
                });
                let new_err = new_res.and_then(|p| {
                    let e = ((p.base.game_x - case.gt_x) as f64)
                        .hypot((p.base.game_y - case.gt_y) as f64);
                    if p.base.floor == case.gt_floor && e < 25.0 {
                        Some(e)
                    } else {
                        None
                    }
                });

                mm_base_matched_errs.push(base_err);
                mm_new_matched_errs.push(new_err);

                let record = |stats: &mut BenchStats,
                              ms: f64,
                              err: Option<f64>,
                              pose: Option<&MiniMapPoseOutput>| {
                    stats.total_cases += 1;
                    stats.latencies_ms.push(ms);
                    if let Some(e) = err {
                        stats.successes += 1;
                        stats.pos_errors.push(e);
                        if let Some(p) = pose {
                            let cam_e = shortest_angle_diff_deg(p.base.camera_angle, case.gt_cam_angle).abs() as f64;
                            stats.cam_angle_errs.push(cam_e);
                            if let (Some(est_c), Some(gt_c)) = (p.character_angle, case.gt_char_angle) {
                                let ce = shortest_angle_diff_deg(est_c, gt_c).abs() as f64;
                                stats.char_angle_errs.push(ce);
                            }
                            let rot_e = shortest_angle_diff_deg(p.map_rotation_deg, case.gt_map_rot).abs() as f64;
                            stats.map_rot_errs.push(rot_e);
                            let scale_rel = ((p.map_scale - case.gt_map_scale).abs() / case.gt_map_scale.max(1e-3)) as f64;
                            stats.map_scale_rel_errs.push(scale_rel);
                        }
                    }
                };

                record(mm_all_base, base_ms, base_err, None);
                record(mm_all_new, new_ms, new_err, new_res.as_ref());

                if case.kind == MinimapCaseKind::TrackingStep {
                    record(mm_track_base, base_ms, base_err, None);
                    record(mm_track_new, new_ms, new_err, new_res.as_ref());
                } else if case.prev_pos.is_none() {
                    record(mm_global_base, base_ms, base_err, None);
                    record(mm_global_new, new_ms, new_err, new_res.as_ref());
                    if triggered_lazy {
                        record(mm_global_new_cold, new_ms, new_err, None);
                    } else {
                        record(mm_global_new_steady, new_ms, new_err, None);
                    }
                }
                if is_canonical {
                    record(mm_canon_base, base_ms, base_err, None);
                    record(mm_canon_new, new_ms, new_err, new_res.as_ref());
                }
            }
            print_memory_stats(&format!("Minimap {:?} (loc_new end)", scope), &loc_new.memory_stats());
            print_lazy_stats(&format!("Minimap {:?} (loc_new)", scope), &loc_new.lazy_load_stats());
        }
    };

    run_minimap_suite(
        synth_mm_dir.path(),
        &synth_mm_cases,
        &mut mm_all_base,
        &mut mm_all_new,
        &mut mm_track_base,
        &mut mm_track_new,
        &mut mm_global_base,
        &mut mm_global_new,
        &mut mm_global_new_steady,
        &mut mm_global_new_cold,
        &mut mm_canon_base,
        &mut mm_canon_new,
        &mut mm_base_matched_errs,
        &mut mm_new_matched_errs,
    );
    if !real_mm_cases.is_empty() {
        run_minimap_suite(
            &teyvat_dir,
            &real_mm_cases,
            &mut mm_all_base,
            &mut mm_all_new,
            &mut mm_track_base,
            &mut mm_track_new,
            &mut mm_global_base,
            &mut mm_global_new,
            &mut mm_global_new_steady,
            &mut mm_global_new_cold,
            &mut mm_canon_base,
            &mut mm_canon_new,
            &mut mm_base_matched_errs,
            &mut mm_new_matched_errs,
        );
    }
    bench_phase_mark("minimap_template_done", bench_t0);

    // ------------------------------------------------------------------------
    // Pairing 2: MiniMapSiftLocalizer (Real Teyvat_0_2048_SIFT if present)
    // ------------------------------------------------------------------------
    let mut sift_mm_track_base = BenchStats::default();
    let mut sift_mm_track_new = BenchStats::default();
    let mut sift_mm_global_base = BenchStats::default();
    let mut sift_mm_global_new = BenchStats::default();
    let mut sift_mm_all_base = BenchStats::default();
    let mut sift_mm_all_new = BenchStats::default();
    let mut sift_mm_base_matched: Vec<Option<f64>> = Vec::new();
    let mut sift_mm_new_matched: Vec<Option<f64>> = Vec::new();

    if has_real_teyvat && teyvat_dir.join("Teyvat_0_2048_SIFT.kp.bin").is_file() {
        let mut s_base = MiniMapSiftLocalizer::new(&teyvat_dir).unwrap();
        let mut s_new = MiniMapSiftLocalizer::new(&teyvat_dir).unwrap();
        let s_t0 = Instant::now();
        s_base.ensure_loaded().unwrap();
        let s_base_ms = s_t0.elapsed().as_secs_f64() * 1000.0;
        let s_t1 = Instant::now();
        s_new.ensure_loaded().unwrap();
        let s_new_ms = s_t1.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[LOAD] MiniMapSiftLocalizer: base={s_base_ms:.1}ms, new={s_new_ms:.1}ms | mem={:.2} MiB, has_map_256={}",
            s_new.memory_bytes() as f64 / (1024.0 * 1024.0),
            s_new.has_map_256_loaded(),
        );

        let mapback_cases: Vec<&MinimapCase> = real_mm_cases
            .iter()
            .filter(|c| c.label.starts_with("MapBack_") && c.gt_floor == 0)
            .collect();
        for case in mapback_cases {
            let view = case.image.as_view();
            let t0 = Instant::now();
            let b_res = s_base.locate_baseline_view(view, case.prev_pos).unwrap();
            let b_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let n_res = s_new.locate_pose_view(view, case.prev_pos).unwrap();
            let n_ms = t1.elapsed().as_secs_f64() * 1000.0;

            let b_err = b_res.and_then(|o| {
                let e = ((o.game_x - case.gt_x) as f64).hypot((o.game_y - case.gt_y) as f64);
                (e < 25.0).then_some(e)
            });
            let n_err = n_res.and_then(|p| {
                let e = ((p.base.game_x - case.gt_x) as f64)
                    .hypot((p.base.game_y - case.gt_y) as f64);
                (e < 25.0).then_some(e)
            });
            sift_mm_base_matched.push(b_err);
            sift_mm_new_matched.push(n_err);

            let rec = |st: &mut BenchStats, ms: f64, err: Option<f64>, p: Option<&MiniMapPoseOutput>| {
                st.total_cases += 1;
                st.latencies_ms.push(ms);
                if let Some(e) = err {
                    st.successes += 1;
                    st.pos_errors.push(e);
                    if let Some(pose) = p {
                        st.map_rot_errs.push(
                            shortest_angle_diff_deg(pose.map_rotation_deg, case.gt_map_rot).abs() as f64,
                        );
                        st.map_scale_rel_errs.push(
                            ((pose.map_scale - case.gt_map_scale).abs() / case.gt_map_scale.max(1e-3)) as f64,
                        );
                    }
                }
            };
            rec(&mut sift_mm_all_base, b_ms, b_err, None);
            rec(&mut sift_mm_all_new, n_ms, n_err, n_res.as_ref());
            if case.prev_pos.is_some() {
                rec(&mut sift_mm_track_base, b_ms, b_err, None);
                rec(&mut sift_mm_track_new, n_ms, n_err, n_res.as_ref());
            } else {
                rec(&mut sift_mm_global_base, b_ms, b_err, None);
                rec(&mut sift_mm_global_new, n_ms, n_err, n_res.as_ref());
            }
        }
    }

    // ------------------------------------------------------------------------
    // Pairing 3 & 4: BigMapSiftMatcher + SubMapSiftMatcher (Real >= 40 + Synthetic)
    // ------------------------------------------------------------------------
    let mut bm_global_base = BenchStats::default();
    let mut bm_global_new = BenchStats::default();
    let mut bm_track_base = BenchStats::default();
    let mut bm_track_new = BenchStats::default();
    let mut bm_all_base = BenchStats::default();
    let mut bm_all_new = BenchStats::default();
    let mut bm_base_matched: Vec<Option<f64>> = Vec::new();
    let mut bm_new_matched: Vec<Option<f64>> = Vec::new();
    let mut bm_sources: Vec<BigMapMatchSource> = Vec::new();

    if has_real_teyvat
        && teyvat_dir.join("Teyvat_0_256_SIFT.kp.bin").is_file()
        && teyvat_dir.join("Teyvat_0_256.png").is_file()
    {
        let mut bm_base = BigMapSiftMatcher::load_teyvat_256(&teyvat_dir).unwrap();
        let bm_t0 = Instant::now();
        let mut bm_new = BigMapSiftMatcher::load_teyvat_256(&teyvat_dir).unwrap();
        bm_new.ensure_fast_index_loaded().unwrap();
        println!(
            "[LOAD] BigMapSiftMatcher (fast_index): {:.1}ms | mem={:.2} MiB, has_fast_index={}",
            bm_t0.elapsed().as_secs_f64() * 1000.0,
            bm_new.memory_bytes() as f64 / (1024.0 * 1024.0),
            bm_new.has_fast_index_loaded(),
        );

        let bm_cases = build_real_teyvat_bigmap_corpus(&teyvat_dir, bm_new.coord_transform(), &mut rng);
        if let Some(first) = bm_cases.first() {
            let _ = bm_base.locate_big_map_rect_baseline_view(first.image.as_view());
            let _ = bm_new.locate_big_map_pose_stateless_view(first.image.as_view());
            bm_new.reset_tracking();
        }

        for case in &bm_cases {
            if case.reset_before {
                bm_new.reset_tracking();
            }
            let view = case.image.as_view();
            let t0 = Instant::now();
            let b_res = bm_base.locate_big_map_rect_baseline_view(view);
            let b_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let n_res = bm_new.locate_big_map_pose_view(view);
            let n_ms = t1.elapsed().as_secs_f64() * 1000.0;

            if case.check_stateless
                && let Ok(n_pose) = &n_res
            {
                let sl = bm_new.locate_big_map_pose_stateless_view(view).unwrap();
                assert_ne!(sl.match_source, BigMapMatchSource::DenseTracking);
                assert!(
                    (sl.rect.game_center_x - n_pose.rect.game_center_x).abs() < 4.0
                        && (sl.rect.game_center_y - n_pose.rect.game_center_y).abs() < 4.0,
                    "stateless parity mismatch for {}",
                    case.label
                );
            }

            let b_err = b_res.ok().and_then(|r| {
                let e = ((r.game_center_x - case.gt_x) as f64)
                    .hypot((r.game_center_y - case.gt_y) as f64);
                (e < 60.0).then_some(e)
            });
            let n_pose_ok = n_res.ok().filter(|p| {
                let e = ((p.rect.game_center_x - case.gt_x) as f64)
                    .hypot((p.rect.game_center_y - case.gt_y) as f64);
                e < 60.0
            });
            let n_err = n_pose_ok.map(|p| {
                ((p.rect.game_center_x - case.gt_x) as f64)
                    .hypot((p.rect.game_center_y - case.gt_y) as f64)
            });
            if let Some(p) = n_pose_ok {
                bm_sources.push(p.match_source);
            }

            bm_base_matched.push(b_err);
            bm_new_matched.push(n_err);

            let rec = |st: &mut BenchStats, ms: f64, err: Option<f64>, p: Option<&BigMapPoseOutput>| {
                st.total_cases += 1;
                st.latencies_ms.push(ms);
                if let Some(e) = err {
                    st.successes += 1;
                    st.pos_errors.push(e);
                    if let Some(pose) = p {
                        st.bigmap_rot_errs.push(
                            shortest_angle_diff_deg(pose.rotation_deg, case.gt_rot_deg).abs() as f64,
                        );
                        st.bigmap_zoom_errs
                            .push((pose.zoom - case.gt_zoom).abs() as f64);
                        st.bigmap_scale_rel_errs.push(
                            ((pose.scale - case.gt_scale).abs() / case.gt_scale.max(1e-3)) as f64,
                        );
                    }
                }
            };
            rec(&mut bm_all_base, b_ms, b_err, None);
            rec(&mut bm_all_new, n_ms, n_err, n_pose_ok.as_ref());
            if matches!(case.kind, BigMapCaseKind::TrackSequence) && !case.reset_before {
                rec(&mut bm_track_base, b_ms, b_err, None);
                rec(&mut bm_track_new, n_ms, n_err, n_pose_ok.as_ref());
            } else {
                rec(&mut bm_global_base, b_ms, b_err, None);
                rec(&mut bm_global_new, n_ms, n_err, n_pose_ok.as_ref());
            }
        }
    }

    // Pairing 4: SubMapSiftMatcher (5 real submaps + 1 synthetic submap)
    let mut sub_global_base = BenchStats::default();
    let mut sub_global_new = BenchStats::default();
    let mut sub_track_base = BenchStats::default();
    let mut sub_track_new = BenchStats::default();
    let mut sub_all_base = BenchStats::default();
    let mut sub_all_new = BenchStats::default();
    let mut sub_base_matched: Vec<Option<f64>> = Vec::new();
    let mut sub_new_matched: Vec<Option<f64>> = Vec::new();
    let mut sub_mm_base = BenchStats::default();
    let mut sub_mm_new = BenchStats::default();

    let synth_sub_dir = TempBenchDir::new("bgi_cv_bench_submap_synth");
    {
        let synth_sub_mat = build_synthetic_terrain_bgr(2048, 2048, 1.1, BENCH_SEED ^ 0xAA);
        let mut gray = Mat::default();
        imgproc::cvt_color(
            &synth_sub_mat,
            &mut gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let params = core::Vector::<i32>::new();
        imwrite(
            synth_sub_dir.path().join("Enkanomiya_0_1024.png").as_os_str(),
            &gray,
            &params,
        )
        .unwrap();
    }

    let mut submap_targets: Vec<(SceneMapKind, PathBuf, OwnedImage, f64)> = Vec::new();
    {
        let synth_img = CvImage::imread_gray(&synth_sub_dir.path().join("Enkanomiya_0_1024.png"))
            .unwrap()
            .to_owned_image()
            .unwrap();
        submap_targets.push((
            SceneMapKind::Enkanomiya,
            synth_sub_dir.path().to_path_buf(),
            synth_img,
            3.2,
        ));
    }
    let real_submaps = [
        (SceneMapKind::Enkanomiya, "Enkanomiya_0_1024.png", 3.5),
        (SceneMapKind::TheChasm, "TheChasm_0_1024.png", 3.0),
        (SceneMapKind::SeaOfBygoneEras, "SeaOfBygoneEras_0_1024.png", 3.5),
        (SceneMapKind::AncientSacredMountain, "AncientSacredMountain_0_1024.png", 3.8),
        (SceneMapKind::TempleOfSpace, "TempleOfSpace_0_1024.png", 3.5),
    ];
    for (kind, file, max_z) in real_submaps {
        let dir = root.join(kind.as_str());
        let p = dir.join(file);
        if p.is_file()
            && let Ok(cv) = CvImage::imread_gray(&p)
            && let Ok(own) = cv.to_owned_image()
        {
            submap_targets.push((kind, dir, own, max_z));
        }
    }

    let mut total_bigmap_cases = bm_all_new.total_cases;
    for (kind, dir, full, max_z) in submap_targets {
        let mut sm_base = SubMapSiftMatcher::new(kind, &dir).unwrap();
        let mut sm_new = SubMapSiftMatcher::new(kind, &dir).unwrap();
        sm_new.ensure_loaded().unwrap();

        let sub_cases = build_submap_cases_for_image(kind.as_str(), &full, kind.coord_transform(), max_z);
        total_bigmap_cases += sub_cases.len();
        // 触发基线懒加载 SIFT 并预热 1 帧
        let _ = sm_base.locate_big_map_rect_baseline_view(sub_cases[0].image.as_view());
        let _ = sm_new.locate_big_map_pose_stateless_view(sub_cases[0].image.as_view());
        sm_new.reset_tracking();

        for case in &sub_cases {
            if case.reset_before {
                sm_new.reset_tracking();
            }
            let view = case.image.as_view();
            let t0 = Instant::now();
            let b_res = sm_base.locate_big_map_rect_baseline_view(view);
            let b_ms = t0.elapsed().as_secs_f64() * 1000.0;

            let t1 = Instant::now();
            let n_res = sm_new.locate_big_map_pose_view(view);
            let n_ms = t1.elapsed().as_secs_f64() * 1000.0;

            let b_err = b_res.ok().and_then(|r| {
                let e = ((r.game_center_x - case.gt_x) as f64)
                    .hypot((r.game_center_y - case.gt_y) as f64);
                (e < 35.0).then_some(e)
            });
            let n_pose_ok = n_res.ok().filter(|p| {
                let e = ((p.rect.game_center_x - case.gt_x) as f64)
                    .hypot((p.rect.game_center_y - case.gt_y) as f64);
                e < 35.0
            });
            let n_err = n_pose_ok.map(|p| {
                ((p.rect.game_center_x - case.gt_x) as f64)
                    .hypot((p.rect.game_center_y - case.gt_y) as f64)
            });

            sub_base_matched.push(b_err);
            sub_new_matched.push(n_err);

            let rec = |st: &mut BenchStats, ms: f64, err: Option<f64>, p: Option<&BigMapPoseOutput>| {
                st.total_cases += 1;
                st.latencies_ms.push(ms);
                if let Some(e) = err {
                    st.successes += 1;
                    st.pos_errors.push(e);
                    if let Some(pose) = p {
                        st.bigmap_rot_errs.push(
                            shortest_angle_diff_deg(pose.rotation_deg, case.gt_rot_deg).abs() as f64,
                        );
                        st.bigmap_zoom_errs
                            .push((pose.zoom - case.gt_zoom).abs() as f64);
                        st.bigmap_scale_rel_errs.push(
                            ((pose.scale - case.gt_scale).abs() / case.gt_scale.max(1e-3)) as f64,
                        );
                    }
                }
            };
            rec(&mut sub_all_base, b_ms, b_err, None);
            rec(&mut sub_all_new, n_ms, n_err, n_pose_ok.as_ref());
            if matches!(case.kind, BigMapCaseKind::TrackSequence) && !case.reset_before {
                rec(&mut sub_track_base, b_ms, b_err, None);
                rec(&mut sub_track_new, n_ms, n_err, n_pose_ok.as_ref());
            } else {
                rec(&mut sub_global_base, b_ms, b_err, None);
                rec(&mut sub_global_new, n_ms, n_err, n_pose_ok.as_ref());
            }
        }

        // SubMap Minimap 对比（全局 + 追踪）
        let mw = full.width() as usize;
        let mh = full.height() as usize;
        let mut hi_bgr = vec![0u8; mw * mh * 3];
        for (i, &v) in full.data().iter().enumerate() {
            hi_bgr[i * 3] = v;
            hi_bgr[i * 3 + 1] = v;
            hi_bgr[i * 3 + 2] = v;
        }
        let centers = find_textured_centers_1x(&hi_bgr, mw, mh, &mut rng, 2, 260, 18.0);
        for (ci, &(mx, my)) in centers.iter().enumerate() {
            let (wx, wy) = kind.coord_transform().image_to_game(mx as f32, my as f32);
            let mm_img = render_minimap_212_from_1x(
                &hi_bgr,
                mw,
                mh,
                mx as f64,
                my as f64,
                1.0,
                0.0,
                (ci as f32 * 70.0 + 20.0).rem_euclid(360.0),
                Some(35.0),
                MinimapAugment::None,
            );
            let hint = if ci == 1 { Some((wx + 6.0, wy - 6.0)) } else { None };
            let t0 = Instant::now();
            let b_m = sm_base.locate_minimap_baseline_view(mm_img.as_view(), hint).unwrap();
            let b_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t1 = Instant::now();
            let n_m = sm_new.locate_minimap_pose_view(mm_img.as_view(), hint).unwrap();
            let n_ms = t1.elapsed().as_secs_f64() * 1000.0;

            sub_mm_base.total_cases += 1;
            sub_mm_base.latencies_ms.push(b_ms);
            if let Some(o) = b_m {
                let e = ((o.game_x - wx) as f64).hypot((o.game_y - wy) as f64);
                if e < 20.0 {
                    sub_mm_base.successes += 1;
                    sub_mm_base.pos_errors.push(e);
                }
            }
            sub_mm_new.total_cases += 1;
            sub_mm_new.latencies_ms.push(n_ms);
            if let Some(p) = n_m {
                let e = ((p.base.game_x - wx) as f64).hypot((p.base.game_y - wy) as f64);
                if e < 20.0 {
                    sub_mm_new.successes += 1;
                    sub_mm_new.pos_errors.push(e);
                }
            }
        }
    }

    if has_real_teyvat {
        assert!(
            total_bigmap_cases >= 40,
            "expected >= 40 bigmap benchmark cases, got {total_bigmap_cases}"
        );
    }

    // ------------------------------------------------------------------------
    // Pairing 5: 角色朝向 & 镜头朝向（48 帧：锐角内凹 + 宽底钝角 + 噪声背景）
    // ------------------------------------------------------------------------
    let mut char_base_stats = BenchStats::default();
    let mut char_new_stats = BenchStats::default();
    let mut cam_new_stats = BenchStats::default();
    let mut preproc = MiniMapPreprocessor::new().unwrap();

    for i in 0..48usize {
        let gt_char = ((i as f32) * 7.5 - 175.0).clamp(-178.0, 178.0);
        let gt_cam = ((i as f32) * 7.5 + 5.0).rem_euclid(360.0);
        let obtuse = i % 3 == 2;
        let bg_luma = if i % 4 == 0 { 205u8 } else { 88u8 };

        let mut buf = vec![0u8; 156 * 156 * 3];
        for y in 0..156usize {
            for x in 0..156usize {
                let tex = (((x * 13 + y * 29 + i * 7) % 37) as i32 - 18) as f32;
                let base = (bg_luma as f32 + tex).clamp(20.0, 230.0);
                let dx = x as f32 - 78.0;
                let dy = y as f32 - 78.0;
                let r = dx.hypot(dy);
                let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                let diff = ((ang - gt_cam + 540.0).rem_euclid(360.0) - 180.0).abs();
                let a2 = if diff <= 45.5 {
                    ((137.0 + 1.43 * r).min(255.0)) / 255.0
                } else {
                    1.0
                };
                let v = (base * a2 + 255.0 * (1.0 - a2)).clamp(0.0, 255.0) as u8;
                let p = (y * 156 + x) * 3;
                buf[p] = v;
                buf[p + 1] = v;
                buf[p + 2] = v;
            }
        }
        draw_player_arrow_bgr(&mut buf, 156, 156, gt_char, obtuse);
        let img = OwnedImage::from_tight(buf, 156, 156, ImageFormat::Bgr24).unwrap();
        let view = img.as_view();

        let t0 = Instant::now();
        let b_ang = compute_character_orientation_baseline_view(view).unwrap();
        let b_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let n_ang = compute_character_orientation_f32_view(view).unwrap();
        let n_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let (cam_est, _) = preproc.compute_camera_orientation_view(view).unwrap();
        cam_new_stats
            .cam_angle_errs
            .push(shortest_angle_diff_deg(cam_est, gt_cam).abs() as f64);

        char_base_stats.total_cases += 1;
        char_base_stats.latencies_ms.push(b_ms);
        if let Some(a) = b_ang {
            let e = shortest_angle_diff_deg(a as f32, gt_char).abs() as f64;
            if e < 20.0 {
                char_base_stats.successes += 1;
                char_base_stats.pos_errors.push(e);
            }
        }

        char_new_stats.total_cases += 1;
        char_new_stats.latencies_ms.push(n_ms);
        if let Some(a) = n_ang {
            let e = shortest_angle_diff_deg(a, gt_char).abs() as f64;
            char_new_stats.char_angle_errs.push(e);
            if e < 15.0 {
                char_new_stats.successes += 1;
                char_new_stats.pos_errors.push(e);
            }
        }
    }

    // ========================================================================
    // 打印结构化对比表与量化指标
    // ========================================================================
    print_table_header("Milestone M4 Baseline-vs-New Benchmark Summary");
    print_comparison_row("1. Minimap Template (All)", &mm_all_base, &mm_all_new);
    print_comparison_row("1a. Minimap Template (Track)", &mm_track_base, &mm_track_new);
    print_comparison_row("1b. Minimap Template (Global)", &mm_global_base, &mm_global_new);
    print_comparison_row("1c. Minimap Template (Canon)", &mm_canon_base, &mm_canon_new);
    if sift_mm_all_new.total_cases > 0 {
        print_comparison_row("2. Minimap SIFT (All)", &sift_mm_all_base, &sift_mm_all_new);
        print_comparison_row("2a. Minimap SIFT (Track)", &sift_mm_track_base, &sift_mm_track_new);
        print_comparison_row("2b. Minimap SIFT (Global)", &sift_mm_global_base, &sift_mm_global_new);
    }
    if bm_all_new.total_cases > 0 {
        print_comparison_row("3. BigMap Teyvat (All)", &bm_all_base, &bm_all_new);
        print_comparison_row("3a. BigMap Teyvat (Global)", &bm_global_base, &bm_global_new);
        print_comparison_row("3b. BigMap Teyvat (Track)", &bm_track_base, &bm_track_new);
    }
    print_comparison_row("4. SubMap BigMap (All)", &sub_all_base, &sub_all_new);
    print_comparison_row("4a. SubMap BigMap (Global)", &sub_global_base, &sub_global_new);
    print_comparison_row("4b. SubMap BigMap (Track)", &sub_track_base, &sub_track_new);
    print_comparison_row("4c. SubMap Minimap", &sub_mm_base, &sub_mm_new);
    print_comparison_row("5. Char Orientation (Err=deg)", &char_base_stats, &char_new_stats);

    print_latency_dist_header("New-Path Latency Distribution (P50 / P95 / Max)");
    print_latency_dist_row("1. Minimap Template (All)", &mm_all_new);
    print_latency_dist_row("1a. Minimap Template (Track)", &mm_track_new);
    print_latency_dist_row("1b. Minimap Template (Global)", &mm_global_new);
    print_latency_dist_row("1b-steady. Global (no lazy load)", &mm_global_new_steady);
    print_latency_dist_row("1b-cold. Global (triggered lazy)", &mm_global_new_cold);
    print_latency_dist_row("1c. Minimap Template (Canon)", &mm_canon_new);
    if sift_mm_all_new.total_cases > 0 {
        print_latency_dist_row("2a. Minimap SIFT (Track)", &sift_mm_track_new);
        print_latency_dist_row("2b. Minimap SIFT (Global)", &sift_mm_global_new);
    }
    if bm_all_new.total_cases > 0 {
        print_latency_dist_row("3a. BigMap Teyvat (Global)", &bm_global_new);
        print_latency_dist_row("3b. BigMap Teyvat (Track)", &bm_track_new);
    }
    print_latency_dist_row("4a. SubMap BigMap (Global)", &sub_global_new);
    print_latency_dist_row("4b. SubMap BigMap (Track)", &sub_track_new);
    print_latency_dist_row("4c. SubMap Minimap", &sub_mm_new);
    print_latency_dist_row("5. Char Orientation", &char_new_stats);
    bench_phase_mark("done", bench_t0);

    let (mm_m_base, mm_m_new, mm_m_cnt) = matched_pos_means(&mm_base_matched_errs, &mm_new_matched_errs);
    let (bm_m_base, bm_m_new, bm_m_cnt) = matched_pos_means(&bm_base_matched, &bm_new_matched);
    let (sub_m_base, sub_m_new, sub_m_cnt) = matched_pos_means(&sub_base_matched, &sub_new_matched);

    let mm_cam_mae = BenchStats::mean(&mm_all_new.cam_angle_errs);
    let mm_char_mae = BenchStats::mean(&mm_all_new.char_angle_errs);
    let mm_rot_mae = BenchStats::mean(&mm_all_new.map_rot_errs);
    let mm_scale_rel = BenchStats::mean(&mm_all_new.map_scale_rel_errs);
    let orient_cam_mae = BenchStats::mean(&cam_new_stats.cam_angle_errs);
    let orient_char_mae = BenchStats::mean(&char_new_stats.char_angle_errs);

    println!("\n=== Pose & Orientation Accuracy ===");
    println!(
        "Minimap matched({mm_m_cnt}): base_pos={mm_m_base:.3}u, new_pos={mm_m_new:.3}u | cam_MAE={mm_cam_mae:.3}°, char_MAE={mm_char_mae:.3}°, map_rot_MAE={mm_rot_mae:.3}°, map_scale_rel={:.3}%",
        mm_scale_rel * 100.0
    );
    println!(
        "Orient suite(48): cam_MAE={orient_cam_mae:.3}°, char_MAE={orient_char_mae:.3}°"
    );
    if bm_all_new.successes > 0 {
        let bm_rot_mae = BenchStats::mean(&bm_all_new.bigmap_rot_errs);
        let bm_zoom_mae = BenchStats::mean(&bm_all_new.bigmap_zoom_errs);
        let bm_scale_rel = BenchStats::mean(&bm_all_new.bigmap_scale_rel_errs);
        println!(
            "BigMap Teyvat matched({bm_m_cnt}): base_pos={bm_m_base:.3}u, new_pos={bm_m_new:.3}u | rot_MAE={bm_rot_mae:.3}°, zoom_MAE={bm_zoom_mae:.4}, scale_rel={:.3}% | sources={bm_sources:?}",
            bm_scale_rel * 100.0
        );
    }
    if sub_all_new.successes > 0 {
        let sub_rot_mae = BenchStats::mean(&sub_all_new.bigmap_rot_errs);
        let sub_zoom_mae = BenchStats::mean(&sub_all_new.bigmap_zoom_errs);
        let sub_scale_rel = BenchStats::mean(&sub_all_new.bigmap_scale_rel_errs);
        println!(
            "SubMap BigMap matched({sub_m_cnt}): base_pos={sub_m_base:.3}u, new_pos={sub_m_new:.3}u | rot_MAE={sub_rot_mae:.3}°, zoom_MAE={sub_zoom_mae:.4}, scale_rel={:.3}%",
            sub_scale_rel * 100.0
        );
    }

    // ========================================================================
    // 量化验收门限：全构建强制精度与成功率；Release 构建强制耗时提速
    // ========================================================================
    assert!(mm_cam_mae < 2.0, "minimap camera_angle MAE {mm_cam_mae:.3}° >= 2.0°");
    assert!(orient_cam_mae < 2.0, "orient camera_angle MAE {orient_cam_mae:.3}° >= 2.0°");
    assert!(mm_char_mae < 5.0, "minimap character_angle MAE {mm_char_mae:.3}° >= 5.0°");
    assert!(orient_char_mae < 5.0, "orient character_angle MAE {orient_char_mae:.3}° >= 5.0°");
    assert!(mm_rot_mae < 1.5, "minimap map_rotation_deg MAE {mm_rot_mae:.3}° >= 1.5°");
    assert!(
        mm_scale_rel < 0.03,
        "minimap map_scale rel err {:.3}% >= 3%",
        mm_scale_rel * 100.0
    );

    assert!(
        mm_canon_new.mean_pos_err() <= mm_canon_base.mean_pos_err() + 0.5
            && mm_canon_new.mean_pos_err() <= 2.5,
        "canonical minimap pos err too high: new={:.3}, base={:.3}",
        mm_canon_new.mean_pos_err(),
        mm_canon_base.mean_pos_err()
    );
    assert!(
        mm_m_new <= mm_m_base + 0.5 && mm_all_new.success_rate() > mm_all_base.success_rate(),
        "minimap corpus gate failed: matched_new={mm_m_new:.3} matched_base={mm_m_base:.3} ok_new={:.3} ok_base={:.3}",
        mm_all_new.success_rate(),
        mm_all_base.success_rate()
    );

    if sift_mm_all_new.total_cases > 0 {
        let (sm_b, sm_n, _) = matched_pos_means(&sift_mm_base_matched, &sift_mm_new_matched);
        assert!(
            sm_n <= sm_b + 0.5 && sift_mm_all_new.success_rate() >= sift_mm_all_base.success_rate(),
            "MiniMapSiftLocalizer gate failed: matched_new={sm_n:.3} matched_base={sm_b:.3} ok_new={:.3} ok_base={:.3}",
            sift_mm_all_new.success_rate(),
            sift_mm_all_base.success_rate()
        );
    }

    if bm_all_new.total_cases > 0 {
        let bm_rot_mae = BenchStats::mean(&bm_all_new.bigmap_rot_errs);
        let bm_zoom_mae = BenchStats::mean(&bm_all_new.bigmap_zoom_errs);
        let bm_scale_rel = BenchStats::mean(&bm_all_new.bigmap_scale_rel_errs);
        assert!(bm_rot_mae < 1.0, "bigmap rotation_deg MAE {bm_rot_mae:.3}° >= 1.0°");
        assert!(bm_zoom_mae < 0.15, "bigmap zoom MAE {bm_zoom_mae:.4} >= 0.15");
        assert!(
            bm_scale_rel < 0.03,
            "bigmap scale rel err {:.3}% >= 3%",
            bm_scale_rel * 100.0
        );
        assert!(
            bm_m_new <= bm_m_base + 0.5 && bm_all_new.success_rate() > bm_all_base.success_rate(),
            "BigMapSiftMatcher gate failed: matched_new={bm_m_new:.3} matched_base={bm_m_base:.3} ok_new={:.3} ok_base={:.3}",
            bm_all_new.success_rate(),
            bm_all_base.success_rate()
        );
    }

    let sub_rot_mae = BenchStats::mean(&sub_all_new.bigmap_rot_errs);
    let sub_zoom_mae = BenchStats::mean(&sub_all_new.bigmap_zoom_errs);
    let sub_scale_rel = BenchStats::mean(&sub_all_new.bigmap_scale_rel_errs);
    assert!(sub_rot_mae < 1.0, "submap rotation_deg MAE {sub_rot_mae:.3}° >= 1.0°");
    assert!(sub_zoom_mae < 0.15, "submap zoom MAE {sub_zoom_mae:.4} >= 0.15");
    assert!(
        sub_scale_rel < 0.03,
        "submap scale rel err {:.3}% >= 3%",
        sub_scale_rel * 100.0
    );
    assert!(
        sub_m_new <= sub_m_base + 0.5 && sub_all_new.success_rate() > sub_all_base.success_rate(),
        "SubMapSiftMatcher gate failed: matched_new={sub_m_new:.3} matched_base={sub_m_base:.3} ok_new={:.3} ok_base={:.3}",
        sub_all_new.success_rate(),
        sub_all_base.success_rate()
    );

    assert!(
        char_new_stats.success_rate() > char_base_stats.success_rate(),
        "character orientation success rate gate failed: new={:.3} base={:.3}",
        char_new_stats.success_rate(),
        char_base_stats.success_rate()
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            mm_track_new.mean_ms() < mm_track_base.mean_ms(),
            "minimap tracking not faster in release: new={:.3}ms base={:.3}ms",
            mm_track_new.mean_ms(),
            mm_track_base.mean_ms()
        );
        assert!(
            mm_global_new.mean_ms() < mm_global_base.mean_ms(),
            "minimap global not faster in release: new={:.3}ms base={:.3}ms",
            mm_global_new.mean_ms(),
            mm_global_base.mean_ms()
        );
        if sift_mm_all_new.total_cases > 0 {
            assert!(
                sift_mm_track_new.mean_ms() < sift_mm_track_base.mean_ms(),
                "minimap SIFT tracking not faster in release: new={:.3}ms base={:.3}ms",
                sift_mm_track_new.mean_ms(),
                sift_mm_track_base.mean_ms()
            );
            assert!(
                sift_mm_global_new.mean_ms() < sift_mm_global_base.mean_ms(),
                "minimap SIFT global not faster in release: new={:.3}ms base={:.3}ms",
                sift_mm_global_new.mean_ms(),
                sift_mm_global_base.mean_ms()
            );
        }
        if bm_all_new.total_cases > 0 {
            assert!(
                bm_global_new.mean_ms() < bm_global_base.mean_ms(),
                "bigmap global not faster in release: new={:.3}ms base={:.3}ms",
                bm_global_new.mean_ms(),
                bm_global_base.mean_ms()
            );
            assert!(
                bm_track_new.mean_ms() < bm_track_base.mean_ms(),
                "bigmap tracking not faster in release: new={:.3}ms base={:.3}ms",
                bm_track_new.mean_ms(),
                bm_track_base.mean_ms()
            );
        }
        assert!(
            sub_global_new.mean_ms() < sub_global_base.mean_ms(),
            "submap global not faster in release: new={:.3}ms base={:.3}ms",
            sub_global_new.mean_ms(),
            sub_global_base.mean_ms()
        );
        assert!(
            sub_track_new.mean_ms() < sub_track_base.mean_ms(),
            "submap tracking not faster in release: new={:.3}ms base={:.3}ms",
            sub_track_new.mean_ms(),
            sub_track_base.mean_ms()
        );
        assert!(
            char_new_stats.mean_ms() < char_base_stats.mean_ms(),
            "char orientation not faster in release: new={:.3}ms base={:.3}ms",
            char_new_stats.mean_ms(),
            char_base_stats.mean_ms()
        );
    }
}

/// 50 张真实运行失败帧（`target/debug/log/failed`，兼容 `release/log/failed` 回退）回归与诊断。
/// 仅输出耗时（mean/p50/p95/max）、命中/未命中/报错率统计，不强行断言原失败帧必过。
#[test]
fn failed_frames_50_regression_diagnostics() {
    let t0 = Instant::now();
    let Some(failed_dir) = resolve_failed_frames_dir() else {
        println!("[FAILED50] no failed frames directory found; skipping");
        return;
    };
    let teyvat_dir = map_root_dir().join("Teyvat");
    if !teyvat_dir.join("mapback_info.json").is_file() {
        println!("[FAILED50] no real Teyvat map assets found; skipping");
        return;
    }

    let mut frames: Vec<PathBuf> = fs::read_dir(&failed_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        })
        .collect();
    frames.sort();
    println!(
        "[FAILED50] dir={} count={}",
        failed_dir.display(),
        frames.len()
    );
    if frames.is_empty() {
        return;
    }

    let mm_cfg = bench_config_from_env(None);
    let mm_load_t0 = Instant::now();
    let mut mm_loc = TeyvatMiniMapLocalizer::with_config(&teyvat_dir, mm_cfg.clone()).unwrap();
    mm_loc.ensure_loaded().unwrap();
    let mm_load_ms = mm_load_t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "[FAILED50] preset={} scope={:?} workers={} coarse={}MiB sparse={}MiB tier0_fft={} top_k={}",
        bench_preset_label(),
        mm_cfg.load_scope,
        mm_cfg.max_scan_workers,
        mm_cfg.coarse_budget_bytes / (1024 * 1024),
        mm_cfg.sparse_fine_budget_bytes / (1024 * 1024),
        mm_cfg.tier0_fft_cache,
        mm_cfg.tier0_fallback_top_k,
    );
    bench_phase_mark(
        &format!(
            "failed50_minimap_loaded ({} layers, {mm_load_ms:.1}ms)",
            mm_loc.loaded_layer_count()
        ),
        t0,
    );

    let has_bigmap = teyvat_dir.join("Teyvat_0_256_SIFT.kp.bin").is_file()
        && teyvat_dir.join("Teyvat_0_256.png").is_file();
    let mut bm_opt = if has_bigmap {
        let bm_load_t0 = Instant::now();
        let mut bm = BigMapSiftMatcher::load_teyvat_256(&teyvat_dir).unwrap();
        let _ = bm.ensure_fast_index_loaded();
        println!(
            "[FAILED50] BigMap cold load: {:.1}ms",
            bm_load_t0.elapsed().as_secs_f64() * 1000.0
        );
        Some(bm)
    } else {
        None
    };

    let mut mm_all = BenchStats::default();
    let mut mm_all_steady = BenchStats::default();
    let mut mm_all_cold = BenchStats::default();
    let mut mm_bigfail = BenchStats::default();
    let mut mm_unknown = BenchStats::default();
    let mut mm_errors = 0usize;
    let mut mm_extract_errors = 0usize;
    let mut bm_stats = BenchStats::default();
    let mut bm_errors = 0usize;
    mm_loc.reset_lazy_load_stats();

    for path in &frames {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        let is_bigmap_fail = name.contains("bigmap_sift_fail");
        let img = match CvImage::imread_color(path).and_then(|c| c.to_owned_image()) {
            Ok(i) => i,
            Err(_) => {
                mm_extract_errors += 1;
                continue;
            }
        };

        // Minimap global locate
        mm_loc.reset_last_layer();
        match bgi_cv::matchers::extract_minimap_bgr_view(img.as_view()) {
            Ok(mm_cv) => {
                if let Ok(mm_own) = mm_cv.to_owned_image() {
                    let lazy_before = mm_loc.lazy_load_stats().total_loads();
                    let s0 = Instant::now();
                    let res = mm_loc.locate_pose_view(mm_own.as_view(), None, 2, None);
                    let ms = s0.elapsed().as_secs_f64() * 1000.0;
                    let triggered_lazy = mm_loc.lazy_load_stats().total_loads() > lazy_before;
                    let ok = match res {
                        Ok(Some(_)) => true,
                        Ok(None) => false,
                        Err(_) => {
                            mm_errors += 1;
                            false
                        }
                    };
                    mm_all.total_cases += 1;
                    mm_all.latencies_ms.push(ms);
                    if ok {
                        mm_all.successes += 1;
                    }
                    let split_bucket = if triggered_lazy {
                        &mut mm_all_cold
                    } else {
                        &mut mm_all_steady
                    };
                    split_bucket.total_cases += 1;
                    split_bucket.latencies_ms.push(ms);
                    if ok {
                        split_bucket.successes += 1;
                    }
                    let bucket = if is_bigmap_fail {
                        &mut mm_bigfail
                    } else {
                        &mut mm_unknown
                    };
                    bucket.total_cases += 1;
                    bucket.latencies_ms.push(ms);
                    if ok {
                        bucket.successes += 1;
                    }
                } else {
                    mm_extract_errors += 1;
                }
            }
            Err(_) => {
                mm_extract_errors += 1;
            }
        }

        // BigMap stateless locate on bigmap_sift_fail frames
        if is_bigmap_fail
            && let Some(bm) = bm_opt.as_mut()
            && let Ok(gray_cv) = CvImage::imread_gray(path)
            && let Ok(gray_own) = gray_cv.to_owned_image()
        {
            let s1 = Instant::now();
            let res = bm.locate_big_map_pose_stateless_view(gray_own.as_view());
            let ms = s1.elapsed().as_secs_f64() * 1000.0;
            bm_stats.total_cases += 1;
            bm_stats.latencies_ms.push(ms);
            match res {
                Ok(_) => bm_stats.successes += 1,
                Err(_) => bm_errors += 1,
            }
        }
    }

    println!("\n=== Failed Frames (50x 1080p) Regression Diagnostics ===");
    println!(
        "| {:<34} | {:>5} | {:>6} | {:>7} | {:>7} | {:>7} | {:>7} | {:>4} |",
        "Bucket", "N", "Hit %", "Mean ms", "P50 ms", "P95 ms", "Max ms", "Err"
    );
    println!(
        "|{:-<36}|{:-<7}|{:-<8}|{:-<9}|{:-<9}|{:-<9}|{:-<9}|{:-<6}|",
        "", "", "", "", "", "", "", ""
    );
    let print_bucket = |label: &str, st: &BenchStats, errs: usize| {
        println!(
            "| {label:<34} | {:>5} | {:>5.1}% | {:>7.2} | {:>7.2} | {:>7.2} | {:>7.2} | {:>4} |",
            st.total_cases,
            st.success_rate() * 100.0,
            st.mean_ms(),
            st.p50_ms(),
            st.p95_ms(),
            st.max_ms(),
            errs,
        );
    };
    print_bucket("Minimap (All failed frames)", &mm_all, mm_errors + mm_extract_errors);
    print_bucket("Minimap steady (no lazy load)", &mm_all_steady, 0);
    print_bucket("Minimap cold (triggered lazy)", &mm_all_cold, 0);
    print_bucket("Minimap (bigmap_sift_fail)", &mm_bigfail, 0);
    print_bucket("Minimap (active_unknown_frame)", &mm_unknown, 0);
    print_bucket("BigMap stateless (bigmap_sift_fail)", &bm_stats, bm_errors);
    print_memory_stats("FAILED50 minimap end", &mm_loc.memory_stats());
    print_lazy_stats("FAILED50 minimap", &mm_loc.lazy_load_stats());
    if let Some(bm) = bm_opt.as_ref() {
        println!(
            "[MEM] FAILED50 BigMap: {:.2} MiB (has_fast_index={})",
            bm.memory_bytes() as f64 / (1024.0 * 1024.0),
            bm.has_fast_index_loaded(),
        );
    }
    bench_phase_mark("failed50_done", t0);
}
