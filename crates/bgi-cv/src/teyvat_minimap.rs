use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(test)]
use std::time::Instant;

use opencv::core::{self, Mat, MatTraitConst, MatTraitConstManual, Rect, Size};
use opencv::imgcodecs::{IMREAD_COLOR, IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_NEAREST, TM_SQDIFF};
#[cfg(test)]
use opencv::imgproc::INTER_CUBIC;
use serde::Deserialize;

use crate::CvError;
use crate::matchers::{FastSqDiffMatcher, TemplateMatchNormalizer, match_template_subpix};
use crate::orientation::MiniMapPreprocessor;
use crate::sparse_tile::{SparseTileGrayMap, TileCache};

const ROUGH_SIZE: i32 = 52;
const EXACT_SIZE: i32 = 130;
const ROUGH_ZOOM: f32 = 5.0;
const EXACT_ZOOM: f32 = 2.0;
const ROUGH_SEARCH_RADIUS: f32 = 50.0;
const EXACT_SEARCH_RADIUS: i32 = 10;
const EXACT_TRACK_RADIUS: i32 = 5;
const SPATIAL_CELL_SIZE: f32 = 1024.0;
const CONFIDENCE_THRESHOLDS: [f64; 3] = [0.99, 0.97, 0.95];

type ScoredWorldPosition = ((f32, f32), f64);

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
    coarse_matcher: FastSqDiffMatcher,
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
        masked: &[Mat],
        mask_f: &Mat,
    ) -> Result<((f32, f32), f64), CvError> {
        let (loc, val) = self.coarse_matcher.match_global(masked, mask_f)?;
        Ok((
            self.map_to_world(loc.x as f32, loc.y as f32, ROUGH_ZOOM, ROUGH_SIZE),
            val,
        ))
    }

    fn rough_match_local(
        &self,
        masked: &[Mat],
        mask_f: &Mat,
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
        let (loc, val) = self.coarse_matcher.match_roi(masked, mask_f, roi, None)?;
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

    #[allow(clippy::too_many_arguments)]
    fn exact_match(
        &self,
        layer_idx: usize,
        cache: &mut TileCache,
        roi_buf: &mut Mat,
        mini_exact: &Mat,
        mask_exact: &Mat,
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
        let (loc, val) = match_template_subpix(roi_buf, mini_exact, TM_SQDIFF, Some(mask_exact))?;
        Ok(Some((
            self.map_to_world(
                (roi.x as f32) + loc.x,
                (roi.y as f32) + loc.y,
                EXACT_ZOOM,
                EXACT_SIZE,
            ),
            val,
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
            tile_cache: TileCache::default(),
            exact_roi_buf: Mat::default(),
        })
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
        mini_exact: &Mat,
        mask_exact: &Mat,
        rough_world: (f32, f32),
        search_radius: i32,
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        self.layers[layer_idx].exact_match(
            layer_idx,
            &mut self.tile_cache,
            &mut self.exact_roi_buf,
            mini_exact,
            mask_exact,
            rough_world,
            search_radius,
        )
    }

    /// Returns `false` for solid black/white/loading frames or white/dark teleport fade-in frames
    /// whose minimap lacks reliable terrain contrast.
    ///
    /// 经真实 `failed.7z` (29 张 `minimap_jump`) 标定：
    /// - 18/18 白屏淡出过渡帧圆内灰度 `p5 = 143..228`（正常亮地形如纳塔 `p5 <= 86`）→ 拦 `p5 > 120`
    /// - 5/5 暗屏淡入过渡帧圆内 `p90 = 49..88 && std = 4.9..16.9`（正常暗地形 `p90 >= 97`）→ 拦 `p90 < 92 && std < 18.0`
    pub fn has_terrain_contrast(minimap_bgr: &Mat) -> bool {
        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        if let Err(e) = core::mean_std_dev(minimap_bgr, &mut mean, &mut stddev, &core::no_array()) {
            tracing::debug!(target: "bgi::vision", error = %e, "has_terrain_contrast mean_std_dev failed");
            return true;
        }
        if stddev[0].max(stddev[1]).max(stddev[2]) < 4.0 {
            return false;
        }
        let w = minimap_bgr.cols();
        let h = minimap_bgr.rows();
        if w < 64 || h < 64 || minimap_bgr.channels() != 3 {
            return true;
        }
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let r = w.min(h) as f32 * 0.425; // 212px -> r ≈ 90px
        let r_sq = r * r;
        let mut hist = [0u32; 256];
        let mut count = 0u64;
        let mut sum = 0u64;
        let mut sum_sq = 0u64;
        for y in 0..h {
            let dy = y as f32 - cy;
            let dy_sq = dy * dy;
            if dy_sq > r_sq {
                continue;
            }
            let row = match minimap_bgr.at_row::<core::Vec3b>(y) {
                Ok(row) => row,
                Err(e) => {
                    tracing::debug!(target: "bgi::vision", y, error = %e, "has_terrain_contrast at_row failed");
                    return true;
                }
            };
            for (x, px) in row.iter().enumerate() {
                let dx = x as f32 - cx;
                if dx * dx + dy_sq <= r_sq {
                    // ITU-R BT.601 近似灰度: (29*B + 150*G + 77*R) >> 8
                    let luma = ((29u32 * px[0] as u32 + 150u32 * px[1] as u32 + 77u32 * px[2] as u32) >> 8) as usize;
                    hist[luma] += 1;
                    count += 1;
                    sum += luma as u64;
                    sum_sq += (luma as u64) * (luma as u64);
                }
            }
        }
        if count < 256 {
            return true;
        }
        let p5_target = count / 20;
        let p90_target = (count * 9) / 10;
        let mut acc = 0u64;
        let mut p5 = 0usize;
        let mut p90 = 255usize;
        let mut got_p5 = false;
        for (val, &c) in hist.iter().enumerate() {
            acc += c as u64;
            if !got_p5 && acc >= p5_target {
                p5 = val;
                got_p5 = true;
            }
            if acc >= p90_target {
                p90 = val;
                break;
            }
        }
        if p5 > 120 {
            return false;
        }
        let mean_g = sum as f64 / count as f64;
        let var_g = (sum_sq as f64 / count as f64 - mean_g * mean_g).max(0.0);
        let std_g = var_g.sqrt();
        if p90 < 92 && std_g < 18.0 {
            return false;
        }
        true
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
                FastSqDiffMatcher::new(&color_mat, Size::new(ROUGH_SIZE, ROUGH_SIZE))?;
            Ok(Some(TemplateMapLayer {
                layer_id: job.item.layer_id.clone(),
                floor: job.item.floor,
                scale: job.item.scale,
                left: job.item.left,
                top: job.item.top,
                coarse_matcher,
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

        self.layers = loaded;
        self.spatial_grid = spatial_grid;
        self.tier_layers = tier_layers;
        Ok(true)
    }

    pub fn locate(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
        rank: usize,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.ensure_loaded()?;
        // Fast reject completely flat frames (black/white loading screens) before mask extraction.
        let mut raw_mean = core::Scalar::default();
        let mut raw_stddev = core::Scalar::default();
        core::mean_std_dev(minimap_bgr, &mut raw_mean, &mut raw_stddev, &core::no_array())?;
        if raw_stddev[0].max(raw_stddev[1]).max(raw_stddev[2]) < 1.0 {
            return Ok(None);
        }
        let (mini_bgr, mask, cam_angle, cam_conf) =
            self.preprocessor.get_minimap_and_mask(minimap_bgr)?;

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
        let mut mask_rough = Mat::default();
        imgproc::resize(
            &mini_bgr,
            &mut mini_rough,
            Size::new(ROUGH_SIZE, ROUGH_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::resize(
            &mask,
            &mut mask_rough,
            Size::new(ROUGH_SIZE, ROUGH_SIZE),
            0.0,
            0.0,
            INTER_NEAREST,
        )?;
        let (masked_roughs, mask_rough_f) =
            FastSqDiffMatcher::pre_process(&mini_rough, &mask_rough)?;
        let tpl_sum_sq = FastSqDiffMatcher::get_tpl_sum_sq(&masked_roughs, None)?;
        let mut norm_rough = TemplateMatchNormalizer::from_templates(
            &masked_roughs,
            Some(&mask_rough),
            TM_SQDIFF,
            None,
        )?;

        let mut best_layer_idx = None;
        let mut best_pos = (0.0f32, 0.0f32);
        let mut conf = 0.0f64;
        // Track top rough candidates so overlapping underground/surface layers don't fail
        // exact_match solely because a coarser 52x52 overlapping layer scored slightly higher.
        let rough_base = norm_rough.clone();
        let mut candidates: Vec<(usize, (f32, f32), f64)> = Vec::new();
        let mut record_candidate = |idx: usize, pos: (f32, f32), raw_val: f64| {
            let mut probe = rough_base.clone();
            if probe.update(raw_val + tpl_sum_sq) {
                let c = probe.confidence();
                candidates.push((idx, pos, c));
            }
        };
        let threshold = CONFIDENCE_THRESHOLDS[rank.min(CONFIDENCE_THRESHOLDS.len() - 1)];
        let mut exact_tpl: Option<(Mat, Mat, TemplateMatchNormalizer)> = None;
        let build_exact_tpl = || -> Result<(Mat, Mat, TemplateMatchNormalizer), CvError> {
            let mut mini_gray = Mat::default();
            imgproc::cvt_color(
                &mini_bgr,
                &mut mini_gray,
                imgproc::COLOR_BGR2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            let mut me = Mat::default();
            let mut mk = Mat::default();
            imgproc::resize(
                &mini_gray,
                &mut me,
                Size::new(EXACT_SIZE, EXACT_SIZE),
                0.0,
                0.0,
                INTER_AREA,
            )?;
            imgproc::resize(
                &mask,
                &mut mk,
                Size::new(EXACT_SIZE, EXACT_SIZE),
                0.0,
                0.0,
                INTER_NEAREST,
            )?;
            let ne = TemplateMatchNormalizer::from_template(&me, Some(&mk), TM_SQDIFF)?;
            Ok((me, mk, ne))
        };
        let mut best_exact: Option<(usize, (f32, f32), f64)> = None;

        match prev_game_pos {
            Some(prev) => {
                if let Some(prev_idx) = self.prev_layer_idx
                    && let Some(layer) = self.layers.get(prev_idx)
                    && let Some((pos, val)) =
                        layer.rough_match_local(&masked_roughs, &mask_rough_f, prev)?
                {
                    record_candidate(prev_idx, pos, val);
                    if norm_rough.update(val + tpl_sum_sq) {
                        best_layer_idx = Some(prev_idx);
                        best_pos = pos;
                        conf = norm_rough.confidence();
                    }

                    // Tracking-state fast path: if previous layer already clears the rough
                    // threshold (0.95), immediately try a tighter exact match (radius 10).
                    if best_layer_idx == Some(prev_idx) && conf >= CONFIDENCE_THRESHOLDS[2] {
                        let (mini_exact, mask_exact, norm_exact) = match &exact_tpl {
                            Some(t) => t,
                            None => exact_tpl.insert(build_exact_tpl()?),
                        };
                        if let Some((exact_pos, exact_val)) = self.run_exact_match_for_layer(
                            prev_idx,
                            mini_exact,
                            mask_exact,
                            best_pos,
                            EXACT_TRACK_RADIUS,
                        )? {
                            let mut exact_probe = norm_exact.clone();
                            if exact_probe.update(exact_val) {
                                let c = exact_probe.confidence();
                                if c >= CONFIDENCE_THRESHOLDS[0] && c <= 1.0 {
                                    best_exact = Some((prev_idx, exact_pos, c));
                                }
                            }
                        }
                    }
                }

                if best_exact.is_none() && conf < CONFIDENCE_THRESHOLDS[0] {
                    let nearby = self.overlapping_layers(prev, ROUGH_SEARCH_RADIUS);
                    for idx in nearby {
                        if Some(idx) == self.prev_layer_idx {
                            continue;
                        }
                        if let Some((pos, val)) =
                            self.layers[idx].rough_match_local(&masked_roughs, &mask_rough_f, prev)?
                        {
                            record_candidate(idx, pos, val);
                            if norm_rough.update(val + tpl_sum_sq) {
                                best_layer_idx = Some(idx);
                                best_pos = pos;
                                conf = norm_rough.confidence();
                            }
                        }
                    }
                }
            }
            None => {
                // Tiered global scan using pre-partitioned tier lists:
                // MapBack_* (main surface) -> other surface -> LayeredMap_*.
                // Only stop early after exact_match confirms >= CONFIDENCE_THRESHOLDS[0] so a
                // false 52x52 rough hit on a surface layer can never drop recall for underground layers.
                let mut tested_exact: Option<(usize, (f32, f32))> = None;
                for tier in 0usize..3 {
                    let tier_len = self.tier_layers[tier].len();
                    for ti in 0..tier_len {
                        let idx = self.tier_layers[tier][ti];
                        let (pos, val) =
                            self.layers[idx].rough_match_global(&masked_roughs, &mask_rough_f)?;
                        record_candidate(idx, pos, val);
                        if norm_rough.update(val + tpl_sum_sq) {
                            best_layer_idx = Some(idx);
                            best_pos = pos;
                        }
                    }
                    conf = norm_rough.confidence();
                    if tier < 2
                        && let Some(top_idx) = best_layer_idx
                        && conf >= CONFIDENCE_THRESHOLDS[0]
                        && tested_exact != Some((top_idx, best_pos))
                    {
                        tested_exact = Some((top_idx, best_pos));
                        let (mini_exact, mask_exact, norm_exact) = match &exact_tpl {
                            Some(t) => t,
                            None => exact_tpl.insert(build_exact_tpl()?),
                        };
                        if let Some((exact_pos, exact_val)) = self.run_exact_match_for_layer(
                            top_idx,
                            mini_exact,
                            mask_exact,
                            best_pos,
                            EXACT_SEARCH_RADIUS,
                        )? {
                            let mut exact_probe = norm_exact.clone();
                            if exact_probe.update(exact_val) {
                                let c = exact_probe.confidence();
                                if c >= CONFIDENCE_THRESHOLDS[0] && c <= 1.0 {
                                    best_exact = Some((top_idx, exact_pos, c));
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        if best_exact.is_none() {
            if best_layer_idx.is_none() || conf < CONFIDENCE_THRESHOLDS[2] {
                return Ok(None);
            }

            // Order unique layer candidates by rough confidence descending, keeping up to top 3.
            candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
            let mut tried_layers = Vec::with_capacity(3);
            let mut ordered_candidates = Vec::with_capacity(3);
            if let Some(idx) = best_layer_idx {
                tried_layers.push(idx);
                ordered_candidates.push((idx, best_pos));
            }
            for (idx, pos, c) in candidates {
                if ordered_candidates.len() >= 3 {
                    break;
                }
                if c >= CONFIDENCE_THRESHOLDS[2] && !tried_layers.contains(&idx) {
                    tried_layers.push(idx);
                    ordered_candidates.push((idx, pos));
                }
            }

            // Defer exact template construction until rough matching passes threshold.
            let (mini_exact, mask_exact, norm_exact) = match &exact_tpl {
                Some(t) => t,
                None => exact_tpl.insert(build_exact_tpl()?),
            };

            for (i, &(layer_idx, rough_pos)) in ordered_candidates.iter().enumerate() {
                if let Some((exact_pos, exact_val)) = self.run_exact_match_for_layer(
                    layer_idx,
                    mini_exact,
                    mask_exact,
                    rough_pos,
                    EXACT_SEARCH_RADIUS,
                )? {
                    let mut exact_probe = norm_exact.clone();
                    if exact_probe.update(exact_val) {
                        let c = exact_probe.confidence();
                        if c >= threshold && c <= 1.0 && best_exact.is_none_or(|(_, _, bc)| c > bc) {
                            best_exact = Some((layer_idx, exact_pos, c));
                            if i == 0 && c >= CONFIDENCE_THRESHOLDS[0] {
                                break;
                            }
                        }
                    }
                }
            }
        }

        let Some((layer_idx, exact_pos, final_conf)) = best_exact else {
            return Ok(None);
        };
        let layer = &self.layers[layer_idx];

        self.prev_layer_idx = Some(layer_idx);
        Ok(Some(MiniMapMatchOutput {
            game_x: exact_pos.0,
            game_y: exact_pos.1,
            confidence: final_conf,
            floor: layer.floor,
            camera_angle: cam_angle,
            camera_confidence: cam_conf,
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
        let raw_half_mb: f64 = localizer
            .layers
            .iter()
            .map(|l| l.sparse_fine.uncompressed_bytes())
            .sum::<usize>() as f64
            / (1024.0 * 1024.0);
        println!(
            "AllLayers loaded {count} layers in {load_ms:.1}ms (0.5x sparse arena={compressed_mb:.2} MiB, raw_half={raw_half_mb:.2} MiB)"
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

        let out = localizer
            .run_exact_match_for_layer(0, &mini_exact, &mask_exact, rough_world, EXACT_SEARCH_RADIUS)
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
}
