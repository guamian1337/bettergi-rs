use std::fs;
use std::path::{Path, PathBuf};

use opencv::core::{self, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{Feature2DTrait, SIFT};
use opencv::imgproc::{self, INTER_NEAREST};
use opencv::prelude::{KeyPointTraitConst, MatTraitConstManual};

use crate::CvError;
use crate::orientation::MiniMapPreprocessor;
use crate::teyvat_minimap::MiniMapMatchOutput;
use super::coord::{
    TEYVAT_BLOCK_WIDTH_2048, TEYVAT_MAP_COLS, TEYVAT_MAP_ROWS, TEYVAT_MAP_UP_ROWS_15,
    TEYVAT_MAP_UP_ROWS_19, TeyvatCoordTransform,
};
use super::hivf::{
    DEFAULT_ANGLE_TOL_U8, HIvfIndex, SIFT_DIM, angle_deg_to_u8, match_ratio_brute_u7,
    quantize_f32_rows_to_u7, quantize_f32_rows_to_u7_into, quantize_u8_rows_to_u7,
};
use super::{
    detect_png_dimensions, fit_translation_scale_ransac, load_descriptors_png_u8,
    load_keypoints_with_response_and_angle_bin,
};

const GRID_THIN_CELL_PX: f32 = 64.0;
const GRID_THIN_CAP_PER_CELL: usize = 20;
const BLOCK_HIVF_THRESHOLD: usize = 1024;
/// Lowe's ratio `0.75` 的平方比值：`0.75^2 = 9 / 16`。
const RATIO_SQ_NUM: u64 = 9;
const RATIO_SQ_DEN: u64 = 16;

/// 将 OpenCV `SIFT::detect_and_compute` 输出的关键点与 `f32` 描述子转换为 `u7` 量化数组与方向角（复用缓冲）。
pub(super) fn extract_query_u7_and_angles_into(
    query_kps: &Vector<KeyPoint>,
    query_desc: &Mat,
    out_pts: &mut Vec<[f32; 2]>,
    out_angles: &mut Vec<u8>,
    out_u7: &mut Vec<[u8; SIFT_DIM]>,
    out_norms: &mut Vec<u32>,
) -> Result<(), CvError> {
    let desc_contig;
    let desc_mat = if query_desc.is_continuous() {
        query_desc
    } else {
        desc_contig = query_desc.try_clone()?;
        &desc_contig
    };
    let desc_f32 = desc_mat.data_typed::<f32>()?;
    quantize_f32_rows_to_u7_into(desc_f32, out_u7, out_norms);
    out_pts.clear();
    out_angles.clear();
    out_pts.reserve(query_kps.len());
    out_angles.reserve(query_kps.len());
    for kp in query_kps.iter() {
        let p = kp.pt();
        out_pts.push([p.x, p.y]);
        out_angles.push(angle_deg_to_u8(kp.angle()));
    }
    Ok(())
}

/// 将 OpenCV `SIFT::detect_and_compute` 输出的关键点与 `f32` 描述子转换为 `u7` 量化数组与方向角。
pub(super) fn extract_query_u7_and_angles(
    query_kps: &Vector<KeyPoint>,
    query_desc: &Mat,
    out_pts: &mut Vec<[f32; 2]>,
    out_angles: &mut Vec<u8>,
) -> Result<(Vec<[u8; SIFT_DIM]>, Vec<u32>), CvError> {
    let mut q_u7 = Vec::new();
    let mut q_norms = Vec::new();
    extract_query_u7_and_angles_into(
        query_kps,
        query_desc,
        out_pts,
        out_angles,
        &mut q_u7,
        &mut q_norms,
    )?;
    Ok((q_u7, q_norms))
}

fn hivf_params_for_global(n: usize) -> (usize, usize, usize, usize) {
    if n >= 40_000 {
        (32, 16, 3, 12)
    } else if n >= 2_000 {
        (16, 16, 2, 8)
    } else if n >= 256 {
        (8, 8, 2, 8)
    } else {
        (1, 1, 1, 1)
    }
}

fn hivf_params_for_block(n: usize) -> (usize, usize, usize, usize) {
    if n >= 8_192 {
        (16, 8, 3, 12)
    } else {
        (8, 8, 3, 12)
    }
}

/// Keeps at most `cap_per_cell` highest-`response` keypoints in each `cell_px x cell_px` cell
/// and returns `(pts, angles, u7_desc, norms)` without allocating a second OpenCV `Mat`.
fn thin_keypoints_grid_topk_to_u7(
    pts: Vec<Point2f>,
    angles: Vec<u8>,
    desc_u8: &Mat,
    responses: &[f32],
    cell_px: f32,
    cap_per_cell: usize,
    map_w: i32,
    map_h: i32,
) -> Result<(Vec<[f32; 2]>, Vec<u8>, Vec<[u8; SIFT_DIM]>, Vec<u32>), CvError> {
    let n = pts.len();
    if desc_u8.channels() != 1 || desc_u8.cols() != SIFT_DIM as i32 {
        return Err(CvError::InvalidImage(format!(
            "SIFT 描述符格式非法: channels={}, cols={}",
            desc_u8.channels(),
            desc_u8.cols()
        )));
    }
    let keep: Vec<usize> = if n == 0
        || cap_per_cell == 0
        || n != desc_u8.rows() as usize
        || n != responses.len()
        || n != angles.len()
    {
        (0..n).collect()
    } else {
        let cols = ((map_w as f32 / cell_px).ceil() as usize).max(1);
        let rows = ((map_h as f32 / cell_px).ceil() as usize).max(1);
        let mut buckets: Vec<Vec<(f32, u32)>> = vec![Vec::new(); rows * cols];
        for (i, pt) in pts.iter().enumerate() {
            let c = ((pt.x / cell_px).floor() as isize).clamp(0, cols as isize - 1) as usize;
            let r = ((pt.y / cell_px).floor() as isize).clamp(0, rows as isize - 1) as usize;
            buckets[r * cols + c].push((responses[i], i as u32));
        }
        let mut keep = Vec::with_capacity(n);
        for mut list in buckets {
            if list.len() > cap_per_cell {
                list.select_nth_unstable_by(cap_per_cell, |a, b| b.0.total_cmp(&a.0));
                list.truncate(cap_per_cell);
            }
            for (_, idx) in list {
                keep.push(idx as usize);
            }
        }
        keep.sort_unstable();
        keep
    };

    let src_desc_contig;
    let src_desc = if desc_u8.depth() == core::CV_8U && desc_u8.is_continuous() {
        desc_u8
    } else if desc_u8.depth() == core::CV_8U {
        src_desc_contig = desc_u8.try_clone()?;
        &src_desc_contig
    } else {
        let mut u8_mat = Mat::default();
        desc_u8.convert_to(&mut u8_mat, core::CV_8U, 1.0, 0.0)?;
        src_desc_contig = if u8_mat.is_continuous() {
            u8_mat
        } else {
            u8_mat.try_clone()?
        };
        &src_desc_contig
    };

    let lut = super::hivf::make_u7_lut();
    let src_bytes = src_desc.data_typed::<u8>()?;
    let mut new_pts = Vec::with_capacity(keep.len());
    let mut new_angles = Vec::with_capacity(keep.len());
    let mut new_u7 = Vec::with_capacity(keep.len());
    let mut new_norms = Vec::with_capacity(keep.len());
    for i in keep {
        let p = pts[i];
        new_pts.push([p.x, p.y]);
        new_angles.push(angles[i]);
        let s = &src_bytes[i * SIFT_DIM..(i + 1) * SIFT_DIM];
        let mut row = [0u8; SIFT_DIM];
        let mut norm = 0u32;
        for j in 0..SIFT_DIM {
            let v = lut[s[j] as usize];
            row[j] = v;
            norm += (v as u32) * (v as u32);
        }
        new_u7.push(row);
        new_norms.push(norm);
    }
    Ok((new_pts, new_angles, new_u7, new_norms))
}

enum BlockMatcher {
    Empty,
    Brute {
        pts: Vec<[f32; 2]>,
        angles: Vec<u8>,
        desc_u7: Vec<[u8; SIFT_DIM]>,
        norms: Vec<u32>,
    },
    Hivf {
        index: HIvfIndex,
        nprobe1: usize,
        nprobe2: usize,
    },
}

impl BlockMatcher {
    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Brute { pts, .. } => pts.len(),
            Self::Hivf { index, .. } => index.len(),
        }
    }
}

struct CachedMergedSiftBlock {
    center_row: i32,
    center_col: i32,
    matcher: BlockMatcher,
}

pub(super) struct MiniMapSiftLayer {
    pub(super) floor: i32,
    pub(super) train_pts: Vec<[f32; 2]>,
    train_angles: Vec<u8>,
    train_u7: Vec<[u8; SIFT_DIM]>,
    train_norms: Vec<u32>,
    split_rows: i32,
    split_cols: i32,
    cell_width: i32,
    cell_height: i32,
    cells: Vec<Vec<u32>>,
    cached_block: Option<CachedMergedSiftBlock>,
    global_hivf: Option<(HIvfIndex, usize, usize)>,
}

impl MiniMapSiftLayer {
    pub(super) fn from_u7_features(
        floor: i32,
        train_pts: Vec<[f32; 2]>,
        train_angles: Vec<u8>,
        train_u7: Vec<[u8; SIFT_DIM]>,
        train_norms: Vec<u32>,
        map_rows: i32,
        map_cols: i32,
        block_width: i32,
    ) -> Result<Self, CvError> {
        let n = train_pts.len();
        if n != train_angles.len() || n != train_u7.len() || n != train_norms.len() {
            return Err(CvError::InvalidImage(format!(
                "SIFT 特征数组长度不一致: pts={n}, angles={}, desc={}, norms={}",
                train_angles.len(),
                train_u7.len(),
                train_norms.len()
            )));
        }
        let cells_per_block = (block_width / 512).max(2);
        let split_rows = (map_rows * cells_per_block).max(1);
        let split_cols = (map_cols * cells_per_block).max(1);
        let map_w = map_cols * block_width;
        let map_h = map_rows * block_width;
        let cell_width = (map_w / split_cols).max(1);
        let cell_height = (map_h / split_rows).max(1);
        let mut cells = vec![Vec::<u32>::new(); (split_rows * split_cols) as usize];
        for (idx, pt) in train_pts.iter().enumerate() {
            let r = ((pt[1] / cell_height as f32) as i32).clamp(0, split_rows - 1);
            let c = ((pt[0] / cell_width as f32) as i32).clamp(0, split_cols - 1);
            cells[(r * split_cols + c) as usize].push(idx as u32);
        }
        Ok(Self {
            floor,
            train_pts,
            train_angles,
            train_u7,
            train_norms,
            split_rows,
            split_cols,
            cell_width,
            cell_height,
            cells,
            cached_block: None,
            global_hivf: None,
        })
    }

    pub(super) fn from_features(
        floor: i32,
        train_pts: Vec<Point2f>,
        train_angles: Vec<u8>,
        train_desc: Mat,
        map_rows: i32,
        map_cols: i32,
        block_width: i32,
    ) -> Result<Self, CvError> {
        if train_pts.len() != train_desc.rows() as usize {
            return Err(CvError::InvalidImage(format!(
                "SIFT 特征点数量与描述子行数不一致: pts={}, desc_rows={}",
                train_pts.len(),
                train_desc.rows()
            )));
        }
        if train_desc.channels() != 1 || train_desc.cols() != SIFT_DIM as i32 {
            return Err(CvError::InvalidImage(format!(
                "SIFT 描述符格式非法: channels={}, cols={}",
                train_desc.channels(),
                train_desc.cols()
            )));
        }
        let desc_contig;
        let desc_mat = if train_desc.is_continuous() {
            &train_desc
        } else {
            desc_contig = train_desc.try_clone()?;
            &desc_contig
        };
        let (train_u7, train_norms) = if desc_mat.depth() == core::CV_8U {
            quantize_u8_rows_to_u7(desc_mat.data_bytes()?)
        } else if desc_mat.depth() == core::CV_32F {
            quantize_f32_rows_to_u7(desc_mat.data_typed::<f32>()?)
        } else {
            let mut u8_desc = Mat::default();
            desc_mat.convert_to(&mut u8_desc, core::CV_8U, 1.0, 0.0)?;
            let c = if u8_desc.is_continuous() {
                u8_desc
            } else {
                u8_desc.try_clone()?
            };
            quantize_u8_rows_to_u7(c.data_bytes()?)
        };
        let pts_arr: Vec<[f32; 2]> = train_pts.iter().map(|p| [p.x, p.y]).collect();
        Self::from_u7_features(
            floor,
            pts_arr,
            train_angles,
            train_u7,
            train_norms,
            map_rows,
            map_cols,
            block_width,
        )
    }

    pub(super) fn build(
        floor: i32,
        kp_path: &Path,
        desc_path: &Path,
        map_rows: i32,
        map_cols: i32,
    ) -> Result<Self, CvError> {
        let (raw_pts, responses, angles) = load_keypoints_with_response_and_angle_bin(kp_path)?;
        let raw_desc = load_descriptors_png_u8(desc_path)?;
        let map_w = map_cols * TEYVAT_BLOCK_WIDTH_2048;
        let map_h = map_rows * TEYVAT_BLOCK_WIDTH_2048;
        let (train_pts, train_angles, train_u7, train_norms) = thin_keypoints_grid_topk_to_u7(
            raw_pts,
            angles,
            &raw_desc,
            &responses,
            GRID_THIN_CELL_PX,
            GRID_THIN_CAP_PER_CELL,
            map_w,
            map_h,
        )?;
        Self::from_u7_features(
            floor,
            train_pts,
            train_angles,
            train_u7,
            train_norms,
            map_rows,
            map_cols,
            TEYVAT_BLOCK_WIDTH_2048,
        )
    }

    #[cfg(test)]
    pub(super) fn block_keypoint_count_for_image_pos(&mut self, img_x: f32, img_y: f32) -> usize {
        self.ensure_cached_block(img_x, img_y).matcher.len()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn match_block_ratio(
        &mut self,
        img_x: f32,
        img_y: f32,
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) -> usize {
        let block = self.ensure_cached_block(img_x, img_y);
        let block_len = block.matcher.len();
        if block_len < 7 {
            out_src.clear();
            out_dst.clear();
            return block_len;
        }
        match &block.matcher {
            BlockMatcher::Empty => {
                out_src.clear();
                out_dst.clear();
            }
            BlockMatcher::Brute {
                pts,
                angles,
                desc_u7,
                norms,
            } => {
                match_ratio_brute_u7(
                    pts,
                    angles,
                    desc_u7,
                    norms,
                    query_pts,
                    query_angles,
                    query_u7,
                    query_norms,
                    DEFAULT_ANGLE_TOL_U8,
                    RATIO_SQ_NUM,
                    RATIO_SQ_DEN,
                    out_src,
                    out_dst,
                );
                if out_src.len() < 7 {
                    match_ratio_brute_u7(
                        pts,
                        angles,
                        desc_u7,
                        norms,
                        query_pts,
                        query_angles,
                        query_u7,
                        query_norms,
                        128,
                        RATIO_SQ_NUM,
                        RATIO_SQ_DEN,
                        out_src,
                        out_dst,
                    );
                }
            }
            BlockMatcher::Hivf {
                index,
                nprobe1,
                nprobe2,
            } => {
                index.match_ratio(
                    query_pts,
                    query_angles,
                    query_u7,
                    query_norms,
                    *nprobe1,
                    *nprobe2,
                    DEFAULT_ANGLE_TOL_U8,
                    RATIO_SQ_NUM,
                    RATIO_SQ_DEN,
                    out_src,
                    out_dst,
                );
                if out_src.len() < 7 {
                    index.match_ratio(
                        query_pts,
                        query_angles,
                        query_u7,
                        query_norms,
                        *nprobe1,
                        *nprobe2,
                        128,
                        RATIO_SQ_NUM,
                        RATIO_SQ_DEN,
                        out_src,
                        out_dst,
                    );
                }
            }
        }
        block_len
    }

    fn ensure_cached_block(&mut self, img_x: f32, img_y: f32) -> &CachedMergedSiftBlock {
        let center_row =
            ((img_y / self.cell_height as f32).floor() as i32).clamp(0, self.split_rows - 1);
        let center_col =
            ((img_x / self.cell_width as f32).floor() as i32).clamp(0, self.split_cols - 1);
        let cache_hit = self
            .cached_block
            .as_ref()
            .is_some_and(|b| b.center_row == center_row && b.center_col == center_col);
        if !cache_hit {
            let r0 = (center_row - 1).max(0);
            let r1 = (center_row + 1).min(self.split_rows - 1);
            let c0 = (center_col - 1).max(0);
            let c1 = (center_col + 1).min(self.split_cols - 1);
            let mut total = 0usize;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    total += self.cells[(r * self.split_cols + c) as usize].len();
                }
            }
            let matcher = if total == 0 {
                BlockMatcher::Empty
            } else {
                let mut pts = Vec::with_capacity(total);
                let mut angles = Vec::with_capacity(total);
                let mut desc_u7 = Vec::with_capacity(total);
                let mut norms = Vec::with_capacity(total);
                for r in r0..=r1 {
                    for c in c0..=c1 {
                        for &idx in &self.cells[(r * self.split_cols + c) as usize] {
                            let i = idx as usize;
                            pts.push(self.train_pts[i]);
                            angles.push(self.train_angles[i]);
                            desc_u7.push(self.train_u7[i]);
                            norms.push(self.train_norms[i]);
                        }
                    }
                }
                if total >= BLOCK_HIVF_THRESHOLD {
                    let (k1, k2, nprobe1, nprobe2) = hivf_params_for_block(total);
                    let index =
                        HIvfIndex::build_from_u7(&pts, &angles, desc_u7, norms, k1, k2);
                    BlockMatcher::Hivf {
                        index,
                        nprobe1,
                        nprobe2,
                    }
                } else {
                    BlockMatcher::Brute {
                        pts,
                        angles,
                        desc_u7,
                        norms,
                    }
                }
            };
            self.cached_block = Some(CachedMergedSiftBlock {
                center_row,
                center_col,
                matcher,
            });
        }
        self.cached_block.as_ref().unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn match_global_ratio(
        &mut self,
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        if self.global_hivf.is_none() {
            let n = self.train_pts.len();
            let (k1, k2, nprobe1, nprobe2) = hivf_params_for_global(n);
            let index = HIvfIndex::build_from_u7(
                &self.train_pts,
                &self.train_angles,
                self.train_u7.clone(),
                self.train_norms.clone(),
                k1,
                k2,
            );
            self.global_hivf = Some((index, nprobe1, nprobe2));
        }
        let (index, nprobe1, nprobe2) = self.global_hivf.as_ref().unwrap();
        index.match_ratio(
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            *nprobe1,
            *nprobe2,
            DEFAULT_ANGLE_TOL_U8,
            RATIO_SQ_NUM,
            RATIO_SQ_DEN,
            out_src,
            out_dst,
        );
        if out_src.len() < 7 {
            index.match_ratio(
                query_pts,
                query_angles,
                query_u7,
                query_norms,
                *nprobe1,
                *nprobe2,
                128,
                RATIO_SQ_NUM,
                RATIO_SQ_DEN,
                out_src,
                out_dst,
            );
        }
    }
}

/// 2048 分块 SIFT 小地图定位器（对齐 C# `TeyvatMap` / `SceneBaseMap`，用于至冬及 `map_match_method == "SIFT"` 路线）。
pub struct MiniMapSiftLocalizer {
    map_dir: PathBuf,
    pub(super) coord: TeyvatCoordTransform,
    map_rows: i32,
    pub(super) layers: Vec<MiniMapSiftLayer>,
    prev_layer_idx: Option<usize>,
    preprocessor: MiniMapPreprocessor,
    sift: opencv::core::Ptr<SIFT>,
    mini_gray_buf: Mat,
    query_gray_buf: Mat,
    query_mask_buf: Mat,
    query_kps_buf: Vector<KeyPoint>,
    query_desc_buf: Mat,
    q_pts_buf: Vec<[f32; 2]>,
    q_ang_buf: Vec<u8>,
    q_u7_buf: Vec<[u8; SIFT_DIM]>,
    q_norms_buf: Vec<u32>,
    src_pts_buf: Vec<(f64, f64)>,
    dst_pts_buf: Vec<(f64, f64)>,
}

impl MiniMapSiftLocalizer {
    pub fn new(map_dir: impl AsRef<Path>) -> Result<Self, CvError> {
        let sift = SIFT::create(0, 2, 0.03, 10.0, 1.4, false)?;
        Ok(Self {
            map_dir: map_dir.as_ref().to_path_buf(),
            coord: TeyvatCoordTransform::default(),
            map_rows: TEYVAT_MAP_ROWS,
            layers: Vec::new(),
            prev_layer_idx: None,
            preprocessor: MiniMapPreprocessor::new()?,
            sift,
            mini_gray_buf: Mat::default(),
            query_gray_buf: Mat::default(),
            query_mask_buf: Mat::default(),
            query_kps_buf: Vector::new(),
            query_desc_buf: Mat::default(),
            q_pts_buf: Vec::new(),
            q_ang_buf: Vec::new(),
            q_u7_buf: Vec::new(),
            q_norms_buf: Vec::new(),
            src_pts_buf: Vec::new(),
            dst_pts_buf: Vec::new(),
        })
    }

    pub fn is_loaded(&self) -> bool {
        !self.layers.is_empty()
    }

    pub fn loaded_layer_count(&self) -> usize {
        self.layers.len()
    }

    pub fn ensure_loaded(&mut self) -> Result<(), CvError> {
        if !self.layers.is_empty() {
            return Ok(());
        }
        let mut pairs: Vec<(i32, PathBuf, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.map_dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("Teyvat_") || !name.ends_with("_2048_SIFT.kp.bin") {
                continue;
            }
            let middle = &name["Teyvat_".len()..name.len() - "_2048_SIFT.kp.bin".len()];
            let Ok(floor) = middle.parse::<i32>() else {
                tracing::warn!(
                    target: "bgi::vision",
                    file = %name,
                    "skipping Teyvat 2048 SIFT keypoint file with unparseable floor"
                );
                continue;
            };
            let mat_path = self
                .map_dir
                .join(format!("Teyvat_{floor}_2048_SIFT.mat.png"));
            if mat_path.is_file() {
                pairs.push((floor, path, mat_path));
            } else {
                tracing::warn!(
                    target: "bgi::vision",
                    kp_path = %path.display(),
                    mat_path = %mat_path.display(),
                    "skipping Teyvat 2048 SIFT keypoint file missing descriptor mat.png"
                );
            }
        }
        if pairs.is_empty() {
            let missing = self.map_dir.join("Teyvat_0_2048_SIFT.kp.bin");
            return Err(CvError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("未找到 2048 SIFT 地图特征库: {}", missing.display()),
            )));
        }
        // 地表 0 层优先，其次 -1, -2...
        pairs.sort_by(|a, b| b.0.cmp(&a.0));

        let map_256_path = self.map_dir.join("Teyvat_0_256.png");
        let map_rows = if let Some((_, h)) = detect_png_dimensions(&map_256_path) {
            ((h as i32) + 128) / 256
        } else {
            TEYVAT_MAP_ROWS
        };
        let up_rows = if map_rows <= 15 {
            TEYVAT_MAP_UP_ROWS_15
        } else if map_rows >= 19 {
            TEYVAT_MAP_UP_ROWS_19
        } else {
            TEYVAT_MAP_UP_ROWS_15 + (map_rows - 15)
        };
        self.map_rows = map_rows.max(15);
        self.coord = TeyvatCoordTransform::for_up_rows(up_rows);

        let mut layers = Vec::with_capacity(pairs.len());
        for (floor, kp_path, mat_path) in pairs {
            layers.push(MiniMapSiftLayer::build(
                floor,
                &kp_path,
                &mat_path,
                self.map_rows,
                TEYVAT_MAP_COLS,
            )?);
        }
        self.layers = layers;
        Ok(())
    }

    /// 零拷贝视图入口：执行小地图 SIFT 定位。
    pub fn locate_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        crate::with_mat_view(minimap, |m| self.locate(m, prev_game_pos))
    }

    pub(crate) fn locate(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.ensure_loaded()?;
        let (mini_bgr, mask, cam_angle, cam_conf) =
            self.preprocessor.get_minimap_and_mask(minimap_bgr)?;

        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if max_stddev < 4.0 {
            tracing::debug!(
                target: "bgi::vision",
                flat_stddev = max_stddev,
                "minimap SIFT skipped: low terrain contrast"
            );
            return Ok(None);
        }

        imgproc::cvt_color(
            &mini_bgr,
            &mut self.mini_gray_buf,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        // 实测 161 处 MapBack_1_gray 高纹理采样：
        // - oct=2, ct=0.03, sig=1.4, 156x156：召回 41/161 (+10/-6)，纯 SIFT -36% (3.31->2.13ms)，
        //   总耗时 -33% (3.77->2.51ms)，免缩放且通过 tests.rs 回归。
        // - oct=3, 130x130 虽总召回 42/161 (+12/-7) 更快，但丢失了 tests.rs (2000,3000) 回归点。
        const SIFT_QUERY_SIZE: i32 = 156;
        let query_gray: &Mat =
            if self.mini_gray_buf.cols() == SIFT_QUERY_SIZE
                && self.mini_gray_buf.rows() == SIFT_QUERY_SIZE
            {
                &self.mini_gray_buf
            } else {
                imgproc::resize(
                    &self.mini_gray_buf,
                    &mut self.query_gray_buf,
                    Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
                    0.0,
                    0.0,
                    imgproc::INTER_CUBIC,
                )?;
                &self.query_gray_buf
            };
        let query_mask: &Mat =
            if mask.cols() == SIFT_QUERY_SIZE && mask.rows() == SIFT_QUERY_SIZE {
                &mask
            } else {
                imgproc::resize(
                    &mask,
                    &mut self.query_mask_buf,
                    Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
                    0.0,
                    0.0,
                    INTER_NEAREST,
                )?;
                &self.query_mask_buf
            };

        self.query_kps_buf.clear();
        self.sift.detect_and_compute(
            query_gray,
            query_mask,
            &mut self.query_kps_buf,
            &mut self.query_desc_buf,
            false,
        )?;
        if self.query_kps_buf.is_empty() || self.query_desc_buf.empty() {
            tracing::debug!(
                target: "bgi::vision",
                kps = self.query_kps_buf.len(),
                desc_empty = self.query_desc_buf.empty(),
                "minimap SIFT missed: no query keypoints extracted"
            );
            return Ok(None);
        }
        extract_query_u7_and_angles_into(
            &self.query_kps_buf,
            &self.query_desc_buf,
            &mut self.q_pts_buf,
            &mut self.q_ang_buf,
            &mut self.q_u7_buf,
            &mut self.q_norms_buf,
        )?;

        let order: Vec<usize> = match (prev_game_pos, self.prev_layer_idx) {
            (Some(_), Some(prev_idx)) if prev_idx < self.layers.len() => std::iter::once(prev_idx)
                .chain((0..self.layers.len()).filter(|&i| i != prev_idx))
                .collect(),
            _ => (0..self.layers.len()).collect(),
        };

        let hint_img = prev_game_pos.map(|(gx, gy)| self.coord.game_to_image(gx, gy));
        let mut last_block_len: Option<usize> = None;
        for layer_idx in order {
            let matched = if let Some((img_x, img_y)) = hint_img {
                let block_len = self.layers[layer_idx].match_block_ratio(
                    img_x,
                    img_y,
                    &self.q_pts_buf,
                    &self.q_ang_buf,
                    &self.q_u7_buf,
                    &self.q_norms_buf,
                    &mut self.src_pts_buf,
                    &mut self.dst_pts_buf,
                );
                last_block_len = Some(block_len);
                if block_len < 7 {
                    None
                } else {
                    solve_minimap_sift_fit(
                        &self.src_pts_buf,
                        &self.dst_pts_buf,
                        SIFT_QUERY_SIZE as f32,
                        self.coord,
                        3.0,
                    )
                }
            } else {
                self.layers[layer_idx].match_global_ratio(
                    &self.q_pts_buf,
                    &self.q_ang_buf,
                    &self.q_u7_buf,
                    &self.q_norms_buf,
                    &mut self.src_pts_buf,
                    &mut self.dst_pts_buf,
                );
                solve_minimap_sift_fit(
                    &self.src_pts_buf,
                    &self.dst_pts_buf,
                    SIFT_QUERY_SIZE as f32,
                    self.coord,
                    3.0,
                )
            };

            if let Some((game_x, game_y, confidence)) = matched {
                self.prev_layer_idx = Some(layer_idx);
                return Ok(Some(MiniMapMatchOutput {
                    game_x,
                    game_y,
                    confidence,
                    floor: self.layers[layer_idx].floor,
                    camera_angle: cam_angle,
                    camera_confidence: cam_conf,
                    used_camera_prior: false,
                }));
            }
        }

        tracing::debug!(
            target: "bgi::vision",
            kps = self.query_kps_buf.len(),
            layers = self.layers.len(),
            local = hint_img.is_some(),
            last_block_len = ?last_block_len,
            good_matches = self.src_pts_buf.len(),
            "minimap SIFT missed across all layers"
        );
        Ok(None)
    }
}

pub(super) fn solve_minimap_sift_fit(
    src_pts: &[(f64, f64)],
    dst_pts: &[(f64, f64)],
    query_size: f32,
    coord: TeyvatCoordTransform,
    reproj_thresh: f64,
) -> Option<(f32, f32, f64)> {
    let good_count = src_pts.len();
    if good_count < 7 {
        return None;
    }

    // 小地图固定北朝上且无透视畸变：3-DOF 平移 + 等比缩放比 8-DOF find_homography
    // 在低内点/动态标点遮挡下显著更稳，且无需额外的 OpenCV 堆分配。
    let fit = fit_translation_scale_ransac(src_pts, dst_pts, reproj_thresh)?;
    let inliers = fit.inliers;
    if inliers < 4 {
        tracing::debug!(
            target: "bgi::vision",
            good_count,
            inliers,
            "minimap SIFT fit rejected: too few inliers"
        );
        return None;
    }

    let p_tl = fit.map_point(0.0, 0.0);
    let p_center = fit.map_point(query_size as f64 * 0.5, query_size as f64 * 0.5);
    let p_br = fit.map_point(query_size as f64, query_size as f64);

    let (tl_x, tl_y) = coord.image_to_game(p_tl.x, p_tl.y);
    let (center_x, center_y) = coord.image_to_game(p_center.x, p_center.y);
    let (br_x, br_y) = coord.image_to_game(p_br.x, p_br.y);
    if !center_x.is_finite() || !center_y.is_finite() {
        tracing::debug!(target: "bgi::vision", inliers, "minimap SIFT fit rejected: non-finite center");
        return None;
    }
    let span_x = (tl_x - br_x).abs();
    let span_y = (tl_y - br_y).abs();
    if !(40.0..=800.0).contains(&span_x) || !(40.0..=800.0).contains(&span_y) {
        tracing::debug!(
            target: "bgi::vision",
            inliers,
            span_x,
            span_y,
            "minimap SIFT fit rejected: viewport span out of bounds"
        );
        return None;
    }

    let ratio_conf = (inliers as f64) / (good_count as f64);
    let count_bonus = ((inliers.saturating_sub(4)) as f64 / 20.0).min(1.0);
    let confidence = (0.74 + 0.15 * count_bonus + 0.10 * ratio_conf).clamp(0.74, 0.99);
    Some((center_x, center_y, confidence))
}
