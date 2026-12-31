use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(test)]
use std::time::Instant;

use opencv::core::{self, CV_32F, Mat, MatTraitConst, MatTraitConstManual, MatTraitManual, Rect, Scalar, Size};
use opencv::imgcodecs::{IMREAD_COLOR, IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_LINEAR, THRESH_BINARY};
#[cfg(test)]
use opencv::imgproc::INTER_CUBIC;
use serde::Deserialize;

use crate::CvError;
use crate::matchers::{FastZnccMatcher, PreparedZnccTemplate};
use crate::orientation::MiniMapPreprocessor;
use crate::sparse_tile::{SparseTileGrayMap, TileCache};

const PYR_ROUGH_SIZE: i32 = 26;
const ROUGH_SIZE: i32 = 52;
const EXACT_SIZE: i32 = 130;
const ROUGH_ZOOM: f32 = 5.0;
const EXACT_ZOOM: f32 = 2.0;
const ROUGH_SEARCH_RADIUS: f32 = 50.0;
const EXACT_SEARCH_RADIUS: i32 = 10;
const EXACT_TRACK_RADIUS: i32 = 5;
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

pub struct TemplateMapLayer {
    pub layer_id: String,
    pub floor: i32,
    pub scale: f32,
    pub left: f32,
    pub top: f32,
    coarse_matcher: FastZnccMatcher,
    /// 仅对 `MapBack_*` 主地表大图构建的 `0.1x`（`26×26`）金字塔粗匹配器（全图仅增 ~6.5 MiB）。
    /// 全局重定位时先在 1/4 面积上并行初筛，直接进 `0.5x` 精匹配终审，可将全局定位再提速 4~5×。
    pyramid_matcher: Option<FastZnccMatcher>,
    /// `0.5x` 半分辨率下压缩后的 256×256 稀疏 LZ4 灰度瓦片地图。
    sparse_fine: SparseTileGrayMap,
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
        Rect::new(
            center_x - half_side - mini_size / 2,
            center_y - half_side - mini_size / 2,
            half_side * 2 + mini_size,
            half_side * 2 + mini_size,
        )
    }

    fn rough_match_global(
        &self,
        tpl: &PreparedZnccTemplate,
    ) -> Result<((f32, f32), f64), CvError> {
        let (loc, val) = self.coarse_matcher.match_global(tpl)?;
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
        let sx = (self.coarse_matcher.width() as f32) / (pm.width().max(1) as f32);
        let sy = (self.coarse_matcher.height() as f32) / (pm.height().max(1) as f32);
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
        let (rx, ry) = self.world_to_map(prev_world.0, prev_world.1, ROUGH_ZOOM);
        let desired = Self::search_rect(
            rx,
            ry,
            (ROUGH_SEARCH_RADIUS * self.scale) as i32,
            ROUGH_SIZE,
        );
        let bounds = Rect::new(
            0,
            0,
            self.coarse_matcher.width(),
            self.coarse_matcher.height(),
        );
        let roi = desired & bounds;
        if roi.width < ROUGH_SIZE || roi.height < ROUGH_SIZE {
            return Ok(None);
        }
        let (loc, val) = self.coarse_matcher.match_roi(tpl, roi)?;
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

        let mut lo_chs: Vec<Mat> = Vec::with_capacity(3);
        for c in 0..3 {
            let mut warped = Mat::default();
            imgproc::warp_affine(
                &self.coarse_matcher.source[c],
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
        let bounds = Rect::new(0, 0, self.sparse_fine.width, self.sparse_fine.height);
        let roi = desired & bounds;
        if roi.width < EXACT_SIZE || roi.height < EXACT_SIZE {
            return Ok(None);
        }
        self.sparse_fine
            .extract_roi_into(layer_idx, roi, roi_buf, cache)?;

        // 常规 3 通道彩色小地图模板：使用 Brovey 全色锐化 3 通道 ROI（即使极端双通道饱和仅剩单通道，
        // 仍需对应底图彩色通道而非 BT.601 灰度）；单通道灰度模板则直接走单通道掩膜 ZNCC。
        let use_color = exact_tpl.source_channels >= 3 && self.coarse_matcher.source.len() == 3;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerLoadScope {
    /// Loads surface, terrain-patch, and city layers (including `template_match_studio_mapback` / `cities`), skipping underground `layer_map*` / `*layers*`.
    SurfaceOnly,
    /// Loads every layer JSON in the directory (including underground `layer_map*` and `template_match_studio_layers*`).
    AllLayers,
}

/// Template-match Teyvat minimap localizer backed by `0.5x` sparse LZ4 tiles.
pub struct TeyvatMiniMapLocalizer {
    map_dir: PathBuf,
    load_scope: LayerLoadScope,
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
    /// 精匹配复用的 ≤ 150×150 ROI 缓冲区。
    exact_roi_buf: Mat,
}

impl TeyvatMiniMapLocalizer {
    pub fn new(
        map_dir: impl AsRef<Path>,
        load_scope: LayerLoadScope,
    ) -> Result<Self, CvError> {
        Ok(Self {
            map_dir: map_dir.as_ref().to_path_buf(),
            load_scope,
            preprocessor: MiniMapPreprocessor::new()?,
            layers: Vec::new(),
            spatial_grid: HashMap::new(),
            tier_layers: [Vec::new(), Vec::new(), Vec::new()],
            prev_layer_idx: None,
            pending_layer_idx: None,
            tile_cache: TileCache::default(),
            exact_roi_buf: Mat::default(),
        })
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
            .map(|l| l.sparse_fine.compressed_bytes())
            .sum()
    }

    /// 返回全部已加载图层粗匹配彩色图（`0.2x` 与主地表 `0.1x` 金字塔）的常驻字节数。
    pub fn coarse_bytes(&self) -> usize {
        self.layers
            .iter()
            .map(|l| {
                let c_bytes = (l.coarse_matcher.width().max(0) as usize)
                    * (l.coarse_matcher.height().max(0) as usize)
                    * l.coarse_matcher.source.len();
                let p_bytes = l.pyramid_matcher.as_ref().map_or(0, |pm| {
                    (pm.width().max(0) as usize)
                        * (pm.height().max(0) as usize)
                        * pm.source.len()
                });
                c_bytes + p_bytes
            })
            .sum()
    }

    pub fn has_layer(&self, layer_id: &str) -> bool {
        self.layers.iter().any(|l| l.layer_id == layer_id)
    }

    fn overlapping_layers(&self, world_pos: (f32, f32), radius: f32) -> Vec<usize> {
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
                        .is_some_and(|n| Self::should_load_manifest(n, self.load_scope))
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
                if self.load_scope == LayerLoadScope::SurfaceOnly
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

        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 6)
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
            let sparse_fine = SparseTileGrayMap::from_gray_mat(&half_gray, 0)?;
            let coarse_matcher =
                FastZnccMatcher::new(&color_mat, Size::new(ROUGH_SIZE, ROUGH_SIZE))?;
            let pyramid_matcher = if job.item.layer_id.starts_with("MapBack_")
                && color_mat.cols() >= PYR_ROUGH_SIZE * 2
                && color_mat.rows() >= PYR_ROUGH_SIZE * 2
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
                Some(FastZnccMatcher::new(
                    &pyr_color,
                    Size::new(PYR_ROUGH_SIZE, PYR_ROUGH_SIZE),
                )?)
            } else {
                None
            };
            Ok(Some(TemplateMapLayer {
                layer_id: job.item.layer_id.clone(),
                floor: job.item.floor,
                scale: job.item.scale,
                left: job.item.left,
                top: job.item.top,
                coarse_matcher,
                pyramid_matcher,
                sparse_fine,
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
                std::cmp::Reverse(
                    (l.coarse_matcher.width().max(0) as u64)
                        * (l.coarse_matcher.height().max(0) as u64),
                )
            });
        }

        self.layers = loaded;
        self.spatial_grid = spatial_grid;
        self.tier_layers = tier_layers;
        Ok(true)
    }

    /// 零拷贝视图入口：执行提瓦特小地图定位。
    pub fn locate_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.locate_view_with_angle_prior(minimap, prev_game_pos, rank, None)
    }

    /// 零拷贝视图入口：附带可选视角角先验（度），在 `process2` 反混合前兜底低置信度错角。
    pub fn locate_view_with_angle_prior(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        crate::with_mat_view(minimap, |m| {
            self.locate_with_angle_prior(m, prev_game_pos, rank, angle_prior)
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

    pub(crate) fn locate_with_angle_prior(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
        angle_prior: Option<f32>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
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
                        if use_pyr { pyr_tpl.as_ref() } else { None },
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
                let fallback_results = scan_layers_parallel(
                    &self.layers,
                    &self.tier_layers[0],
                    4,
                    None,
                    &rough_tpl,
                )?;
                let mut fb_cands = Vec::with_capacity(fallback_results.len());
                let mut fb_idx = None;
                let mut fb_pos = (0.0f32, 0.0f32);
                let mut fb_score = f64::NEG_INFINITY;
                for (idx, pos, score) in fallback_results {
                    if score.is_finite() {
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

    #[test]
    fn locates_real_world_minimap_captures_with_surface_and_city_layers() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("mapback_info.json").exists() {
            return;
        }
        let failed_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join("log")
            .join("failed");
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
        let compressed_mb = localizer.sparse_arena_bytes() as f64 / (1024.0 * 1024.0);
        let coarse_mb = localizer.coarse_bytes() as f64 / (1024.0 * 1024.0);
        let raw_half_mb: f64 = localizer
            .layers
            .iter()
            .map(|l| l.sparse_fine.uncompressed_bytes())
            .sum::<usize>() as f64
            / (1024.0 * 1024.0);
        println!(
            "AllLayers loaded {count} layers in {load_ms:.1}ms (coarse={coarse_mb:.2} MiB, 0.5x sparse arena={compressed_mb:.2} MiB, total={:.2} MiB, raw_half={raw_half_mb:.2} MiB)",
            coarse_mb + compressed_mb
        );
        assert!(
            count > 100,
            "expected > 100 layers with AllLayers, got {count}"
        );

        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join("log")
            .join("failed")
            .join("20261125-102148_054-bigmap_sift_fail-3.png");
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
        assert_eq!(localizer.layers[0].gray_size, (gw, gh));
        assert_eq!(localizer.layers[0].sparse_fine.width, gw / 2);
        assert_eq!(localizer.layers[0].sparse_fine.height, gh / 2);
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
}
