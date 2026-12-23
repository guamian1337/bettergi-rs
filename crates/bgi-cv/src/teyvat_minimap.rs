use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
#[cfg(test)]
use std::time::Instant;

use opencv::core::{self, Mat, MatTraitConst, Rect, Size};
use opencv::imgcodecs::{IMREAD_COLOR, IMREAD_GRAYSCALE, imdecode, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_CUBIC, INTER_NEAREST, TM_SQDIFF};
use serde::Deserialize;

use crate::CvError;
use crate::matchers::{FastSqDiffMatcher, TemplateMatchNormalizer, match_template_subpix};
use crate::orientation::MiniMapPreprocessor;
use crate::sparse_tile::{SparseTileGrayMap, TileCache};

const ROUGH_SIZE: i32 = 52;
const EXACT_SIZE: i32 = 260;
const ROUGH_ZOOM: f32 = 5.0;
const EXACT_ZOOM: f32 = 1.0;
const ROUGH_SEARCH_RADIUS: f32 = 50.0;
const EXACT_SEARCH_RADIUS: i32 = 20;
const EXACT_TRACK_RADIUS: i32 = 10;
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
    name: String,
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
    pub name: String,
    pub left: f32,
    pub top: f32,
    coarse_matcher: FastSqDiffMatcher,
    /// `LazyLru` 模式下保留的压缩字节（从内存解码，不依赖 page cache）；
    /// `Resident` / `SparseTile` 模式解码完成后即释放（None）。
    gray_bytes: Option<Arc<Vec<u8>>>,
    /// `SparseTile` 模式下压缩后的 256×256 稀疏灰度瓦片地图。
    sparse_fine: Option<SparseTileGrayMap>,
    /// 精匹配 ROI 边界裁剪所需的灰度图尺寸，解码前即可用。
    #[cfg_attr(not(test), allow(dead_code))]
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

    fn exact_match(
        &self,
        gray: &Mat,
        mini_exact: &Mat,
        mask_exact: &Mat,
        rough_world: (f32, f32),
        search_radius: i32,
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        let (ex, ey) = self.world_to_map(rough_world.0, rough_world.1, EXACT_ZOOM);
        let desired = Self::search_rect(ex, ey, search_radius, EXACT_SIZE);
        let bounds = Rect::new(0, 0, gray.cols(), gray.rows());
        let roi = desired & bounds;
        if roi.width < EXACT_SIZE || roi.height < EXACT_SIZE {
            return Ok(None);
        }
        let big_roi = Mat::roi(gray, roi)?;
        let (loc, val) = match_template_subpix(&big_roi, mini_exact, TM_SQDIFF, Some(mask_exact))?;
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

    #[allow(clippy::too_many_arguments)]
    fn exact_match_sparse(
        &self,
        layer_idx: usize,
        cache: &mut TileCache,
        roi_buf: &mut Mat,
        mini_exact: &Mat,
        mask_exact: &Mat,
        rough_world: (f32, f32),
        search_radius: i32,
    ) -> Result<Option<ScoredWorldPosition>, CvError> {
        let sparse = self.sparse_fine.as_ref().ok_or_else(|| {
            CvError::InvalidImage(format!("层 {} 缺少 sparse_fine 瓦片数据", self.layer_id))
        })?;
        let (ex, ey) = self.world_to_map(rough_world.0, rough_world.1, EXACT_ZOOM);
        let desired = Self::search_rect(ex, ey, search_radius, EXACT_SIZE);
        let bounds = Rect::new(0, 0, sparse.width, sparse.height);
        let roi = desired & bounds;
        if roi.width < EXACT_SIZE || roi.height < EXACT_SIZE {
            return Ok(None);
        }
        sparse.extract_roi_into(layer_idx, roi, roi_buf, cache)?;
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

/// 精匹配灰度图（`fine_gray`）的驻留策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FineGrayMode {
    /// 原版行为：启动时全部解码并常驻（288 层约 497 MB）。
    Resident,
    /// 优化模式：压缩字节驻内存（全部约 51 MB），精匹配候选按需解码 + LRU(3)。
    LazyLru,
    /// 稀疏瓦片模式：256×256 稀疏 LZ4 块驻内存，精匹配仅解压相交瓦片（≤ 300×300 ROI）。
    SparseTile,
}

impl FineGrayMode {
    /// 解析配置字符串："resident"|"full" → 原版，"sparse"|"tiled"|"compact" → 稀疏瓦片，其余 → LazyLru。
    pub fn parse(value: &str) -> Self {
        if value.eq_ignore_ascii_case("resident") || value.eq_ignore_ascii_case("full") {
            Self::Resident
        } else if value.eq_ignore_ascii_case("sparse")
            || value.eq_ignore_ascii_case("tiled")
            || value.eq_ignore_ascii_case("compact")
        {
            Self::SparseTile
        } else {
            Self::LazyLru
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resident => "resident",
            Self::LazyLru => "lazy",
            Self::SparseTile => "sparse",
        }
    }
}

/// 懒加载模式下解码灰度图的 LRU 容量（每帧精匹配候选 ≤3 且必含上一层）。
const FINE_GRAY_LRU_CAP: usize = 3;

/// 从内存压缩字节解码灰度图。输入用零拷贝视图包装（`imdecode` 同步读取，
/// 调用期间 `bytes` 必须有效——同步路径由借用保证，线程路径由 `Arc` 克隆保证），
/// 省掉一次最大 52 MB 的中间拷贝。
fn decode_gray(bytes: &[u8]) -> Result<Mat, CvError> {
    if bytes.is_empty() {
        return Err(CvError::InvalidImage("灰度图字节为空".to_string()));
    }
    let src = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            1,
            bytes.len() as i32,
            core::CV_8U,
            bytes.as_ptr() as *mut std::ffi::c_void,
            bytes.len(),
        )?
    };
    let mat = imdecode(&src, IMREAD_GRAYSCALE)?;
    if mat.empty() {
        return Err(CvError::InvalidImage("灰度图解码失败".to_string()));
    }
    Ok(mat)
}

/// 从字节头读取图像尺寸（PNG IHDR / WebP VP8、VP8L、VP8X），
/// 不做完整解码——懒加载模式下精匹配的 ROI 边界裁剪需要它在解码前就可用。
fn image_dims_from_bytes(b: &[u8]) -> Option<(i32, i32)> {
    if b.len() >= 24 && b.starts_with(b"\x89PNG\r\n\x1a\n") && &b[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]) as i32;
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]) as i32;
        return (w > 0 && h > 0).then_some((w, h));
    }
    if b.len() >= 30 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        return match &b[12..16] {
            b"VP8X" => {
                let w = u32::from(b[24]) | (u32::from(b[25]) << 8) | (u32::from(b[26]) << 16);
                let h = u32::from(b[27]) | (u32::from(b[28]) << 8) | (u32::from(b[29]) << 16);
                Some((w as i32 + 1, h as i32 + 1))
            }
            b"VP8 " => {
                if &b[23..26] != b"\x9d\x01\x2a" {
                    return None;
                }
                let w = u16::from_le_bytes([b[26], b[27]]) & 0x3fff;
                let h = u16::from_le_bytes([b[28], b[29]]) & 0x3fff;
                (w > 0 && h > 0).then_some((w as i32, h as i32))
            }
            b"VP8L" => {
                if b[20] != 0x2f {
                    return None;
                }
                let v = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
                Some(((v & 0x3fff) as i32 + 1, ((v >> 14) & 0x3fff) as i32 + 1))
            }
            _ => None,
        };
    }
    None
}

/// Template-match Teyvat minimap localizer.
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
    fine_gray_mode: FineGrayMode,
    /// 已解码灰度图缓存：(层索引, Mat)。队首 = 最近使用。
    /// `Resident` 模式下预填全部层且不逐出；`LazyLru` 模式容量为 [`FINE_GRAY_LRU_CAP`]。
    fine_cache: VecDeque<(usize, Mat)>,
    fine_gray_cap: usize,
    /// `SparseTile` 模式下的 16 瓦片 LRU 缓存。
    tile_cache: TileCache,
    /// `SparseTile` 模式精匹配复用的 ≤ 300×300 ROI 缓冲区。
    exact_roi_buf: Mat,
    #[cfg(test)]
    fine_decode_count: usize,
}

impl TeyvatMiniMapLocalizer {
    pub fn new(
        map_dir: impl AsRef<Path>,
        load_scope: LayerLoadScope,
    ) -> Result<Self, CvError> {
        Self::new_with_mode(map_dir, load_scope, FineGrayMode::Resident)
    }

    pub fn new_with_mode(
        map_dir: impl AsRef<Path>,
        load_scope: LayerLoadScope,
        fine_gray_mode: FineGrayMode,
    ) -> Result<Self, CvError> {
        Ok(Self {
            map_dir: map_dir.as_ref().to_path_buf(),
            load_scope,
            preprocessor: MiniMapPreprocessor::new()?,
            layers: Vec::new(),
            spatial_grid: HashMap::new(),
            tier_layers: [Vec::new(), Vec::new(), Vec::new()],
            prev_layer_idx: None,
            fine_gray_mode,
            fine_cache: VecDeque::new(),
            fine_gray_cap: 0,
            tile_cache: TileCache::default(),
            exact_roi_buf: Mat::default(),
            #[cfg(test)]
            fine_decode_count: 0,
        })
    }

    pub fn loaded_layer_count(&self) -> usize {
        self.layers.len()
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
        if self.fine_gray_mode == FineGrayMode::SparseTile {
            self.layers[layer_idx].exact_match_sparse(
                layer_idx,
                &mut self.tile_cache,
                &mut self.exact_roi_buf,
                mini_exact,
                mask_exact,
                rough_world,
                search_radius,
            )
        } else {
            let slot = self.fine_gray_slot(layer_idx)?;
            let gray = &self.fine_cache[slot].1;
            self.layers[layer_idx].exact_match(
                gray,
                mini_exact,
                mask_exact,
                rough_world,
                search_radius,
            )
        }
    }

    /// Returns `false` for solid black/white/loading frames whose minimap lacks terrain contrast.
    pub fn has_terrain_contrast(minimap_bgr: &Mat) -> bool {
        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        if core::mean_std_dev(minimap_bgr, &mut mean, &mut stddev, &core::no_array()).is_err() {
            return true;
        }
        stddev[0].max(stddev[1]).max(stddev[2]) >= 4.0
    }

    /// 确保指定层的精匹配灰度图已解码，返回其在 [`Self::fine_cache`] 中的槽位。
    /// 命中时移到队首（LRU）；未命中时从内存压缩字节解码。
    fn fine_gray_slot(&mut self, idx: usize) -> Result<usize, CvError> {
        if let Some(pos) = self.fine_cache.iter().position(|(i, _)| *i == idx) {
            if self.fine_gray_mode == FineGrayMode::LazyLru && pos > 0 {
                // LazyLru 模式下命中即移至队首以维护真正的 LRU 顺序；Resident 模式全量驻留无需重排。
                let hit = self.fine_cache.remove(pos).unwrap();
                self.fine_cache.push_front(hit);
                return Ok(0);
            }
            return Ok(pos);
        }
        let layer = &self.layers[idx];
        let bytes = layer.gray_bytes.as_ref().ok_or_else(|| {
            CvError::InvalidImage(format!(
                "层 {} 的灰度图字节缺失（Resident 模式应已预填缓存）",
                layer.layer_id
            ))
        })?;
        let mat = decode_gray(bytes)?;
        #[cfg(test)]
        {
            self.fine_decode_count += 1;
        }
        self.fine_cache.push_front((idx, mat));
        if self.fine_cache.len() > self.fine_gray_cap {
            self.fine_cache.pop_back();
        }
        Ok(0)
    }

    /// 将未命中的候选灰度图**并行**解码后装入缓存（阻塞至全部完成）。
    /// 最坏 3 张串行 ~280ms → 并行受最大单张限制 ~200ms；行为不变，
    /// 精匹配阶段看到的是与逐个同步解码完全相同的结果。
    fn decode_fine_parallel(&mut self, idxs: &[usize]) {
        let misses: Vec<usize> = idxs
            .iter()
            .copied()
            .filter(|idx| !self.fine_cache.iter().any(|(i, _)| i == idx))
            .collect();
        if misses.is_empty() {
            return;
        }
        if misses.len() == 1 {
            let idx = misses[0];
            if let Some(bytes) = self.layers.get(idx).and_then(|l| l.gray_bytes.as_ref())
                && let Ok(mat) = decode_gray(bytes)
            {
                #[cfg(test)]
                {
                    self.fine_decode_count += 1;
                }
                self.fine_cache.push_front((idx, mat));
                if self.fine_cache.len() > self.fine_gray_cap {
                    self.fine_cache.pop_back();
                }
            }
            return;
        }
        let (tx, rx) = mpsc::channel::<(usize, Result<Mat, CvError>)>();
        let mut spawned = 0usize;
        for &idx in &misses {
            let Some(layer) = self.layers.get(idx) else {
                continue;
            };
            let Some(bytes) = layer.gray_bytes.clone() else {
                continue;
            };
            let tx = tx.clone();
            let lid = layer.layer_id.clone();
            spawned += 1;
            std::thread::spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode_gray(&bytes)))
                        .unwrap_or_else(|_| {
                            Err(CvError::InvalidImage(format!(
                                "层 {lid} 灰度图解码线程崩溃"
                            )))
                        });
                let _ = tx.send((idx, result));
            });
        }
        drop(tx); // 全部线程异常退出时 recv 能及时返回 Err，避免卡死
        let mut received = 0usize;
        while received < spawned {
            match rx.recv() {
                Ok((idx, result)) => {
                    received += 1;
                    let Ok(mat) = result else {
                        continue; // 解码失败：留给精匹配阶段的同步路径原样报错
                    };
                    if !self.fine_cache.iter().any(|(i, _)| *i == idx) {
                        #[cfg(test)]
                        {
                            self.fine_decode_count += 1;
                        }
                        self.fine_cache.push_front((idx, mat));
                        if self.fine_cache.len() > self.fine_gray_cap {
                            self.fine_cache.pop_back();
                        }
                    }
                }
                Err(_) => break,
            }
        }
    }

    /// 当前已解码灰度图数量（诊断用）。
    pub fn fine_cache_len(&self) -> usize {
        self.fine_cache.len()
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
        self.fine_cache.clear();
        self.fine_gray_cap = 0;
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
        for json_path in manifests {
            let text = fs::read_to_string(&json_path)?;
            let Ok(items) = serde_json::from_str::<Vec<LayerManifestItem>>(&text) else {
                continue;
            };
            for item in items {
                if cancel.load(Ordering::Relaxed) {
                    self.fine_cache.clear();
                    self.fine_gray_cap = 0;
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
                if !color_path.exists() {
                    continue;
                }
                if matches!(
                    self.fine_gray_mode,
                    FineGrayMode::Resident | FineGrayMode::SparseTile
                ) && !gray_path.exists()
                {
                    continue;
                }
                jobs.push(LayerLoadJob {
                    item,
                    color_path,
                    gray_path,
                });
            }
        }

        let fine_gray_mode = self.fine_gray_mode;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 6)
            .min(jobs.len().max(1));
        let next_idx = AtomicUsize::new(0);
        let worker_errors = std::sync::Mutex::new(None::<CvError>);
        let results: Vec<std::sync::Mutex<Option<(TemplateMapLayer, Option<Mat>)>>> =
            (0..jobs.len()).map(|_| std::sync::Mutex::new(None)).collect();

        let load_one = |job: &LayerLoadJob| -> Result<Option<(TemplateMapLayer, Option<Mat>)>, CvError> {
            let (lazy_bytes, lazy_size) = match fine_gray_mode {
                FineGrayMode::Resident | FineGrayMode::SparseTile => (None, None),
                FineGrayMode::LazyLru => {
                    let bytes = match fs::read(&job.gray_path) {
                        Ok(b) => b,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                        Err(e) => return Err(e.into()),
                    };
                    let size = image_dims_from_bytes(&bytes).ok_or_else(|| {
                        CvError::InvalidImage(format!("无法读取 gray 尺寸: {:?}", job.gray_path))
                    })?;
                    (Some(Arc::new(bytes)), Some(size))
                }
            };
            let color_mat = imread(&*job.color_path.to_string_lossy(), IMREAD_COLOR)?;
            if color_mat.empty() {
                return Ok(None);
            }
            let (gray_size, sparse_fine, resident_gray) = match fine_gray_mode {
                FineGrayMode::Resident => {
                    let gray_mat = imread(&*job.gray_path.to_string_lossy(), IMREAD_GRAYSCALE)?;
                    if gray_mat.empty() {
                        return Ok(None);
                    }
                    let size = (gray_mat.cols(), gray_mat.rows());
                    (size, None, Some(gray_mat))
                }
                FineGrayMode::SparseTile => {
                    let gray_mat = imread(&*job.gray_path.to_string_lossy(), IMREAD_GRAYSCALE)?;
                    if gray_mat.empty() {
                        return Ok(None);
                    }
                    let size = (gray_mat.cols(), gray_mat.rows());
                    let sparse = SparseTileGrayMap::from_gray_mat(&gray_mat, 0)?;
                    (size, Some(sparse), None)
                }
                FineGrayMode::LazyLru => (lazy_size.unwrap(), None, None),
            };
            let coarse_matcher =
                FastSqDiffMatcher::new(&color_mat, Size::new(ROUGH_SIZE, ROUGH_SIZE))?;
            Ok(Some((
                TemplateMapLayer {
                    layer_id: job.item.layer_id.clone(),
                    floor: job.item.floor,
                    scale: job.item.scale,
                    name: job.item.name.clone(),
                    left: job.item.left,
                    top: job.item.top,
                    coarse_matcher,
                    gray_bytes: lazy_bytes,
                    sparse_fine,
                    gray_size,
                },
                resident_gray,
            )))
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
            self.fine_cache.clear();
            self.fine_gray_cap = 0;
            self.tile_cache.clear();
            self.spatial_grid.clear();
            self.tier_layers = [Vec::new(), Vec::new(), Vec::new()];
            return Ok(false);
        }
        if let Some(err) = worker_errors.into_inner().unwrap() {
            return Err(err);
        }

        for slot in results {
            if let Some((layer, resident_gray)) = slot.into_inner().unwrap() {
                if let Some(gray_mat) = resident_gray {
                    self.fine_cache.push_back((loaded.len(), gray_mat));
                }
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
        self.fine_gray_cap = match self.fine_gray_mode {
            FineGrayMode::Resident => self.layers.len().max(1),
            FineGrayMode::LazyLru => FINE_GRAY_LRU_CAP,
            FineGrayMode::SparseTile => 0,
        };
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
                INTER_CUBIC,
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

            let mut remaining_decoded = false;
            for (i, &(layer_idx, rough_pos)) in ordered_candidates.iter().enumerate() {
                if i == 1 && !remaining_decoded && self.fine_gray_mode == FineGrayMode::LazyLru {
                    // Only decode remaining candidates when candidate #0 didn't already hit >= 0.99.
                    let rest_idxs: Vec<usize> =
                        ordered_candidates[1..].iter().map(|(idx, _)| *idx).collect();
                    self.decode_fine_parallel(&rest_idxs);
                    remaining_decoded = true;
                }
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
        let samples = [
            (
                r"d:\bgiprro\bettergi-rs\target\release\log\failed\20261125-102225_221-bigmap_sift_fail-4.png",
                9685.8f32,
                -1621.2f32,
            ),
            (
                r"d:\bgiprro\bettergi-rs\target\release\log\failed\20261125-102148_054-bigmap_sift_fail-3.png",
                4645.5f32,
                3467.9f32,
            ),
        ];
        let mut localizer =
            TeyvatMiniMapLocalizer::new(dir, LayerLoadScope::SurfaceOnly).unwrap();
        for (path, ex, ey) in samples {
            if !Path::new(path).exists() {
                continue;
            }
            let full = imread(path, opencv::imgcodecs::IMREAD_COLOR).unwrap();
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
        println!("AllLayers loaded {count} layers in {load_ms:.1}ms");
        assert!(
            count > 100,
            "expected > 100 layers with AllLayers, got {count}"
        );

        let sample = Path::new(
            r"d:\bgiprro\bettergi-rs\target\release\log\failed\20261125-102148_054-bigmap_sift_fail-3.png",
        );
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

    /// 懒加载模式必须与原版逐位一致：同一张真实截图，两种模式给出相同坐标与置信度。
    #[test]
    fn lazy_fine_gray_matches_resident_mode_exactly() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("layer_map_info.json").exists() {
            return;
        }
        let sample = Path::new(
            r"d:\bgiprro\bettergi-rs\target\release\log\failed\20261125-102148_054-bigmap_sift_fail-3.png",
        );
        if !sample.exists() {
            return;
        }
        let full = imread(&*sample.to_string_lossy(), IMREAD_COLOR).unwrap();
        let mm = crate::matchers::extract_minimap_bgr(&full).unwrap();

        let mut resident = TeyvatMiniMapLocalizer::new_with_mode(
            dir,
            LayerLoadScope::AllLayers,
            FineGrayMode::Resident,
        )
        .unwrap();
        resident.ensure_loaded().unwrap();
        let out_resident = resident.locate(&mm, None, 2).unwrap().unwrap();

        let mut lazy = TeyvatMiniMapLocalizer::new_with_mode(
            dir,
            LayerLoadScope::AllLayers,
            FineGrayMode::LazyLru,
        )
        .unwrap();
        lazy.ensure_loaded().unwrap();
        assert!(
            lazy.fine_cache_len() == 0,
            "lazy 模式加载后不应有任何已解码灰度图"
        );
        let out_lazy = lazy.locate(&mm, None, 2).unwrap().unwrap();

        assert_eq!(out_resident.floor, out_lazy.floor);
        assert!(
            (out_resident.game_x - out_lazy.game_x).abs() < 1e-6
                && (out_resident.game_y - out_lazy.game_y).abs() < 1e-6,
            "两种模式坐标不一致: resident=({}, {}) lazy=({}, {})",
            out_resident.game_x,
            out_resident.game_y,
            out_lazy.game_x,
            out_lazy.game_y
        );
        assert!(
            (out_resident.confidence - out_lazy.confidence).abs() < 1e-9,
            "置信度不一致: {} vs {}",
            out_resident.confidence,
            out_lazy.confidence
        );
    }

    /// 懒加载行为：缓存有界 / 同层第二次定位零解码。
    #[test]
    fn lazy_fine_gray_cache_bounds_and_no_redecode() {
        let owned_dir = teyvat_map_dir_for_tests();
        let dir = owned_dir.as_path();
        if !dir.join("layer_map_info.json").exists() {
            return;
        }
        let sample = Path::new(
            r"d:\bgiprro\bettergi-rs\target\release\log\failed\20261125-102148_054-bigmap_sift_fail-3.png",
        );
        if !sample.exists() {
            return;
        }
        let full = imread(&*sample.to_string_lossy(), IMREAD_COLOR).unwrap();
        let mm = crate::matchers::extract_minimap_bgr(&full).unwrap();

        let mut lazy = TeyvatMiniMapLocalizer::new_with_mode(
            dir,
            LayerLoadScope::AllLayers,
            FineGrayMode::LazyLru,
        )
        .unwrap();
        lazy.ensure_loaded().unwrap();
        let first = lazy.locate(&mm, None, 2).unwrap().unwrap();
        let decoded_after_first = lazy.fine_decode_count;
        assert!(
            (1..=FINE_GRAY_LRU_CAP).contains(&decoded_after_first),
            "首次定位解码次数 {} 超出候选上限",
            decoded_after_first
        );
        assert!(lazy.fine_cache_len() <= FINE_GRAY_LRU_CAP);

        let second = lazy
            .locate(&mm, Some((first.game_x, first.game_y)), 2)
            .unwrap();
        assert!(
            lazy.fine_decode_count == decoded_after_first,
            "同层重复定位不应重新解码: {} -> {}",
            decoded_after_first,
            lazy.fine_decode_count
        );
        if let Some(second) = second {
            assert_eq!(second.floor, first.floor);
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
        let mut surface = TeyvatMiniMapLocalizer::new_with_mode(
            &dir,
            LayerLoadScope::SurfaceOnly,
            FineGrayMode::LazyLru,
        )
        .unwrap();
        surface.ensure_loaded().unwrap();
        assert!(surface.has_layer("MapBack_06"), "missing MapBack_06 in SurfaceOnly");
        assert!(surface.has_layer("MapBack_07"), "missing MapBack_07 (Snezhnaya) in SurfaceOnly");
        assert!(surface.has_layer("City_560"), "missing Snezhnaya City_560 in SurfaceOnly");
        assert!(
            !surface.has_layer("LayeredMap_14_-1"),
            "underground LayeredMap_14_-1 should not be loaded in SurfaceOnly"
        );

        // 2. AllLayers 应同时加载地表、城市与地下分层（含至冬）。
        let mut all = TeyvatMiniMapLocalizer::new_with_mode(
            &dir,
            LayerLoadScope::AllLayers,
            FineGrayMode::LazyLru,
        )
        .unwrap();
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
        let (ex, ey) = mapback07.world_to_map(target_x, target_y, EXACT_ZOOM);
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
        // 真实 212x212 小地图经 MiniMapPreprocessor 中心裁切为 156x156（对应 260x260 精图），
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
    fn fine_gray_mode_parse_sparse_aliases() {
        assert_eq!(FineGrayMode::parse("sparse"), FineGrayMode::SparseTile);
        assert_eq!(FineGrayMode::parse("tiled"), FineGrayMode::SparseTile);
        assert_eq!(FineGrayMode::parse("compact"), FineGrayMode::SparseTile);
        assert_eq!(FineGrayMode::SparseTile.as_str(), "sparse");
        assert_eq!(FineGrayMode::parse("resident"), FineGrayMode::Resident);
        assert_eq!(FineGrayMode::parse("full"), FineGrayMode::Resident);
        assert_eq!(FineGrayMode::Resident.as_str(), "resident");
        assert_eq!(FineGrayMode::parse("lazy"), FineGrayMode::LazyLru);
        assert_eq!(FineGrayMode::LazyLru.as_str(), "lazy");
    }

    #[test]
    fn sparse_tile_mode_matches_resident_exact_match_on_synthetic_map() {
        use opencv::core::{CV_8UC1, MatTraitManual, Scalar};
        use opencv::imgcodecs::imwrite;

        // Build a synthetic 600x600 grayscale fine map (non-multiple of 256) and 120x120 color coarse map.
        let (gw, gh) = (600i32, 600i32);
        let mut gray = Mat::new_rows_cols_with_default(gh, gw, CV_8UC1, Scalar::all(0.0)).unwrap();
        {
            let data = gray.data_typed_mut::<u8>().unwrap();
            for y in 120..500 {
                for x in 120..500 {
                    let v = (((x * 13) ^ (y * 29)) + (x / 7) * 5 + (y / 11) * 3) & 0xff;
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
            "bgi_cv_sparse_test_{}",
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

        // Crop a 260x260 template crossing the 256px tile boundary.
        let tpl_roi = Rect::new(170, 175, EXACT_SIZE, EXACT_SIZE);
        let mini_exact = Mat::roi(&gray, tpl_roi).unwrap().try_clone().unwrap();
        let mask_exact =
            Mat::new_rows_cols_with_default(EXACT_SIZE, EXACT_SIZE, CV_8UC1, Scalar::all(255.0))
                .unwrap();
        let rough_world = (300.0 - (170.0 + 130.0) + 3.0, 300.0 - (175.0 + 130.0) - 2.0);

        let mut resident = TeyvatMiniMapLocalizer::new_with_mode(
            &dir,
            LayerLoadScope::SurfaceOnly,
            FineGrayMode::Resident,
        )
        .unwrap();
        resident.ensure_loaded().unwrap();

        let mut sparse = TeyvatMiniMapLocalizer::new_with_mode(
            &dir,
            LayerLoadScope::SurfaceOnly,
            FineGrayMode::SparseTile,
        )
        .unwrap();
        sparse.ensure_loaded().unwrap();
        assert_eq!(sparse.fine_cache_len(), 0);
        assert!(sparse.layers[0].sparse_fine.is_some());
        assert!(sparse.layers[0].gray_bytes.is_none());

        let res_out = resident
            .run_exact_match_for_layer(0, &mini_exact, &mask_exact, rough_world, EXACT_SEARCH_RADIUS)
            .unwrap()
            .expect("resident exact_match should succeed");
        let sp_out = sparse
            .run_exact_match_for_layer(0, &mini_exact, &mask_exact, rough_world, EXACT_SEARCH_RADIUS)
            .unwrap()
            .expect("sparse exact_match should succeed");

        assert!(
            (res_out.0.0 - sp_out.0.0).abs() < 1e-6 && (res_out.0.1 - sp_out.0.1).abs() < 1e-6,
            "coords mismatch: resident={:?} sparse={:?}",
            res_out.0,
            sp_out.0
        );
        assert!(
            (res_out.1 - sp_out.1).abs() < 1e-9,
            "score mismatch: resident={} sparse={}",
            res_out.1,
            sp_out.1
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
