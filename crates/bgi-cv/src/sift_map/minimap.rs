use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use opencv::core::{self, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{Feature2DTrait, SIFT};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_NEAREST, THRESH_BINARY};
use opencv::prelude::{KeyPointTraitConst, MatTraitConstManual};

use crate::CvError;
use crate::math_loc::fft2d::fourier_mellin_similarity;
use crate::math_loc::similarity::fit_similarity_ransac;
use crate::math_loc::zncc_kernel::dot_128_u7_u32;
use crate::math_loc::{MiniMapPoseOutput, Similarity2D, wrap_angle_deg_signed};
use crate::orientation::{MiniMapPreprocessor, compute_character_orientation_f32_view};
use crate::teyvat_minimap::MiniMapMatchOutput;
use super::coord::{
    BIGMAP_256_SCALE_TO_2048, TEYVAT_BLOCK_WIDTH_2048, TEYVAT_MAP_COLS, TEYVAT_MAP_ROWS,
    TEYVAT_MAP_UP_ROWS_15, TEYVAT_MAP_UP_ROWS_19, TeyvatCoordTransform,
};
use super::hivf::{
    DEFAULT_ANGLE_TOL_U8, SIFT_DIM, angle_deg_to_u8, circ_dist_u8, match_ratio_brute_u7,
    quantize_f32_rows_to_u7, quantize_f32_rows_to_u7_into, quantize_u8_rows_to_u7,
};
use super::{
    detect_png_dimensions, fit_translation_scale_ransac, load_descriptors_png_u8,
    load_keypoints_with_response_and_angle_bin,
};

const FAST_TRACK_256_SIZE: i32 = 65;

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

#[derive(Clone, Copy)]
struct Top2Simd {
    d0: u32,
    idx0: u32,
    d1: u32,
}

impl Default for Top2Simd {
    #[inline]
    fn default() -> Self {
        Self {
            d0: u32::MAX,
            idx0: 0,
            d1: u32::MAX,
        }
    }
}

impl Top2Simd {
    #[inline(always)]
    fn push(&mut self, dist: u32, idx: u32) {
        if dist < self.d0 {
            self.d1 = self.d0;
            self.d0 = dist;
            self.idx0 = idx;
        } else if dist < self.d1 {
            self.d1 = dist;
        }
    }
}

#[inline(always)]
fn dot_128_u32_scalar_ref(a: &[u8; SIFT_DIM], b: &[u8; SIFT_DIM]) -> u32 {
    let mut s = 0u32;
    for i in 0..SIFT_DIM {
        s += (a[i] as u32) * (b[i] as u32);
    }
    s
}

#[allow(clippy::too_many_arguments)]
fn match_ratio_brute_u7_simd(
    train_pts: &[[f32; 2]],
    train_angles: &[u8],
    train_u7: &[[u8; SIFT_DIM]],
    train_norms: &[u32],
    query_pts: &[[f32; 2]],
    query_angles: &[u8],
    query_u7: &[[u8; SIFT_DIM]],
    query_norms: &[u32],
    max_angle_diff_u8: u8,
    ratio_sq_num: u64,
    ratio_sq_den: u64,
    out_src: &mut Vec<(f64, f64)>,
    out_dst: &mut Vec<(f64, f64)>,
) {
    out_src.clear();
    out_dst.clear();
    let use_angle = max_angle_diff_u8 < 128;
    for i in 0..query_u7.len() {
        let q = &query_u7[i];
        let qn = query_norms[i];
        let q_ang = query_angles[i];
        let mut top2 = Top2Simd::default();
        for idx in 0..train_u7.len() {
            if use_angle && circ_dist_u8(q_ang, train_angles[idx]) > max_angle_diff_u8 {
                continue;
            }
            let d = (qn + train_norms[idx])
                .saturating_sub(dot_128_u7_u32(q, &train_u7[idx]) << 1);
            top2.push(d, idx as u32);
        }
        if top2.d1 < u32::MAX && (top2.d0 as u64) * ratio_sq_den < (top2.d1 as u64) * ratio_sq_num
        {
            let qp = query_pts[i];
            let tp = train_pts[top2.idx0 as usize];
            out_src.push((qp[0] as f64, qp[1] as f64));
            out_dst.push((tp[0] as f64, tp[1] as f64));
        }
    }
}

fn kmeans_small_simd(
    samples: &[[u8; SIFT_DIM]],
    sample_norms: &[u32],
    k: usize,
    iters: usize,
) -> (Vec<[u8; SIFT_DIM]>, Vec<u32>) {
    let n = samples.len();
    let mut cents = vec![[0u8; SIFT_DIM]; k];
    let mut cnorms = vec![0u32; k];
    if n == 0 || k == 0 {
        return (cents, cnorms);
    }
    for c in 0..k {
        let idx = ((c * n) / k).min(n - 1);
        cents[c] = samples[idx];
        cnorms[c] = sample_norms[idx];
    }
    let mut sums = vec![[0u32; SIFT_DIM]; k];
    let mut counts = vec![0u32; k];
    for _ in 0..iters {
        for s in &mut sums {
            s.fill(0);
        }
        counts.fill(0);
        for (si, sv) in samples.iter().enumerate() {
            let sn = sample_norms[si];
            let mut best_d = u32::MAX;
            let mut best_c = 0usize;
            for c in 0..k {
                let d = (sn + cnorms[c]).saturating_sub(dot_128_u7_u32(sv, &cents[c]) << 1);
                if d < best_d {
                    best_d = d;
                    best_c = c;
                }
            }
            counts[best_c] += 1;
            let sum_row = &mut sums[best_c];
            for j in 0..SIFT_DIM {
                sum_row[j] += sv[j] as u32;
            }
        }
        for c in 0..k {
            let cnt = counts[c];
            if cnt > 0 {
                let mut ns = 0u32;
                let crow = &mut cents[c];
                let srow = &sums[c];
                for j in 0..SIFT_DIM {
                    let v = ((srow[j] + cnt / 2) / cnt).min(127) as u8;
                    crow[j] = v;
                    ns += (v as u32) * (v as u32);
                }
                cnorms[c] = ns;
            }
        }
    }
    (cents, cnorms)
}

/// 向量化 `dot_128_u7_u32` (AVX2 `_mm256_maddubs_epi16`) 驱动的 H-IVF 索引（并保留标量路径供基线对比）。
/// 原地循环置换：`new[dst] = old[bucket_order[dst]]`，零额外描述子内存拷贝。
fn apply_permutation_in_place(
    bucket_order: &mut [u32],
    pts: &mut [[f32; 2]],
    angles: &mut [u8],
    desc: &mut [[u8; SIFT_DIM]],
    norms: &mut [u32],
) {
    let n = bucket_order.len();
    for start in 0..n {
        if bucket_order[start] as usize == start || bucket_order[start] == u32::MAX {
            bucket_order[start] = u32::MAX;
            continue;
        }
        let saved_pt = pts[start];
        let saved_ang = angles[start];
        let saved_desc = desc[start];
        let saved_norm = norms[start];
        let mut cur = start;
        loop {
            let src = bucket_order[cur] as usize;
            bucket_order[cur] = u32::MAX;
            if src == start {
                pts[cur] = saved_pt;
                angles[cur] = saved_ang;
                desc[cur] = saved_desc;
                norms[cur] = saved_norm;
                break;
            }
            pts[cur] = pts[src];
            angles[cur] = angles[src];
            desc[cur] = desc[src];
            norms[cur] = norms[src];
            cur = src;
        }
    }
}

/// 仅持有质心与桶偏移的轻量 HIVF 索引核心（< 0.5 MiB），不重复保存全图描述子。
struct FastHivfU7Core {
    k1: usize,
    k2: usize,
    coarse: Vec<[u8; SIFT_DIM]>,
    coarse_norms: Vec<u32>,
    fine: Vec<[u8; SIFT_DIM]>,
    fine_norms: Vec<u32>,
    offsets: Vec<usize>,
}

impl FastHivfU7Core {
    fn memory_bytes(&self) -> usize {
        self.coarse.capacity() * SIFT_DIM
            + self.coarse_norms.capacity() * std::mem::size_of::<u32>()
            + self.fine.capacity() * SIFT_DIM
            + self.fine_norms.capacity() * std::mem::size_of::<u32>()
            + self.offsets.capacity() * std::mem::size_of::<usize>()
    }

    /// 构建 2 级 HIVF 质心与桶偏移，并原地重排 `pts/angles/desc/norms`，避免全图描述子双份常驻与构建峰值翻倍。
    fn build_in_place(
        pts: &mut [[f32; 2]],
        angles: &mut [u8],
        desc: &mut [[u8; SIFT_DIM]],
        norms: &mut [u32],
        k1: usize,
        k2: usize,
    ) -> Self {
        let n = pts.len();
        let k1 = k1.max(1).min(n.max(1));
        let k2 = k2.max(1);
        let threads = thread::available_parallelism()
            .map(|p| p.get().clamp(1, 4))
            .unwrap_or(2);
        if n == 0 {
            return Self {
                k1: 0,
                k2: 0,
                coarse: Vec::new(),
                coarse_norms: Vec::new(),
                fine: Vec::new(),
                fine_norms: Vec::new(),
                offsets: vec![0],
            };
        }

        let s1_n = 8192.min(n);
        let step1 = (n / s1_n).max(1);
        let s1: Vec<[u8; SIFT_DIM]> = (0..s1_n).map(|i| desc[(i * step1) % n]).collect();
        let s1n: Vec<u32> = (0..s1_n).map(|i| norms[(i * step1) % n]).collect();
        let (coarse, coarse_norms) = kmeans_small_simd(&s1, &s1n, k1, 6);

        let mut c1_labels = vec![0u16; n];
        let chunk = n.div_ceil(threads);
        thread::scope(|sc| {
            for (t, slice) in c1_labels.chunks_mut(chunk).enumerate() {
                let start = t * chunk;
                let c_ref = &coarse;
                let cn_ref = &coarse_norms;
                let d_ref: &[[u8; SIFT_DIM]] = desc;
                let n_ref: &[u32] = norms;
                sc.spawn(move || {
                    for (i, lab) in slice.iter_mut().enumerate() {
                        let gi = start + i;
                        let v = &d_ref[gi];
                        let vn = n_ref[gi];
                        let mut bd = u32::MAX;
                        let mut bc = 0u16;
                        for c in 0..k1 {
                            let d =
                                (vn + cn_ref[c]).saturating_sub(dot_128_u7_u32(v, &c_ref[c]) << 1);
                            if d < bd {
                                bd = d;
                                bc = c as u16;
                            }
                        }
                        *lab = bc;
                    }
                });
            }
        });

        let mut c1_buckets: Vec<Vec<u32>> = vec![Vec::new(); k1];
        for (i, &l) in c1_labels.iter().enumerate() {
            c1_buckets[l as usize].push(i as u32);
        }

        let total_fine = k1 * k2;
        let mut fine = vec![[0u8; SIFT_DIM]; total_fine];
        let mut fine_norms = vec![0u32; total_fine];
        let mut fine_labels = vec![0u16; n];

        let cell_results: Vec<(usize, Vec<[u8; SIFT_DIM]>, Vec<u32>, Vec<(u32, u16)>)> =
            thread::scope(|sc| {
                let mut hs = Vec::with_capacity(threads);
                for t in 0..threads {
                    let b_ref = &c1_buckets;
                    let d_ref: &[[u8; SIFT_DIM]] = desc;
                    let n_ref: &[u32] = norms;
                    hs.push(sc.spawn(move || {
                        let mut local = Vec::new();
                        for c1 in (t..k1).step_by(threads) {
                            let list = &b_ref[c1];
                            if list.is_empty() {
                                local.push((
                                    c1,
                                    vec![[0u8; SIFT_DIM]; k2],
                                    vec![0u32; k2],
                                    Vec::new(),
                                ));
                                continue;
                            }
                            let sn = (k2 * 16).min(list.len());
                            let st = (list.len() / sn).max(1);
                            let sm: Vec<[u8; SIFT_DIM]> = (0..sn)
                                .map(|i| d_ref[list[(i * st) % list.len()] as usize])
                                .collect();
                            let smn: Vec<u32> = (0..sn)
                                .map(|i| n_ref[list[(i * st) % list.len()] as usize])
                                .collect();
                            let (fc, fcn) = kmeans_small_simd(&sm, &smn, k2, 5);
                            let mut assigns = Vec::with_capacity(list.len());
                            let fbase = (c1 * k2) as u16;
                            for &gi in list {
                                let v = &d_ref[gi as usize];
                                let vn = n_ref[gi as usize];
                                let mut bd = u32::MAX;
                                let mut bc = 0u16;
                                for c2 in 0..k2 {
                                    let d = (vn + fcn[c2])
                                        .saturating_sub(dot_128_u7_u32(v, &fc[c2]) << 1);
                                    if d < bd {
                                        bd = d;
                                        bc = c2 as u16;
                                    }
                                }
                                assigns.push((gi, fbase + bc));
                            }
                            local.push((c1, fc, fcn, assigns));
                        }
                        local
                    }));
                }
                hs.into_iter()
                    .flat_map(|h| h.join().expect("FastHivfU7Index build panicked"))
                    .collect()
            });

        for (c1, fc, fcn, assigns) in cell_results {
            fine[c1 * k2..(c1 + 1) * k2].copy_from_slice(&fc);
            fine_norms[c1 * k2..(c1 + 1) * k2].copy_from_slice(&fcn);
            for (gi, fl) in assigns {
                fine_labels[gi as usize] = fl;
            }
        }

        let mut offsets = vec![0usize; total_fine + 1];
        for &l in &fine_labels {
            offsets[l as usize + 1] += 1;
        }
        for c in 0..total_fine {
            offsets[c + 1] += offsets[c];
        }
        let mut cur = offsets[..total_fine].to_vec();
        let mut bucket_order = vec![0u32; n];
        for i in 0..n {
            let c = fine_labels[i] as usize;
            let dst = cur[c];
            cur[c] += 1;
            bucket_order[dst] = i as u32;
        }
        for c in 0..total_fine {
            let s = offsets[c];
            let e = offsets[c + 1];
            if e - s > 1 {
                bucket_order[s..e].sort_unstable_by_key(|&gi| angles[gi as usize]);
            }
        }
        drop(c1_labels);
        drop(c1_buckets);
        drop(fine_labels);
        drop(cur);
        apply_permutation_in_place(&mut bucket_order, pts, angles, desc, norms);

        Self {
            k1,
            k2,
            coarse,
            coarse_norms,
            fine,
            fine_norms,
            offsets,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn search_one<const USE_SIMD: bool>(
        &self,
        perm_ang: &[u8],
        perm_desc: &[[u8; SIFT_DIM]],
        perm_norms: &[u32],
        q: &[u8; SIFT_DIM],
        qn: u32,
        q_ang: u8,
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        c1_buf: &mut Vec<(u32, usize)>,
        c2_buf: &mut Vec<(u32, usize)>,
    ) -> Top2Simd {
        if self.k1 == 0 || self.k2 == 0 {
            return Top2Simd::default();
        }
        let dot = |a: &[u8; SIFT_DIM], b: &[u8; SIFT_DIM]| -> u32 {
            if USE_SIMD {
                dot_128_u7_u32(a, b)
            } else {
                dot_128_u32_scalar_ref(a, b)
            }
        };
        let np1 = nprobe1.min(self.k1);
        c1_buf.clear();
        for c1 in 0..self.k1 {
            let d = (qn + self.coarse_norms[c1]).saturating_sub(dot(q, &self.coarse[c1]) << 1);
            c1_buf.push((d, c1));
        }
        if np1 < self.k1 {
            c1_buf.select_nth_unstable_by_key(np1, |x| x.0);
        }

        c2_buf.clear();
        for &(_, c1) in &c1_buf[..np1] {
            let fbase = c1 * self.k2;
            for c2 in 0..self.k2 {
                let fc = fbase + c2;
                if self.offsets[fc] == self.offsets[fc + 1] {
                    continue;
                }
                let d = (qn + self.fine_norms[fc]).saturating_sub(dot(q, &self.fine[fc]) << 1);
                c2_buf.push((d, fc));
            }
        }
        let np2 = nprobe2.min(c2_buf.len());
        if np2 < c2_buf.len() {
            c2_buf.select_nth_unstable_by_key(np2, |x| x.0);
        }

        let use_angle = max_angle_diff_u8 < 128;
        let lo = q_ang.wrapping_sub(max_angle_diff_u8);
        let hi = q_ang.wrapping_add(max_angle_diff_u8);
        let mut top2 = Top2Simd::default();
        for &(_, fc) in &c2_buf[..np2] {
            let s = self.offsets[fc];
            let e = self.offsets[fc + 1];
            let len = e - s;
            if !use_angle {
                for (k, (desc, &norm)) in perm_desc[s..e]
                    .iter()
                    .zip(perm_norms[s..e].iter())
                    .enumerate()
                {
                    let d = (qn + norm).saturating_sub(dot(q, desc) << 1);
                    top2.push(d, (s + k) as u32);
                }
            } else if len < 16 {
                for ((k, &ang), (desc, &norm)) in perm_ang[s..e]
                    .iter()
                    .enumerate()
                    .zip(perm_desc[s..e].iter().zip(perm_norms[s..e].iter()))
                {
                    if circ_dist_u8(q_ang, ang) > max_angle_diff_u8 {
                        continue;
                    }
                    let d = (qn + norm).saturating_sub(dot(q, desc) << 1);
                    top2.push(d, (s + k) as u32);
                }
            } else {
                let angs = &perm_ang[s..e];
                let mut scan_range = |start_off: usize, end_off: usize| {
                    let base = s + start_off;
                    let end = s + end_off;
                    for (k, (desc, &norm)) in perm_desc[base..end]
                        .iter()
                        .zip(perm_norms[base..end].iter())
                        .enumerate()
                    {
                        let d = (qn + norm).saturating_sub(dot(q, desc) << 1);
                        top2.push(d, (base + k) as u32);
                    }
                };
                if lo <= hi {
                    let r0 = angs.partition_point(|&a| a < lo);
                    let r1 = r0 + angs[r0..].partition_point(|&a| a <= hi);
                    if r0 < r1 {
                        scan_range(r0, r1);
                    }
                } else {
                    let r_hi = angs.partition_point(|&a| a <= hi);
                    if r_hi > 0 {
                        scan_range(0, r_hi);
                    }
                    let r_lo = r_hi + angs[r_hi..].partition_point(|&a| a < lo);
                    if r_lo < len {
                        scan_range(r_lo, len);
                    }
                }
            }
        }
        top2
    }

    #[allow(clippy::too_many_arguments)]
    fn match_ratio_impl<const USE_SIMD: bool>(
        &self,
        perm_pts: &[[f32; 2]],
        perm_ang: &[u8],
        perm_desc: &[[u8; SIFT_DIM]],
        perm_norms: &[u32],
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        ratio_sq_num: u64,
        ratio_sq_den: u64,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        out_src.clear();
        out_dst.clear();
        let mut c1_buf = Vec::with_capacity(self.k1);
        let mut c2_buf = Vec::with_capacity(nprobe1 * self.k2);
        for i in 0..query_u7.len() {
            let t2 = self.search_one::<USE_SIMD>(
                perm_ang,
                perm_desc,
                perm_norms,
                &query_u7[i],
                query_norms[i],
                query_angles[i],
                nprobe1,
                nprobe2,
                max_angle_diff_u8,
                &mut c1_buf,
                &mut c2_buf,
            );
            if t2.d1 < u32::MAX && (t2.d0 as u64) * ratio_sq_den < (t2.d1 as u64) * ratio_sq_num {
                let qp = query_pts[i];
                let tp = perm_pts[t2.idx0 as usize];
                out_src.push((qp[0] as f64, qp[1] as f64));
                out_dst.push((tp[0] as f64, tp[1] as f64));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn match_ratio_simd(
        &self,
        perm_pts: &[[f32; 2]],
        perm_ang: &[u8],
        perm_desc: &[[u8; SIFT_DIM]],
        perm_norms: &[u32],
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        ratio_sq_num: u64,
        ratio_sq_den: u64,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        self.match_ratio_impl::<true>(
            perm_pts,
            perm_ang,
            perm_desc,
            perm_norms,
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            nprobe1,
            nprobe2,
            max_angle_diff_u8,
            ratio_sq_num,
            ratio_sq_den,
            out_src,
            out_dst,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn match_ratio_scalar(
        &self,
        perm_pts: &[[f32; 2]],
        perm_ang: &[u8],
        perm_desc: &[[u8; SIFT_DIM]],
        perm_norms: &[u32],
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        ratio_sq_num: u64,
        ratio_sq_den: u64,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        self.match_ratio_impl::<false>(
            perm_pts,
            perm_ang,
            perm_desc,
            perm_norms,
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            nprobe1,
            nprobe2,
            max_angle_diff_u8,
            ratio_sq_num,
            ratio_sq_den,
            out_src,
            out_dst,
        );
    }
}

/// 持有局部 3×3 块自有数据的 HIVF 索引（仅用于小块局部追踪）。
struct FastHivfU7Index {
    core: FastHivfU7Core,
    perm_pts: Vec<[f32; 2]>,
    perm_ang: Vec<u8>,
    perm_desc: Vec<[u8; SIFT_DIM]>,
    perm_norms: Vec<u32>,
}

impl FastHivfU7Index {
    fn build_from_u7(
        pts: &[[f32; 2]],
        angles: &[u8],
        mut desc: Vec<[u8; SIFT_DIM]>,
        mut norms: Vec<u32>,
        k1: usize,
        k2: usize,
    ) -> Self {
        let mut perm_pts = pts.to_vec();
        let mut perm_ang = angles.to_vec();
        let core = FastHivfU7Core::build_in_place(
            &mut perm_pts,
            &mut perm_ang,
            &mut desc,
            &mut norms,
            k1,
            k2,
        );
        Self {
            core,
            perm_pts,
            perm_ang,
            perm_desc: desc,
            perm_norms: norms,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.perm_pts.len()
    }

    #[allow(clippy::too_many_arguments)]
    fn match_ratio_simd(
        &self,
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        ratio_sq_num: u64,
        ratio_sq_den: u64,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        self.core.match_ratio_simd(
            &self.perm_pts,
            &self.perm_ang,
            &self.perm_desc,
            &self.perm_norms,
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            nprobe1,
            nprobe2,
            max_angle_diff_u8,
            ratio_sq_num,
            ratio_sq_den,
            out_src,
            out_dst,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn match_ratio_scalar(
        &self,
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        ratio_sq_num: u64,
        ratio_sq_den: u64,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        self.core.match_ratio_scalar(
            &self.perm_pts,
            &self.perm_ang,
            &self.perm_desc,
            &self.perm_norms,
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            nprobe1,
            nprobe2,
            max_angle_diff_u8,
            ratio_sq_num,
            ratio_sq_den,
            out_src,
            out_dst,
        );
    }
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
        index: FastHivfU7Index,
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

    fn memory_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Brute {
                pts,
                angles,
                desc_u7,
                norms,
            } => {
                pts.capacity() * std::mem::size_of::<[f32; 2]>()
                    + angles.capacity()
                    + desc_u7.capacity() * SIFT_DIM
                    + norms.capacity() * std::mem::size_of::<u32>()
            }
            Self::Hivf { index, .. } => {
                index.core.memory_bytes()
                    + index.perm_pts.capacity() * std::mem::size_of::<[f32; 2]>()
                    + index.perm_ang.capacity()
                    + index.perm_desc.capacity() * SIFT_DIM
                    + index.perm_norms.capacity() * std::mem::size_of::<u32>()
            }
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
    global_hivf: Option<(FastHivfU7Core, usize, usize)>,
}

impl MiniMapSiftLayer {
    fn memory_bytes(&self) -> usize {
        let cells_inner: usize = self
            .cells
            .iter()
            .map(|c| c.capacity() * std::mem::size_of::<u32>())
            .sum();
        let cached = self
            .cached_block
            .as_ref()
            .map_or(0, |b| b.matcher.memory_bytes());
        let global = self
            .global_hivf
            .as_ref()
            .map_or(0, |(core, _, _)| core.memory_bytes());
        self.train_pts.capacity() * std::mem::size_of::<[f32; 2]>()
            + self.train_angles.capacity()
            + self.train_u7.capacity() * SIFT_DIM
            + self.train_norms.capacity() * std::mem::size_of::<u32>()
            + self.cells.capacity() * std::mem::size_of::<Vec<u32>>()
            + cells_inner
            + cached
            + global
    }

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
        let block_len = self.match_block_ratio_with_tol::<true>(
            img_x,
            img_y,
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            DEFAULT_ANGLE_TOL_U8,
            out_src,
            out_dst,
        );
        if block_len >= 7 && out_src.len() < 7 {
            self.match_block_ratio_with_tol::<true>(
                img_x,
                img_y,
                query_pts,
                query_angles,
                query_u7,
                query_norms,
                128,
                out_src,
                out_dst,
            );
        }
        block_len
    }

    #[allow(clippy::too_many_arguments)]
    fn match_block_ratio_with_tol<const USE_SIMD: bool>(
        &mut self,
        img_x: f32,
        img_y: f32,
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        angle_tol_u8: u8,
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
                if USE_SIMD {
                    match_ratio_brute_u7_simd(
                        pts,
                        angles,
                        desc_u7,
                        norms,
                        query_pts,
                        query_angles,
                        query_u7,
                        query_norms,
                        angle_tol_u8,
                        RATIO_SQ_NUM,
                        RATIO_SQ_DEN,
                        out_src,
                        out_dst,
                    );
                } else {
                    match_ratio_brute_u7(
                        pts,
                        angles,
                        desc_u7,
                        norms,
                        query_pts,
                        query_angles,
                        query_u7,
                        query_norms,
                        angle_tol_u8,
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
                if USE_SIMD {
                    let (np1, np2) = if angle_tol_u8 >= 128 {
                        (*nprobe1, (*nprobe2 + 4).min(index.core.k1 * index.core.k2))
                    } else {
                        (*nprobe1, *nprobe2)
                    };
                    index.match_ratio_simd(
                        query_pts,
                        query_angles,
                        query_u7,
                        query_norms,
                        np1,
                        np2,
                        angle_tol_u8,
                        RATIO_SQ_NUM,
                        RATIO_SQ_DEN,
                        out_src,
                        out_dst,
                    );
                } else {
                    index.match_ratio_scalar(
                        query_pts,
                        query_angles,
                        query_u7,
                        query_norms,
                        *nprobe1,
                        *nprobe2,
                        angle_tol_u8,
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
                        FastHivfU7Index::build_from_u7(&pts, &angles, desc_u7, norms, k1, k2);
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
        self.match_global_ratio_with_tol::<true>(
            query_pts,
            query_angles,
            query_u7,
            query_norms,
            DEFAULT_ANGLE_TOL_U8,
            out_src,
            out_dst,
        );
        if out_src.len() < 7 {
            self.match_global_ratio_with_tol::<true>(
                query_pts,
                query_angles,
                query_u7,
                query_norms,
                128,
                out_src,
                out_dst,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn match_global_ratio_with_tol<const USE_SIMD: bool>(
        &mut self,
        query_pts: &[[f32; 2]],
        query_angles: &[u8],
        query_u7: &[[u8; SIFT_DIM]],
        query_norms: &[u32],
        angle_tol_u8: u8,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        if self.global_hivf.is_none() {
            let n = self.train_pts.len();
            let (k1, k2, nprobe1, nprobe2) = hivf_params_for_global(n);
            let core = FastHivfU7Core::build_in_place(
                &mut self.train_pts,
                &mut self.train_angles,
                &mut self.train_u7,
                &mut self.train_norms,
                k1,
                k2,
            );
            // 原地重排后重建空间分格索引并清空旧局部块缓存，保持全局/局部共用同一份描述子
            for cell in &mut self.cells {
                cell.clear();
            }
            for (idx, pt) in self.train_pts.iter().enumerate() {
                let r = ((pt[1] / self.cell_height as f32) as i32).clamp(0, self.split_rows - 1);
                let c = ((pt[0] / self.cell_width as f32) as i32).clamp(0, self.split_cols - 1);
                self.cells[(r * self.split_cols + c) as usize].push(idx as u32);
            }
            self.cached_block = None;
            self.global_hivf = Some((core, nprobe1, nprobe2));
        }
        let (index, nprobe1, nprobe2) = self.global_hivf.as_ref().unwrap();
        if USE_SIMD {
            let (np1, np2) = if angle_tol_u8 >= 128 {
                ((*nprobe1 + 2).min(index.k1), (*nprobe2 * 2).min(index.k1 * index.k2))
            } else {
                (*nprobe1, *nprobe2)
            };
            index.match_ratio_simd(
                &self.train_pts,
                &self.train_angles,
                &self.train_u7,
                &self.train_norms,
                query_pts,
                query_angles,
                query_u7,
                query_norms,
                np1,
                np2,
                angle_tol_u8,
                RATIO_SQ_NUM,
                RATIO_SQ_DEN,
                out_src,
                out_dst,
            );
        } else {
            index.match_ratio_scalar(
                &self.train_pts,
                &self.train_angles,
                &self.train_u7,
                &self.train_norms,
                query_pts,
                query_angles,
                query_u7,
                query_norms,
                *nprobe1,
                *nprobe2,
                angle_tol_u8,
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
    /// 惰性加载的 `Teyvat_0_256.png` 栅格底图（4 world_units/px），仅在 SIFT 失败时用于 Fourier-Mellin 救援。
    map_256_gray: Option<(Vec<u8>, usize, usize)>,
    tried_load_256: bool,
    mini_65_buf: Mat,
    mask_65_avg_buf: Mat,
    mask_65_buf: Mat,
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
            map_256_gray: None,
            tried_load_256: false,
            mini_65_buf: Mat::default(),
            mask_65_avg_buf: Mat::default(),
            mask_65_buf: Mat::default(),
        })
    }

    pub fn is_loaded(&self) -> bool {
        !self.layers.is_empty()
    }

    pub fn loaded_layer_count(&self) -> usize {
        self.layers.len()
    }

    /// 惰性栅格底图 `Teyvat_0_256.png` 是否已解码常驻内存。
    pub fn has_map_256_loaded(&self) -> bool {
        self.map_256_gray.is_some()
    }

    /// 估算已加载图层与可选 `Teyvat_0_256.png` 灰度缓冲的字节数（下界）。
    pub fn memory_bytes(&self) -> usize {
        let layers_bytes: usize = self.layers.iter().map(MiniMapSiftLayer::memory_bytes).sum();
        let map_256_bytes = self
            .map_256_gray
            .as_ref()
            .map_or(0, |(buf, _, _)| buf.capacity());
        layers_bytes + map_256_bytes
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

    fn prepare_65_query(&mut self, mask: &Mat) -> Result<Option<(Vec<u8>, Vec<u8>)>, CvError> {
        imgproc::resize(
            &self.mini_gray_buf,
            &mut self.mini_65_buf,
            Size::new(FAST_TRACK_256_SIZE, FAST_TRACK_256_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::resize(
            mask,
            &mut self.mask_65_avg_buf,
            Size::new(FAST_TRACK_256_SIZE, FAST_TRACK_256_SIZE),
            0.0,
            0.0,
            INTER_AREA,
        )?;
        imgproc::threshold(
            &self.mask_65_avg_buf,
            &mut self.mask_65_buf,
            254.0,
            255.0,
            THRESH_BINARY,
        )?;
        let n = (FAST_TRACK_256_SIZE * FAST_TRACK_256_SIZE) as usize;
        let q_contig;
        let q_ref = if self.mini_65_buf.is_continuous() {
            &self.mini_65_buf
        } else {
            q_contig = self.mini_65_buf.try_clone()?;
            &q_contig
        };
        let m_contig;
        let m_ref = if self.mask_65_buf.is_continuous() {
            &self.mask_65_buf
        } else {
            m_contig = self.mask_65_buf.try_clone()?;
            &m_contig
        };
        Ok(Some((
            q_ref.data_bytes()?[..n].to_vec(),
            m_ref.data_bytes()?[..n].to_vec(),
        )))
    }

    fn ensure_256_loaded(&mut self) -> Result<(), CvError> {
        if self.tried_load_256 {
            return Ok(());
        }
        self.tried_load_256 = true;
        let map_256_path = self.map_dir.join("Teyvat_0_256.png");
        if map_256_path.is_file()
            && let Ok(img_256) = imread(&*map_256_path.to_string_lossy(), IMREAD_GRAYSCALE)
            && !img_256.empty()
        {
            let w = img_256.cols() as usize;
            let h = img_256.rows() as usize;
            let contig;
            let r = if img_256.is_continuous() {
                &img_256
            } else if let Ok(cloned) = img_256.try_clone() {
                contig = cloned;
                &contig
            } else {
                return Ok(());
            };
            if let Ok(bytes) = r.data_bytes()
                && bytes.len() >= w * h
            {
                self.map_256_gray = Some((bytes[..w * h].to_vec(), w, h));
            }
        }
        Ok(())
    }

    fn rescue_local_256_fm(
        &mut self,
        mask: &Mat,
        prev_game_pos: (f32, f32),
    ) -> Result<Option<(f32, f32, f64, f32, f32)>, CvError> {
        if !prev_game_pos.0.is_finite()
            || !prev_game_pos.1.is_finite()
            || prev_game_pos.0.abs() > 1e6
            || prev_game_pos.1.abs() > 1e6
        {
            return Ok(None);
        }
        self.ensure_256_loaded()?;
        let Some((_, mw, mh)) = self.map_256_gray else {
            return Ok(None);
        };
        let Some((q65, m65)) = self.prepare_65_query(mask)? else {
            return Ok(None);
        };
        let s = FAST_TRACK_256_SIZE as usize;
        let q_f32: Vec<f32> = q65.iter().map(|&v| v as f32).collect();
        let (img_2048_x, img_2048_y) = self.coord.game_to_image(prev_game_pos.0, prev_game_pos.1);
        let cx_256 = (img_2048_x / BIGMAP_256_SCALE_TO_2048).round() as i32;
        let cy_256 = (img_2048_y / BIGMAP_256_SCALE_TO_2048).round() as i32;
        let half = 96i32;
        let x0 = cx_256.saturating_sub(half).max(0) as usize;
        let y0 = cy_256.saturating_sub(half).max(0) as usize;
        let x1 = cx_256.saturating_add(half).min(mw as i32) as usize;
        let y1 = cy_256.saturating_add(half).min(mh as i32) as usize;
        let rw = x1.saturating_sub(x0);
        let rh = y1.saturating_sub(y0);
        if rw < 96 || rh < 96 {
            return Ok(None);
        }
        let (ref map_bytes, mw, _) = *self.map_256_gray.as_ref().unwrap();
        let mut ref_f32 = Vec::with_capacity(rw * rh);
        for y in y0..y1 {
            for &v in &map_bytes[y * mw + x0..y * mw + x1] {
                ref_f32.push(v as f32);
            }
        }
        let Some((pose, zncc)) = fourier_mellin_similarity(
            &q_f32,
            s,
            s,
            Some(&m65),
            &ref_f32,
            rw,
            rh,
            (0.60, 1.65),
        ) else {
            return Ok(None);
        };
        if zncc < 0.62 {
            return Ok(None);
        }
        let (rcx, rcy) = pose.map_point((s as f64 - 1.0) * 0.5, (s as f64 - 1.0) * 0.5);
        let (gx, gy) = self.coord.image_to_game(
            ((x0 as f64 + rcx + 0.5) as f32) * BIGMAP_256_SCALE_TO_2048,
            ((y0 as f64 + rcy + 0.5) as f32) * BIGMAP_256_SCALE_TO_2048,
        );
        let world_span = pose.scale * 260.0;
        if !gx.is_finite()
            || !gy.is_finite()
            || !world_span.is_finite()
            || !(40.0..=800.0).contains(&world_span)
        {
            return Ok(None);
        }
        Ok(Some((
            gx,
            gy,
            f64::from(zncc).clamp(0.62, 0.99),
            (260.0 / world_span) as f32,
            wrap_angle_deg_signed(pose.rotation_deg()),
        )))
    }

    /// 零拷贝视图入口：执行小地图 SIFT 定位（新数学定位引擎）。
    pub fn locate_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        Ok(self.locate_pose_view(minimap, prev_game_pos)?.map(|p| p.base))
    }

    /// 零拷贝视图入口：执行小地图 SIFT 全位姿定位（含 4-DOF 缩放/旋转与角色朝向）。
    pub fn locate_pose_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapPoseOutput>, CvError> {
        crate::with_mat_view(minimap, |m| self.locate_pose(m, prev_game_pos))
    }

    /// 基线对比视图入口：保留原有 OpenCV SIFT + 3-DOF 平移缩放 RANSAC 流程。
    pub fn locate_baseline_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        crate::with_mat_view(minimap, |m| self.locate_baseline(m, prev_game_pos))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn locate(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        Ok(self.locate_pose(minimap_bgr, prev_game_pos)?.map(|p| p.base))
    }

    pub(crate) fn locate_pose(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapPoseOutput>, CvError> {
        if let Some((px, py)) = prev_game_pos
            && (!px.is_finite() || !py.is_finite() || px.abs() > 1e6 || py.abs() > 1e6)
        {
            return Ok(None);
        }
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

        let prev_is_surface = self
            .prev_layer_idx
            .and_then(|idx| self.layers.get(idx))
            .is_none_or(|l| l.floor == 0);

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

        if !self.query_kps_buf.is_empty() && !self.query_desc_buf.empty() {
            extract_query_u7_and_angles_into(
                &self.query_kps_buf,
                &self.query_desc_buf,
                &mut self.q_pts_buf,
                &mut self.q_ang_buf,
                &mut self.q_u7_buf,
                &mut self.q_norms_buf,
            )?;

            let order: Vec<usize> = match (prev_game_pos, self.prev_layer_idx) {
                (Some(_), Some(prev_idx)) if prev_idx < self.layers.len() => {
                    std::iter::once(prev_idx)
                        .chain((0..self.layers.len()).filter(|&i| i != prev_idx))
                        .collect()
                }
                _ => (0..self.layers.len()).collect(),
            };

            let hint_img = prev_game_pos.map(|(gx, gy)| self.coord.game_to_image(gx, gy));
            for layer_idx in order {
                let mut pose_fit: Option<MinimapSiftPoseFit> = None;
                for &tol in &[DEFAULT_ANGLE_TOL_U8, 128u8] {
                    if let Some((img_x, img_y)) = hint_img {
                        let block_len = self.layers[layer_idx].match_block_ratio_with_tol::<true>(
                            img_x,
                            img_y,
                            &self.q_pts_buf,
                            &self.q_ang_buf,
                            &self.q_u7_buf,
                            &self.q_norms_buf,
                            tol,
                            &mut self.src_pts_buf,
                            &mut self.dst_pts_buf,
                        );
                        if block_len < 7 {
                            break;
                        }
                    } else {
                        self.layers[layer_idx].match_global_ratio_with_tol::<true>(
                            &self.q_pts_buf,
                            &self.q_ang_buf,
                            &self.q_u7_buf,
                            &self.q_norms_buf,
                            tol,
                            &mut self.src_pts_buf,
                            &mut self.dst_pts_buf,
                        );
                    }
                    if let Some(fit) = solve_minimap_sift_pose(
                        &self.src_pts_buf,
                        &self.dst_pts_buf,
                        SIFT_QUERY_SIZE as f32,
                        self.coord,
                        3.0,
                    ) {
                        pose_fit = Some(fit);
                        break;
                    }
                }

                if let Some(fit) = pose_fit {
                    let floor = self.layers[layer_idx].floor;
                    self.prev_layer_idx = Some(layer_idx);
                    let char_angle = Self::compute_char_angle_from_mat(minimap_bgr)?;
                    return Ok(Some(MiniMapPoseOutput {
                        base: MiniMapMatchOutput {
                            game_x: fit.game_x,
                            game_y: fit.game_y,
                            confidence: fit.confidence,
                            floor,
                            camera_angle: cam_angle,
                            camera_confidence: cam_conf,
                            used_camera_prior: false,
                        },
                        map_scale: fit.map_scale,
                        map_rotation_deg: fit.map_rotation_deg,
                        character_angle: char_angle,
                    }));
                }
            }
        }

        // SIFT 未命中时，若存在局部提示且查询具备高对比度与足够关键点特征，执行 Fourier-Mellin 局部旋转/缩放救援
        if let Some(prev) = prev_game_pos
            && prev_is_surface
            && max_stddev >= 14.0
            && self.q_pts_buf.len() >= 18
            && let Some((gx, gy, conf, map_scale, map_rot)) =
                self.rescue_local_256_fm(&mask, prev)?
        {
            if let Some(surface_idx) = self.layers.iter().position(|l| l.floor == 0) {
                self.prev_layer_idx = Some(surface_idx);
            }
            let char_angle = Self::compute_char_angle_from_mat(minimap_bgr)?;
            return Ok(Some(MiniMapPoseOutput {
                base: MiniMapMatchOutput {
                    game_x: gx,
                    game_y: gy,
                    confidence: conf,
                    floor: 0,
                    camera_angle: cam_angle,
                    camera_confidence: cam_conf,
                    used_camera_prior: false,
                },
                map_scale,
                map_rotation_deg: map_rot,
                character_angle: char_angle,
            }));
        }

        tracing::debug!(
            target: "bgi::vision",
            kps = self.query_kps_buf.len(),
            src_pts = self.src_pts_buf.len(),
            cam_angle,
            cam_conf,
            "locate_pose missed"
        );
        Ok(None)
    }

    pub(crate) fn locate_baseline(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        if let Some((px, py)) = prev_game_pos
            && (!px.is_finite() || !py.is_finite() || px.abs() > 1e6 || py.abs() > 1e6)
        {
            return Ok(None);
        }
        self.ensure_loaded()?;
        let (mini_bgr, mask, cam_angle, cam_conf) =
            self.preprocessor.get_minimap_and_mask(minimap_bgr)?;

        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if max_stddev < 4.0 {
            return Ok(None);
        }

        imgproc::cvt_color(
            &mini_bgr,
            &mut self.mini_gray_buf,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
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
        for layer_idx in order {
            let matched = if let Some((img_x, img_y)) = hint_img {
                let mut block_len = self.layers[layer_idx].match_block_ratio_with_tol::<false>(
                    img_x,
                    img_y,
                    &self.q_pts_buf,
                    &self.q_ang_buf,
                    &self.q_u7_buf,
                    &self.q_norms_buf,
                    DEFAULT_ANGLE_TOL_U8,
                    &mut self.src_pts_buf,
                    &mut self.dst_pts_buf,
                );
                if block_len >= 7 && self.src_pts_buf.len() < 7 {
                    block_len = self.layers[layer_idx].match_block_ratio_with_tol::<false>(
                        img_x,
                        img_y,
                        &self.q_pts_buf,
                        &self.q_ang_buf,
                        &self.q_u7_buf,
                        &self.q_norms_buf,
                        128,
                        &mut self.src_pts_buf,
                        &mut self.dst_pts_buf,
                    );
                }
                if block_len < 7 {
                    None
                } else {
                    solve_minimap_sift_fit_baseline(
                        &self.src_pts_buf,
                        &self.dst_pts_buf,
                        SIFT_QUERY_SIZE as f32,
                        self.coord,
                        3.0,
                    )
                }
            } else {
                self.layers[layer_idx].match_global_ratio_with_tol::<false>(
                    &self.q_pts_buf,
                    &self.q_ang_buf,
                    &self.q_u7_buf,
                    &self.q_norms_buf,
                    DEFAULT_ANGLE_TOL_U8,
                    &mut self.src_pts_buf,
                    &mut self.dst_pts_buf,
                );
                if self.src_pts_buf.len() < 7 {
                    self.layers[layer_idx].match_global_ratio_with_tol::<false>(
                        &self.q_pts_buf,
                        &self.q_ang_buf,
                        &self.q_u7_buf,
                        &self.q_norms_buf,
                        128,
                        &mut self.src_pts_buf,
                        &mut self.dst_pts_buf,
                    );
                }
                solve_minimap_sift_fit_baseline(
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

        Ok(None)
    }
}

pub(super) struct MinimapSiftPoseFit {
    pub(super) game_x: f32,
    pub(super) game_y: f32,
    pub(super) confidence: f64,
    #[allow(dead_code)]
    pub(super) sim: Similarity2D,
    pub(super) map_scale: f32,
    pub(super) map_rotation_deg: f32,
}

pub(super) fn solve_minimap_sift_pose(
    src_pts: &[(f64, f64)],
    dst_pts: &[(f64, f64)],
    query_size: f32,
    coord: TeyvatCoordTransform,
    reproj_thresh: f64,
) -> Option<MinimapSiftPoseFit> {
    let good_count = src_pts.len();
    if good_count < 7 {
        return None;
    }

    let scale_min = 40.0 * (coord.block_scale_to_1024 as f64) / (query_size as f64);
    let scale_max = 800.0 * (coord.block_scale_to_1024 as f64) / (query_size as f64);
    let fit = fit_similarity_ransac(
        src_pts,
        dst_pts,
        reproj_thresh,
        (scale_min * 0.85, scale_max * 1.15),
        None,
    )?;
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

    let (center_img_x, center_img_y) =
        fit.map_point(query_size as f64 * 0.5, query_size as f64 * 0.5);
    let (center_x, center_y) =
        coord.image_to_game(center_img_x as f32, center_img_y as f32);
    if !center_x.is_finite() || !center_y.is_finite() {
        tracing::debug!(target: "bgi::vision", inliers, "minimap SIFT fit rejected: non-finite center");
        return None;
    }

    // 旋转不变世界跨度验证（确保旋转 30°/45°/90° 的有效匹配不被轴对齐跨度误杀）
    let world_span = fit.scale * (query_size as f64) / (coord.block_scale_to_1024 as f64);
    if !world_span.is_finite() || !(40.0..=800.0).contains(&world_span) {
        tracing::debug!(
            target: "bgi::vision",
            inliers,
            world_span,
            "minimap SIFT fit rejected: rotation-invariant world span out of bounds"
        );
        return None;
    }

    let ratio_conf = (inliers as f64) / (good_count as f64);
    let count_bonus = ((inliers.saturating_sub(4)) as f64 / 20.0).min(1.0);
    let confidence = (0.74 + 0.15 * count_bonus + 0.10 * ratio_conf).clamp(0.74, 0.99);
    let map_scale = (260.0 / world_span) as f32;
    let map_rotation_deg = wrap_angle_deg_signed(fit.rotation_deg());
    Some(MinimapSiftPoseFit {
        game_x: center_x,
        game_y: center_y,
        confidence,
        sim: fit,
        map_scale,
        map_rotation_deg,
    })
}

pub(super) fn solve_minimap_sift_fit(
    src_pts: &[(f64, f64)],
    dst_pts: &[(f64, f64)],
    query_size: f32,
    coord: TeyvatCoordTransform,
    reproj_thresh: f64,
) -> Option<(f32, f32, f64)> {
    solve_minimap_sift_pose(src_pts, dst_pts, query_size, coord, reproj_thresh)
        .map(|p| (p.game_x, p.game_y, p.confidence))
}

fn solve_minimap_sift_fit_baseline(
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
    let fit = fit_translation_scale_ransac(src_pts, dst_pts, reproj_thresh)?;
    let inliers = fit.inliers;
    if inliers < 4 {
        return None;
    }

    let p_tl = fit.map_point(0.0, 0.0);
    let p_center = fit.map_point(query_size as f64 * 0.5, query_size as f64 * 0.5);
    let p_br = fit.map_point(query_size as f64, query_size as f64);

    let (tl_x, tl_y) = coord.image_to_game(p_tl.x, p_tl.y);
    let (center_x, center_y) = coord.image_to_game(p_center.x, p_center.y);
    let (br_x, br_y) = coord.image_to_game(p_br.x, p_br.y);
    if !center_x.is_finite() || !center_y.is_finite() {
        return None;
    }
    let span_x = (tl_x - br_x).abs();
    let span_y = (tl_y - br_y).abs();
    if !(40.0..=800.0).contains(&span_x) || !(40.0..=800.0).contains(&span_y) {
        return None;
    }

    let ratio_conf = (inliers as f64) / (good_count as f64);
    let count_bonus = ((inliers.saturating_sub(4)) as f64 / 20.0).min(1.0);
    let confidence = (0.74 + 0.15 * count_bonus + 0.10 * ratio_conf).clamp(0.74, 0.99);
    Some((center_x, center_y, confidence))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::prelude::MatTraitManual;

    #[test]
    fn solve_minimap_sift_pose_accepts_arbitrary_rotation_and_computes_scale() {
        let coord = TeyvatCoordTransform::default();
        // 156px query -> 2048-level 地图（scale=3.3333 -> world_span=260, map_scale=1.0），旋转 45°
        let fit_gt = Similarity2D {
            tx: 10500.0,
            ty: 8200.0,
            scale: 520.0 / 156.0,
            rotation_rad: 45.0_f64.to_radians(),
            inliers: 0,
        };
        let mut src = Vec::new();
        let mut dst = Vec::new();
        for i in 0..16 {
            let x = 20.0 + ((i % 4) as f64) * 35.0;
            let y = 20.0 + ((i / 4) as f64) * 35.0;
            src.push((x, y));
            dst.push(fit_gt.map_point(x, y));
        }
        let pose = solve_minimap_sift_pose(&src, &dst, 156.0, coord, 3.0)
            .expect("rotated 45 deg minimap SIFT fit should succeed");
        assert!((pose.map_scale - 1.0).abs() < 1e-3);
        assert!((pose.map_rotation_deg - 45.0).abs() < 1e-2);

        // 90° 旋转 + 1.25x 放大（world_span = 260 / 1.25 = 208）
        let fit_90 = Similarity2D {
            tx: 10500.0,
            ty: 8200.0,
            scale: (520.0 / 1.25) / 156.0,
            rotation_rad: 90.0_f64.to_radians(),
            inliers: 0,
        };
        let dst_90: Vec<(f64, f64)> = src.iter().map(|&(x, y)| fit_90.map_point(x, y)).collect();
        let pose_90 = solve_minimap_sift_pose(&src, &dst_90, 156.0, coord, 3.0)
            .expect("rotated 90 deg scaled minimap SIFT fit should succeed");
        assert!((pose_90.map_scale - 1.25).abs() < 1e-3);
        assert!((pose_90.map_rotation_deg - 90.0).abs() < 1e-2);
    }

    #[test]
    fn locate_pose_view_matches_rotated_and_tracked_real_assets_if_present() {
        let dir = crate::assets::teyvat_map_dir_override().unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("assets")
                .join("Map")
                .join("Teyvat")
        });
        let mapback1 = dir.join("MapBack_1_gray.webp");
        if !dir.join("Teyvat_0_2048_SIFT.kp.bin").is_file() || !mapback1.is_file() {
            return;
        }
        let mut localizer = MiniMapSiftLocalizer::new(&dir).unwrap();
        localizer.ensure_loaded().unwrap();

        let full_gray = imread(&*mapback1.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
        let crop_x = 2000.min((full_gray.cols() - 360).max(0));
        let crop_y = 3000.min((full_gray.rows() - 360).max(0));
        let scale_x = full_gray.cols() as f32 / 1024.0;
        let world_per_px = 5.0 / scale_x;
        let expected_x = 7168.0 - (crop_x as f32 + 130.0) * world_per_px;
        let expected_y = 6144.0 - (crop_y as f32 + 130.0) * world_per_px;

        let roi = Mat::roi(&full_gray, core::Rect::new(crop_x, crop_y, 260, 260)).unwrap();
        let mut roi_bgr = Mat::default();
        imgproc::cvt_color(
            &roi,
            &mut roi_bgr,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut mini_156 = Mat::default();
        imgproc::resize(
            &roi_bgr,
            &mut mini_156,
            Size::new(156, 156),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut canvas_212 =
            Mat::new_rows_cols_with_default(212, 212, core::CV_8UC3, opencv::core::Scalar::all(0.0))
                .unwrap();
        {
            // 叠加与 MiniMapPreprocessor 互逆的 0° 白色视角扇区，模拟真实小地图捕获
            let d = mini_156.data_bytes_mut().unwrap();
            for y in 0..156usize {
                for x in 0..156usize {
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let r = dx.hypot(dy);
                    let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                    let diff = ((ang - 0.0 + 540.0).rem_euclid(360.0) - 180.0).abs();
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
            let mut center_roi =
                Mat::roi_mut(&mut canvas_212, core::Rect::new(28, 28, 156, 156)).unwrap();
            mini_156.copy_to(&mut center_roi).unwrap();
        }
        let view = crate::ImageView::try_new(
            canvas_212.data_bytes().unwrap(),
            212,
            212,
            canvas_212.mat_step()[0],
            crate::ImageFormat::Bgr24,
        )
        .unwrap();

        let base_hit = localizer
            .locate_baseline_view(view, Some((expected_x + 20.0, expected_y - 20.0)))
            .unwrap()
            .expect("baseline local SIFT match");
        let pose_hit = localizer
            .locate_pose_view(view, Some((expected_x + 20.0, expected_y - 20.0)))
            .unwrap()
            .expect("new fast-track pose match");
        assert!(
            (pose_hit.base.game_x - expected_x).abs() < 4.0
                && (pose_hit.base.game_y - expected_y).abs() < 4.0,
            "expected ({expected_x}, {expected_y}), got ({}, {})",
            pose_hit.base.game_x,
            pose_hit.base.game_y
        );
        assert!(
            (base_hit.game_x - expected_x).abs() < 4.0
                && (base_hit.game_y - expected_y).abs() < 4.0
        );
        assert!((pose_hit.map_scale - 1.0).abs() < 0.08, "scale={}", pose_hit.map_scale);
        assert!(pose_hit.map_rotation_deg.abs() < 3.0, "rot={}", pose_hit.map_rotation_deg);

        // 旋转 35° 的 212×212 裁切（先旋转地形再在屏幕空间叠加 0° 白色视角扇区，模拟真实旋转小地图）
        let roi_big = Mat::roi(
            &full_gray,
            core::Rect::new(crop_x - 70, crop_y - 70, 400, 400),
        )
        .unwrap();
        let mut roi_big_bgr = Mat::default();
        imgproc::cvt_color(
            &roi_big,
            &mut roi_big_bgr,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let theta = 35.0_f64.to_radians();
        let (sin_t, cos_t) = theta.sin_cos();
        let cx = 200.0f64;
        let cy = 200.0f64;
        let affine_vals: [f64; 6] = [
            cos_t,
            sin_t,
            (1.0 - cos_t) * cx - sin_t * cy,
            -sin_t,
            cos_t,
            sin_t * cx + (1.0 - cos_t) * cy,
        ];
        let rot_mat = Mat::from_slice(&affine_vals)
            .unwrap()
            .reshape(1, 2)
            .unwrap()
            .try_clone()
            .unwrap();
        let mut rot_big = Mat::default();
        imgproc::warp_affine(
            &roi_big_bgr,
            &mut rot_big,
            &rot_mat,
            Size::new(400, 400),
            imgproc::INTER_LINEAR,
            core::BORDER_CONSTANT,
            opencv::core::Scalar::all(0.0),
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let rot_crop = Mat::roi(&rot_big, core::Rect::new(70, 70, 260, 260)).unwrap();
        let mut rot_156 = Mat::default();
        imgproc::resize(
            &rot_crop,
            &mut rot_156,
            Size::new(156, 156),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        {
            let d = rot_156.data_bytes_mut().unwrap();
            for y in 0..156usize {
                for x in 0..156usize {
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let r = dx.hypot(dy);
                    let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                    let diff = ((ang - 0.0 + 540.0).rem_euclid(360.0) - 180.0).abs();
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
        let mut rotated_212 =
            Mat::new_rows_cols_with_default(212, 212, core::CV_8UC3, opencv::core::Scalar::all(0.0))
                .unwrap();
        {
            let mut center_roi =
                Mat::roi_mut(&mut rotated_212, core::Rect::new(28, 28, 156, 156)).unwrap();
            rot_156.copy_to(&mut center_roi).unwrap();
        }
        let rot_view = crate::ImageView::try_new(
            rotated_212.data_bytes().unwrap(),
            212,
            212,
            rotated_212.mat_step()[0],
            crate::ImageFormat::Bgr24,
        )
        .unwrap();
        let rot_pose = localizer
            .locate_pose_view(rot_view, Some((expected_x + 15.0, expected_y - 15.0)))
            .unwrap()
            .expect("rotated 35 deg minimap SIFT pose match");
        assert!(
            (rot_pose.base.game_x - expected_x).abs() < 5.0
                && (rot_pose.base.game_y - expected_y).abs() < 5.0,
            "rot pose pos=({}, {}) expected=({expected_x}, {expected_y})",
            rot_pose.base.game_x,
            rot_pose.base.game_y
        );
        assert!(
            crate::math_loc::shortest_angle_diff_deg(rot_pose.map_rotation_deg, 35.0).abs() < 5.0,
            "expected +35.0 deg, got rot={}",
            rot_pose.map_rotation_deg
        );
    }

    #[test]
    fn rejects_non_finite_and_extreme_prev_game_pos_without_panic() {
        let dir = std::env::temp_dir().join(format!(
            "bgi_cv_minimap_sift_nonfinite_prev_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let kp_path = dir.join("Teyvat_0_2048_SIFT.kp.bin");
        let desc_path = dir.join("Teyvat_0_2048_SIFT.mat.png");
        // 写入空/最小 2048 SIFT 资产（不依赖外部磁盘资源即可稳定覆盖所有输入路径）
        // 实际若磁盘有真实资产，亦可同时测真实分支；此处直接构造 MiniMapSiftLocalizer 并注入 1 个合成层
        let mut localizer = MiniMapSiftLocalizer::new(&dir).unwrap();
        let pts = (0..16)
            .map(|i| [2048.0 + ((i % 4) as f32) * 32.0, 2048.0 + ((i / 4) as f32) * 32.0])
            .collect::<Vec<_>>();
        let angles = vec![0u8; 16];
        let u7 = vec![[1u8; SIFT_DIM]; 16];
        let norms = vec![SIFT_DIM as u32; 16];
        let layer = MiniMapSiftLayer::from_u7_features(
            0,
            pts,
            angles,
            u7,
            norms,
            TEYVAT_MAP_ROWS,
            TEYVAT_MAP_COLS,
            TEYVAT_BLOCK_WIDTH_2048,
        )
        .unwrap();
        localizer.layers.push(layer);
        localizer.prev_layer_idx = Some(0);

        let mut minimap = Mat::new_rows_cols_with_default(
            212,
            212,
            core::CV_8UC3,
            opencv::core::Scalar::all(80.0),
        )
        .unwrap();
        {
            let d = minimap.data_bytes_mut().unwrap();
            for y in 0..212usize {
                for x in 0..212usize {
                    let p = (y * 212 + x) * 3;
                    let v = (((x * 17 + y * 31) % 113) + 60) as u8;
                    d[p] = v;
                    d[p + 1] = v.wrapping_add(15);
                    d[p + 2] = v.wrapping_add(30);
                }
            }
        }
        let view = crate::ImageView::try_new(
            minimap.data_bytes().unwrap(),
            212,
            212,
            minimap.mat_step()[0],
            crate::ImageFormat::Bgr24,
        )
        .unwrap();

        for bad_pos in [
            (f32::INFINITY, 0.0),
            (f32::NAN, f32::NEG_INFINITY),
            (1e9, -1e9),
        ] {
            assert!(
                localizer.locate_pose_view(view, Some(bad_pos)).unwrap().is_none(),
                "locate_pose_view must safely return Ok(None) for {bad_pos:?}"
            );
            assert!(
                localizer
                    .locate_baseline_view(view, Some(bad_pos))
                    .unwrap()
                    .is_none(),
                "locate_baseline_view must safely return Ok(None) for {bad_pos:?}"
            );
        }

        let _ = (kp_path, desc_path);
        let _ = fs::remove_dir_all(&dir);
    }
}
