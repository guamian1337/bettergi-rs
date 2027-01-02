//! 零 `unsafe` 二级分层 IVF (`H-IVF`) RootSIFT `u7` + 正北方向角预过滤检索核。
//!
//! 用于替代 OpenCV `FlannBasedMatcher`：在提瓦特大地图 (`42,311` 点) 上将常驻内存从
//! `~72.7 MiB` 压降至 `~5.7 MiB` (-92%)，建库从 `~312 ms` 降至 `~31 ms`，单帧匹配降至
//! `~1–2 ms` 且无任何 `unsafe` 代码或第三方依赖。

#![forbid(unsafe_code)]

use std::sync::LazyLock;
use std::thread;

pub const SIFT_DIM: usize = 128;

/// `±30.9°` 对应的 `u8` 环状角差阈值 (`256 == 360°`)。
pub const DEFAULT_ANGLE_TOL_U8: u8 = 22;

#[derive(Clone, Copy)]
struct Top2 {
    d0: u32,
    idx0: u32,
    d1: u32,
}

impl Default for Top2 {
    #[inline]
    fn default() -> Self {
        Self {
            d0: u32::MAX,
            idx0: 0,
            d1: u32::MAX,
        }
    }
}

impl Top2 {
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
pub fn angle_deg_to_u8(angle_deg: f32) -> u8 {
    if !angle_deg.is_finite() || angle_deg < 0.0 {
        return 0;
    }
    let norm = angle_deg.rem_euclid(360.0);
    ((norm * (256.0 / 360.0)).round() as i32).rem_euclid(256) as u8
}

#[inline(always)]
pub fn circ_dist_u8(a: u8, b: u8) -> u8 {
    let d = a.wrapping_sub(b);
    d.min(d.wrapping_neg())
}

/// 生成 `sqrt(v / 255.0) * 127.0` 查表，将 OpenCV 原始 SIFT `u8` 描述子近似映射到 RootSIFT `u7`。
pub fn make_u7_lut() -> [u8; 256] {
    let mut lut = [0u8; 256];
    let mut v = 0usize;
    while v < 256 {
        lut[v] = ((v as f32 / 255.0).sqrt() * 127.0).round() as u8;
        v += 1;
    }
    lut
}

static U7_LUT: LazyLock<[u8; 256]> = LazyLock::new(make_u7_lut);

/// 将扁平 `N × 128` 原始 `u8` 描述子量化为 `u7` 向量及其 L2 平方模长。
pub fn quantize_u8_rows_to_u7(raw: &[u8]) -> (Vec<[u8; SIFT_DIM]>, Vec<u32>) {
    let lut = &*U7_LUT;
    let n = raw.len() / SIFT_DIM;
    let mut out = Vec::with_capacity(n);
    let mut norms = Vec::with_capacity(n);
    for src in raw.chunks_exact(SIFT_DIM) {
        let mut row = [0u8; SIFT_DIM];
        let mut s = 0u32;
        for (dst, &b) in row.iter_mut().zip(src.iter()) {
            let v = lut[b as usize];
            *dst = v;
            s += (v as u32) * (v as u32);
        }
        out.push(row);
        norms.push(s);
    }
    (out, norms)
}

/// 将 OpenCV `SIFT::detect_and_compute` 输出的 `f32` 描述子 (`0..=255`) 量化到复用缓冲中。
pub fn quantize_f32_rows_to_u7_into(
    raw: &[f32],
    out: &mut Vec<[u8; SIFT_DIM]>,
    norms: &mut Vec<u32>,
) {
    let lut = &*U7_LUT;
    let n = raw.len() / SIFT_DIM;
    out.clear();
    norms.clear();
    out.reserve(n);
    norms.reserve(n);
    for src in raw.chunks_exact(SIFT_DIM) {
        let mut row = [0u8; SIFT_DIM];
        let mut s = 0u32;
        for (dst, &f) in row.iter_mut().zip(src.iter()) {
            let clamped = f.clamp(0.0, 255.0).round() as usize;
            let v = lut[clamped];
            *dst = v;
            s += (v as u32) * (v as u32);
        }
        out.push(row);
        norms.push(s);
    }
}

/// 将 OpenCV `SIFT::detect_and_compute` 输出的 `f32` 描述子 (`0..=255`) 量化为 `u7` 向量与平方模长。
pub fn quantize_f32_rows_to_u7(raw: &[f32]) -> (Vec<[u8; SIFT_DIM]>, Vec<u32>) {
    let mut out = Vec::new();
    let mut norms = Vec::new();
    quantize_f32_rows_to_u7_into(raw, &mut out, &mut norms);
    (out, norms)
}

/// 128 维 `u8` 点积核：复用 `math_loc::zncc_kernel::dot_128_u32`（AVX2 加速，安全支持全范围 `0..=255`）。
#[allow(dead_code)]
#[inline(always)]
pub fn dot_128_u32(a: &[u8; SIFT_DIM], b: &[u8; SIFT_DIM]) -> u32 {
    crate::math_loc::zncc_kernel::dot_128_u32(a, b)
}

/// 128 维 RootSIFT `u7`（元素值 `<= 127`）高速点积核：复用 AVX2 `_mm256_maddubs_epi16`（零 `unsafe`）。
#[inline(always)]
fn dot_128_u7(a: &[u8; SIFT_DIM], b: &[u8; SIFT_DIM]) -> u32 {
    debug_assert!(a.iter().all(|&v| v <= 127) && b.iter().all(|&v| v <= 127));
    crate::math_loc::zncc_kernel::dot_128_u7_u32(a, b)
}

fn kmeans_small(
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
        let idx = (c * n) / k;
        let clamped = idx.min(n - 1);
        cents[c] = samples[clamped];
        cnorms[c] = sample_norms[clamped];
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
                let d = (sn + cnorms[c]).saturating_sub(dot_128_u7(sv, &cents[c]) << 1);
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

/// 二级分层 IVF 索引 (`K1 × K2`)，按二级聚类连续重排点位、角度与 `u7` 描述子以最大化缓存局部性。
pub struct HIvfIndex {
    k1: usize,
    k2: usize,
    coarse: Vec<[u8; SIFT_DIM]>,
    coarse_norms: Vec<u32>,
    fine: Vec<[u8; SIFT_DIM]>,
    fine_norms: Vec<u32>,
    offsets: Vec<usize>,
    perm_pts: Vec<[f32; 2]>,
    perm_ang: Vec<u8>,
    perm_desc: Vec<[u8; SIFT_DIM]>,
    perm_norms: Vec<u32>,
}

impl HIvfIndex {
    pub fn build(
        pts: &[[f32; 2]],
        angles: &[u8],
        raw_desc_u8: &[u8],
        k1: usize,
        k2: usize,
    ) -> Self {
        let n = pts.len();
        assert_eq!(angles.len(), n);
        assert_eq!(raw_desc_u8.len(), n * SIFT_DIM);
        let (desc, norms) = quantize_u8_rows_to_u7(raw_desc_u8);
        Self::build_from_u7(pts, angles, desc, norms, k1, k2)
    }

    pub fn build_from_u7(
        pts: &[[f32; 2]],
        angles: &[u8],
        desc: Vec<[u8; SIFT_DIM]>,
        norms: Vec<u32>,
        k1: usize,
        k2: usize,
    ) -> Self {
        let n = pts.len();
        assert_eq!(angles.len(), n);
        assert_eq!(desc.len(), n);
        assert_eq!(norms.len(), n);
        let k1 = k1.max(1).min(n.max(1));
        let k2 = k2.max(1);
        assert!(
            k1 <= u16::MAX as usize && k1.checked_mul(k2).is_some_and(|t| t <= u16::MAX as usize),
            "HIvfIndex label count k1*k2 must fit in u16 (k1={k1}, k2={k2})"
        );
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
                perm_pts: Vec::new(),
                perm_ang: Vec::new(),
                perm_desc: Vec::new(),
                perm_norms: Vec::new(),
            };
        }

        // 1. 粗聚类 K1 (最多 8192 均匀采样点，6 轮迭代)
        let s1_n = 8192.min(n);
        let step1 = (n / s1_n).max(1);
        let s1: Vec<[u8; SIFT_DIM]> = (0..s1_n).map(|i| desc[(i * step1) % n]).collect();
        let s1n: Vec<u32> = (0..s1_n).map(|i| norms[(i * step1) % n]).collect();
        let (coarse, coarse_norms) = kmeans_small(&s1, &s1n, k1, 6);

        // 2. 并行分配全部 N 个向量到 K1 粗桶
        let mut c1_labels = vec![0u16; n];
        let chunk = n.div_ceil(threads);
        thread::scope(|sc| {
            for (t, slice) in c1_labels.chunks_mut(chunk).enumerate() {
                let start = t * chunk;
                let c_ref = &coarse;
                let cn_ref = &coarse_norms;
                let d_ref = &desc;
                let n_ref = &norms;
                sc.spawn(move || {
                    for (i, lab) in slice.iter_mut().enumerate() {
                        let gi = start + i;
                        let v = &d_ref[gi];
                        let vn = n_ref[gi];
                        let mut bd = u32::MAX;
                        let mut bc = 0u16;
                        for c in 0..k1 {
                            let d = (vn + cn_ref[c]).saturating_sub(dot_128_u7(v, &c_ref[c]) << 1);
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

        // 3. 每个粗桶内部并行训练 K2 细聚类并分配
        let total_fine = k1 * k2;
        let mut fine = vec![[0u8; SIFT_DIM]; total_fine];
        let mut fine_norms = vec![0u32; total_fine];
        let mut fine_labels = vec![0u16; n];

        let cell_results: Vec<(usize, Vec<[u8; SIFT_DIM]>, Vec<u32>, Vec<(u32, u16)>)> =
            thread::scope(|sc| {
                let mut hs = Vec::with_capacity(threads);
                for t in 0..threads {
                    let b_ref = &c1_buckets;
                    let d_ref = &desc;
                    let n_ref = &norms;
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
                            let (fc, fcn) = kmeans_small(&sm, &smn, k2, 5);
                            let mut assigns = Vec::with_capacity(list.len());
                            let fbase = (c1 * k2) as u16;
                            for &gi in list {
                                let v = &d_ref[gi as usize];
                                let vn = n_ref[gi as usize];
                                let mut bd = u32::MAX;
                                let mut bc = 0u16;
                                for c2 in 0..k2 {
                                    let d = (vn + fcn[c2])
                                        .saturating_sub(dot_128_u7(v, &fc[c2]) << 1);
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
                    .flat_map(|h| h.join().expect("H-IVF build worker panicked"))
                    .collect()
            });

        for (c1, fc, fcn, assigns) in cell_results {
            fine[c1 * k2..(c1 + 1) * k2].copy_from_slice(&fc);
            fine_norms[c1 * k2..(c1 + 1) * k2].copy_from_slice(&fcn);
            for (gi, fl) in assigns {
                fine_labels[gi as usize] = fl;
            }
        }

        // 4. 按细桶重排为连续数组，并在每个细桶内按方向角升序排列以便查询时二分裁剪角度区间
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
        let mut perm_pts = Vec::with_capacity(n);
        let mut perm_ang = Vec::with_capacity(n);
        let mut perm_desc = Vec::with_capacity(n);
        let mut perm_norms = Vec::with_capacity(n);
        for gi in bucket_order {
            let i = gi as usize;
            perm_pts.push(pts[i]);
            perm_ang.push(angles[i]);
            perm_desc.push(desc[i]);
            perm_norms.push(norms[i]);
        }

        Self {
            k1,
            k2,
            coarse,
            coarse_norms,
            fine,
            fine_norms,
            offsets,
            perm_pts,
            perm_ang,
            perm_desc,
            perm_norms,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.perm_pts.len()
    }

    /// 针对单个查询向量执行 2-NN 检索（带可选正北方向角预过滤 `max_angle_diff_u8`）。
    fn search_one(
        &self,
        q: &[u8; SIFT_DIM],
        qn: u32,
        q_ang: u8,
        nprobe1: usize,
        nprobe2: usize,
        max_angle_diff_u8: u8,
        c1_buf: &mut Vec<(u32, usize)>,
        c2_buf: &mut Vec<(u32, usize)>,
    ) -> Top2 {
        if self.k1 == 0 || self.k2 == 0 {
            return Top2::default();
        }
        let np1 = nprobe1.min(self.k1);
        c1_buf.clear();
        for c1 in 0..self.k1 {
            let d = (qn + self.coarse_norms[c1]).saturating_sub(dot_128_u7(q, &self.coarse[c1]) << 1);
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
                let d =
                    (qn + self.fine_norms[fc]).saturating_sub(dot_128_u7(q, &self.fine[fc]) << 1);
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
        let mut top2 = Top2::default();
        for &(_, fc) in &c2_buf[..np2] {
            let s = self.offsets[fc];
            let e = self.offsets[fc + 1];
            let len = e - s;
            if !use_angle {
                Self::scan_no_angle(
                    q,
                    qn,
                    s,
                    &self.perm_desc[s..e],
                    &self.perm_norms[s..e],
                    &mut top2,
                );
            } else if len < 16 {
                let angs = &self.perm_ang[s..e];
                let descs = &self.perm_desc[s..e];
                let norms = &self.perm_norms[s..e];
                for ((k, &ang), (desc, &norm)) in
                    angs.iter().enumerate().zip(descs.iter().zip(norms.iter()))
                {
                    if circ_dist_u8(q_ang, ang) > max_angle_diff_u8 {
                        continue;
                    }
                    let d = (qn + norm).saturating_sub(dot_128_u7(q, desc) << 1);
                    top2.push(d, (s + k) as u32);
                }
            } else {
                let angs = &self.perm_ang[s..e];
                if lo <= hi {
                    let r0 = angs.partition_point(|&a| a < lo);
                    let r1 = r0 + angs[r0..].partition_point(|&a| a <= hi);
                    if r0 < r1 {
                        let base = s + r0;
                        let end = s + r1;
                        Self::scan_no_angle(
                            q,
                            qn,
                            base,
                            &self.perm_desc[base..end],
                            &self.perm_norms[base..end],
                            &mut top2,
                        );
                    }
                } else {
                    let r_hi = angs.partition_point(|&a| a <= hi);
                    if r_hi > 0 {
                        let end = s + r_hi;
                        Self::scan_no_angle(
                            q,
                            qn,
                            s,
                            &self.perm_desc[s..end],
                            &self.perm_norms[s..end],
                            &mut top2,
                        );
                    }
                    let r_lo = r_hi + angs[r_hi..].partition_point(|&a| a < lo);
                    if r_lo < len {
                        let base = s + r_lo;
                        Self::scan_no_angle(
                            q,
                            qn,
                            base,
                            &self.perm_desc[base..e],
                            &self.perm_norms[base..e],
                            &mut top2,
                        );
                    }
                }
            }
        }
        top2
    }

    #[inline(always)]
    fn scan_no_angle(
        q: &[u8; SIFT_DIM],
        qn: u32,
        base_idx: usize,
        descs: &[[u8; SIFT_DIM]],
        norms: &[u32],
        top2: &mut Top2,
    ) {
        for (k, (desc, &norm)) in descs.iter().zip(norms.iter()).enumerate() {
            let d = (qn + norm).saturating_sub(dot_128_u7(q, desc) << 1);
            top2.push(d, (base_idx + k) as u32);
        }
    }

    /// 批量执行 Lowe's Ratio Test（`d0^2 * ratio_den < d1^2 * ratio_num`，默认 `0.75^2 = 9/16`），
    /// 返回通过比值检验的 `(query_pt, train_pt)` 匹配对。
    pub fn match_ratio(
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
        assert_eq!(query_pts.len(), query_u7.len());
        assert_eq!(query_angles.len(), query_u7.len());
        assert_eq!(query_norms.len(), query_u7.len());
        out_src.clear();
        out_dst.clear();
        let mut c1_buf = Vec::with_capacity(self.k1);
        let mut c2_buf = Vec::with_capacity(nprobe1 * self.k2);
        for i in 0..query_u7.len() {
            let t2 = self.search_one(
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
                let tp = self.perm_pts[t2.idx0 as usize];
                out_src.push((qp[0] as f64, qp[1] as f64));
                out_dst.push((tp[0] as f64, tp[1] as f64));
            }
        }
    }
}

/// 针对小型局部块（`< 1024` 点）直接执行 `u7` 量化 + 可选方向角预过滤的精确 2-NN 比值检验，
/// 避免构建小型 `HIvfIndex` 或 OpenCV `BFMatcher` 堆分配。
#[allow(clippy::too_many_arguments)]
pub fn match_ratio_brute_u7(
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
        let mut top2 = Top2::default();
        for idx in 0..train_u7.len() {
            if use_angle && circ_dist_u8(q_ang, train_angles[idx]) > max_angle_diff_u8 {
                continue;
            }
            let d = (qn + train_norms[idx])
                .saturating_sub(dot_128_u7(q, &train_u7[idx]) << 1);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angle_and_circ_dist_wrap_correctly() {
        assert_eq!(angle_deg_to_u8(0.0), 0);
        assert_eq!(angle_deg_to_u8(360.0), 0);
        assert_eq!(angle_deg_to_u8(180.0), 128);
        assert_eq!(circ_dist_u8(250, 4), 10);
        assert_eq!(circ_dist_u8(4, 250), 10);
    }

    #[test]
    fn hivf_recovers_exact_synthetic_matches() {
        let n = 512usize;
        let mut pts = Vec::with_capacity(n);
        let mut angles = Vec::with_capacity(n);
        let mut raw = vec![0u8; n * SIFT_DIM];
        let mut rng: u64 = 0x1234_5678_9ABC_DEF0;
        for i in 0..n {
            pts.push([i as f32 * 3.0, i as f32 * 2.0]);
            angles.push((i % 256) as u8);
            for d in 0..SIFT_DIM {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                raw[i * SIFT_DIM + d] = (rng & 0xFF) as u8;
            }
        }
        let idx = HIvfIndex::build(&pts, &angles, &raw, 8, 8);
        assert_eq!(idx.len(), n);

        // Query first 20 vectors with slight noise
        let q_n = 20usize;
        let mut q_raw = raw[..q_n * SIFT_DIM].to_vec();
        for b in &mut q_raw {
            *b = b.saturating_add(1);
        }
        let (q_u7, q_norms) = quantize_u8_rows_to_u7(&q_raw);
        let mut src = Vec::new();
        let mut dst = Vec::new();
        idx.match_ratio(
            &pts[..q_n],
            &angles[..q_n],
            &q_u7,
            &q_norms,
            2,
            8,
            DEFAULT_ANGLE_TOL_U8,
            9,
            16,
            &mut src,
            &mut dst,
        );
        assert!(src.len() >= 18, "expected >=18/20 matches, got {}", src.len());
        for (s, d) in src.iter().zip(dst.iter()) {
            assert!((s.0 - d.0).abs() < 1e-3 && (s.1 - d.1).abs() < 1e-3);
        }
    }

    #[test]
    fn angle_sorted_search_matches_linear_scan_with_wraparound() {
        let n = 1024usize;
        let mut pts = Vec::with_capacity(n);
        let mut angles = Vec::with_capacity(n);
        let mut raw = vec![0u8; n * SIFT_DIM];
        let mut rng: u64 = 0xDEAD_BEEF_CAFE_BABEu64;
        for i in 0..n {
            pts.push([i as f32, (i * 2) as f32]);
            angles.push(((i * 37) % 256) as u8);
            for d in 0..SIFT_DIM {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                raw[i * SIFT_DIM + d] = (rng & 0xFF) as u8;
            }
        }
        let idx = HIvfIndex::build(&pts, &angles, &raw, 4, 4);
        let (u7, norms) = quantize_u8_rows_to_u7(&raw);
        let mut c1_buf = Vec::new();
        let mut c2_buf = Vec::new();

        for &q_ang in &[0u8, 1, 10, 22, 127, 128, 240, 255] {
            for &tol in &[0u8, 5, 22, 64, 127, 128] {
                let got = idx.search_one(
                    &u7[7],
                    norms[7],
                    q_ang,
                    4,
                    16,
                    tol,
                    &mut c1_buf,
                    &mut c2_buf,
                );
                let mut expected = Top2::default();
                for i in 0..idx.len() {
                    if tol < 128 && circ_dist_u8(q_ang, idx.perm_ang[i]) > tol {
                        continue;
                    }
                    let d = (norms[7] + idx.perm_norms[i])
                        .saturating_sub(dot_128_u7(&u7[7], &idx.perm_desc[i]) << 1);
                    expected.push(d, i as u32);
                }
                assert_eq!(got.d0, expected.d0, "q_ang={q_ang} tol={tol}");
                assert_eq!(got.d1, expected.d1, "q_ang={q_ang} tol={tol}");
            }
        }
    }
}
