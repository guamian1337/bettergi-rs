//! 纯 Rust 掩膜 ZNCC 局部窗口直接内核、单遍积分图与 128 维点积加速内核。
//!
//! - [`PackedZnccTemplate`] + [`direct_masked_zncc_window`]：预打包活跃掩膜像素，在 `(2R+1)×(2R+1)`
//!   局部搜索窗口内以纯 Rust AVX2/FMA（含标量回退）直接计算逐通道独立掩膜 ZNCC 并输出亚像素峰值，
//!   全程零堆分配（复用 [`DirectZnccScratch`]）、零 OpenCV `match_template` DFT 调用。
//! - [`compute_integral_u8_into`] + [`box_zncc_accumulate_from_integrals`]：纯 Rust 单遍 `u8 -> (sum, sq_sum)`
//!   积分图与粗匹配方差正则累加器。
//! - [`dot_128_u32`] / [`dot_128_u7_u32`]：运行时 AVX2 加速 128 维整数向量点积核。

use crate::CvError;

/// 平坦区域每像素方差正则化标准差（与 `PreparedZnccTemplate` 一致）。
const FLAT_SIGMA_FLOOR: f64 = 6.0;
/// 认定通道未被饱和截断的最低有效标准差。
const MIN_CHANNEL_STDDEV: f64 = 2.0;
/// 能量加权时单通道标准差软截顶上限。
const WEIGHT_STDDEV_CAP: f64 = 25.0;
/// 多通道（>=2）时单通道最大权重上限。
const MAX_CHANNEL_WEIGHT: f64 = 0.55;

/// 预打包的单通道活跃掩膜模板数据（结构化数组布局以最大化缓存局部性）。
#[derive(Debug, Clone)]
pub struct PackedZnccChannel {
    pub channel_idx: usize,
    pub weight: f32,
    /// 模板内有效像素的水平偏移（`0..width`）。
    pub dx: Vec<u16>,
    /// 模板内有效像素的垂直偏移（`0..height`）。
    pub dy: Vec<u16>,
    /// 单位化零均值（且乘以掩膜权重）模板值。
    pub t_val: Vec<f32>,
    /// 非二值掩膜权重（仅当 `is_binary_mask == false` 时使用，取值 `[0, 1]`）。
    pub m_val: Vec<f32>,
    /// 是否为纯二值掩膜（所有有效像素权重均为 `1.0`）。
    pub is_binary_mask: bool,
}

/// 预打包的逐通道独立掩膜 ZNCC 模板。
#[derive(Debug, Clone)]
pub struct PackedZnccTemplate {
    pub width: usize,
    pub height: usize,
    pub source_channels: usize,
    pub active_channels: Vec<PackedZnccChannel>,
    /// `1.0 / count_non_zero(mask)`。
    pub inv_n: f64,
    /// 单通道方差正则底噪：`N * FLAT_SIGMA_FLOOR^2`。
    pub var_floor_ch: f64,
    /// 零均值单位模板矩阵（供缓存 FFT 全局扫描复用，尺寸 `width * height`）。
    pub unit_planes: Vec<(usize, f32, Vec<f32>)>,
}

/// 计算防污染限幅后的通道能量权重（权重和归一化为 `1.0`）。
pub fn compute_capped_energy_weights(stddevs: &[f64]) -> Vec<f32> {
    let k = stddevs.len();
    if k == 0 {
        return Vec::new();
    }
    if k == 1 {
        return vec![1.0f32];
    }

    let energies: Vec<f64> = stddevs
        .iter()
        .map(|&sd| {
            if sd.is_finite() && sd > 0.0 {
                let capped = sd.min(WEIGHT_STDDEV_CAP);
                capped * capped
            } else {
                0.0
            }
        })
        .collect();
    let energy_sum: f64 = energies.iter().sum();
    if !energy_sum.is_finite() || energy_sum <= 1e-9 {
        return vec![1.0f32 / (k as f32); k];
    }

    let max_w = MAX_CHANNEL_WEIGHT.max(1.0 / (k as f64));
    let mut weights = vec![0.0f64; k];
    let mut capped = vec![false; k];
    let mut remaining_budget = 1.0f64;

    loop {
        let free_energy: f64 = energies
            .iter()
            .enumerate()
            .filter(|&(i, _)| !capped[i])
            .map(|(_, &e)| e)
            .sum();
        let free_count = capped.iter().filter(|&&c| !c).count();
        if free_count == 0 {
            break;
        }
        let budget_before = remaining_budget;
        let mut newly_capped = false;
        for i in 0..k {
            if capped[i] {
                continue;
            }
            let w = if free_energy.is_finite() && free_energy > 1e-12 {
                budget_before * (energies[i] / free_energy)
            } else {
                budget_before / (free_count as f64)
            };
            if w > max_w {
                weights[i] = max_w;
                capped[i] = true;
                remaining_budget = (remaining_budget - max_w).max(0.0);
                newly_capped = true;
            } else {
                weights[i] = w;
            }
        }
        if !newly_capped {
            break;
        }
    }

    let total: f64 = weights.iter().sum();
    if total.is_finite() && total > 1e-12 {
        weights.into_iter().map(|w| (w / total) as f32).collect()
    } else {
        vec![1.0f32 / (k as f32); k]
    }
}

impl PackedZnccTemplate {
    /// 从分离通道的 `u8` 切片和 `u8` 掩膜构造预打包模板。
    pub fn from_u8_channels(
        channels: &[&[u8]],
        width: usize,
        height: usize,
        stride: usize,
        mask: &[u8],
        mask_stride: usize,
    ) -> Result<Option<Self>, CvError> {
        Self::build_internal(channels.len(), width, height, mask, mask_stride, |c, y, x| {
            channels[c][y * stride + x] as f64
        }, |c| channels[c].len() >= (height.saturating_sub(1)) * stride + width)
    }

    /// 从分离通道的 `f32` 切片和 `u8` 掩膜构造预打包模板。
    pub fn from_f32_channels(
        channels: &[&[f32]],
        width: usize,
        height: usize,
        stride: usize,
        mask: &[u8],
        mask_stride: usize,
    ) -> Result<Option<Self>, CvError> {
        Self::build_internal(channels.len(), width, height, mask, mask_stride, |c, y, x| {
            channels[c][y * stride + x] as f64
        }, |c| channels[c].len() >= (height.saturating_sub(1)) * stride + width)
    }

    /// 从紧凑或行步长对齐的 `BGR24` 图像构造 3 通道预打包模板。
    pub fn from_interleaved_bgr(
        bgr: &[u8],
        width: usize,
        height: usize,
        stride_bytes: usize,
        mask: &[u8],
        mask_stride: usize,
    ) -> Result<Option<Self>, CvError> {
        Self::build_internal(
            3,
            width,
            height,
            mask,
            mask_stride,
            |c, y, x| bgr[y * stride_bytes + x * 3 + c] as f64,
            |_| bgr.len() >= (height.saturating_sub(1)) * stride_bytes + width * 3,
        )
    }

    /// 直接从已单位化好的零均值 `f32` 通道矩阵（如 `PreparedZnccTemplate`）打包活跃像素。
    pub fn from_prepared_unit_planes(
        source_channels: usize,
        width: usize,
        height: usize,
        inv_n: f64,
        var_floor_ch: f64,
        mask_f: &[f32],
        mask_stride: usize,
        planes: &[(usize, f32, &[f32], usize)],
    ) -> Result<Option<Self>, CvError> {
        if width == 0 || height == 0 || planes.is_empty() || !inv_n.is_finite() || inv_n <= 0.0 {
            return Ok(None);
        }
        if mask_f.len() < (height - 1) * mask_stride + width {
            return Err(CvError::InvalidImage("掩膜切片长度不足".into()));
        }
        let mut active_coords: Vec<(u16, u16, f32)> = Vec::new();
        let mut is_binary = true;
        for y in 0..height {
            let row = &mask_f[y * mask_stride..y * mask_stride + width];
            for (x, &mv) in row.iter().enumerate() {
                if mv.is_finite() && mv > 0.0 {
                    if (mv - 1.0).abs() > 1e-4 {
                        is_binary = false;
                    }
                    active_coords.push((x as u16, y as u16, mv));
                }
            }
        }
        if active_coords.is_empty() {
            return Ok(None);
        }

        let mut active_channels = Vec::with_capacity(planes.len());
        let mut unit_planes = Vec::with_capacity(planes.len());
        for &(ch_idx, weight, unit, u_stride) in planes {
            if unit.len() < (height - 1) * u_stride + width {
                return Err(CvError::InvalidImage("通道切片长度不足".into()));
            }
            let mut dx = Vec::with_capacity(active_coords.len());
            let mut dy = Vec::with_capacity(active_coords.len());
            let mut t_val = Vec::with_capacity(active_coords.len());
            let mut m_val = Vec::with_capacity(active_coords.len());
            let mut dense = vec![0.0f32; width * height];
            for y in 0..height {
                dense[y * width..(y + 1) * width]
                    .copy_from_slice(&unit[y * u_stride..y * u_stride + width]);
            }
            for &(px, py, mv) in &active_coords {
                let tv = unit[py as usize * u_stride + px as usize];
                if !tv.is_finite() {
                    continue;
                }
                dx.push(px);
                dy.push(py);
                t_val.push(tv);
                if !is_binary {
                    m_val.push(mv);
                }
            }
            if !dx.is_empty() {
                active_channels.push(PackedZnccChannel {
                    channel_idx: ch_idx,
                    weight,
                    dx,
                    dy,
                    t_val,
                    m_val,
                    is_binary_mask: is_binary,
                });
                unit_planes.push((ch_idx, weight, dense));
            }
        }

        if active_channels.is_empty() {
            return Ok(None);
        }

        Ok(Some(Self {
            width,
            height,
            source_channels,
            active_channels,
            inv_n,
            var_floor_ch,
            unit_planes,
        }))
    }

    fn build_internal<F, C>(
        n_ch: usize,
        width: usize,
        height: usize,
        mask: &[u8],
        mask_stride: usize,
        get_px: F,
        check_ch: C,
    ) -> Result<Option<Self>, CvError>
    where
        F: Fn(usize, usize, usize) -> f64,
        C: Fn(usize) -> bool,
    {
        if n_ch == 0 || width == 0 || height == 0 || width > u16::MAX as usize || height > u16::MAX as usize {
            return Err(CvError::InvalidImage("模板尺寸或通道数无效".into()));
        }
        if mask_stride < width || mask.len() < (height - 1) * mask_stride + width {
            return Err(CvError::InvalidImage("掩膜切片长度不足".into()));
        }
        for c in 0..n_ch {
            if !check_ch(c) {
                return Err(CvError::InvalidImage("模板通道切片长度不足".into()));
            }
        }

        let mut coords: Vec<(u16, u16, f32)> = Vec::new();
        let mut is_binary = true;
        for y in 0..height {
            let mrow = &mask[y * mask_stride..y * mask_stride + width];
            for (x, &mv) in mrow.iter().enumerate() {
                if mv > 0 {
                    if mv != 255 {
                        is_binary = false;
                    }
                    coords.push((x as u16, y as u16, mv as f32 / 255.0));
                }
            }
        }

        let n_valid = coords.len() as f64;
        if n_valid < 16.0 {
            return Ok(None);
        }
        let inv_n = 1.0 / n_valid;

        let mut candidates: Vec<(usize, f64, Vec<f32>, Vec<f32>)> = Vec::with_capacity(n_ch);
        for c in 0..n_ch {
            let mut sum = 0.0f64;
            let mut valid = true;
            for &(px, py, _) in &coords {
                let v = get_px(c, py as usize, px as usize);
                if !v.is_finite() {
                    valid = false;
                    break;
                }
                sum += v;
            }
            if !valid {
                continue;
            }
            let mean = sum * inv_n;

            let mut norm_sq = 0.0f64;
            let mut raw_t = Vec::with_capacity(coords.len());
            for &(px, py, mv) in &coords {
                let v = (get_px(c, py as usize, px as usize) - mean) * (mv as f64);
                norm_sq += v * v;
                raw_t.push(v as f32);
            }
            if !norm_sq.is_finite() || norm_sq <= 1e-6 {
                continue;
            }
            let stddev = (norm_sq * inv_n).sqrt();
            if !stddev.is_finite() {
                continue;
            }
            let inv_norm = (1.0 / norm_sq.sqrt()) as f32;
            let mut packed_t = Vec::with_capacity(coords.len());
            let mut dense = vec![0.0f32; width * height];
            for (&(px, py, _), tv) in coords.iter().zip(raw_t.iter()) {
                let u = tv * inv_norm;
                packed_t.push(u);
                dense[py as usize * width + px as usize] = u;
            }
            candidates.push((c, stddev, packed_t, dense));
        }

        if candidates.is_empty() {
            return Ok(None);
        }

        let mut kept: Vec<(usize, f64, Vec<f32>, Vec<f32>)> = candidates
            .iter()
            .filter(|(_, sd, _, _)| *sd >= MIN_CHANNEL_STDDEV)
            .cloned()
            .collect();
        if kept.is_empty() {
            candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
            kept.push(candidates.into_iter().next().unwrap());
        }
        let stddevs: Vec<f64> = kept.iter().map(|(_, sd, _, _)| *sd).collect();
        let weights = compute_capped_energy_weights(&stddevs);

        let dx_all: Vec<u16> = coords.iter().map(|&(x, _, _)| x).collect();
        let dy_all: Vec<u16> = coords.iter().map(|&(_, y, _)| y).collect();
        let m_all: Vec<f32> = if is_binary {
            Vec::new()
        } else {
            coords.iter().map(|&(_, _, m)| m).collect()
        };

        let mut active_channels = Vec::with_capacity(kept.len());
        let mut unit_planes = Vec::with_capacity(kept.len());
        for ((c, _, packed_t, dense), w) in kept.into_iter().zip(weights) {
            active_channels.push(PackedZnccChannel {
                channel_idx: c,
                weight: w,
                dx: dx_all.clone(),
                dy: dy_all.clone(),
                t_val: packed_t,
                m_val: m_all.clone(),
                is_binary_mask: is_binary,
            });
            unit_planes.push((c, w, dense));
        }

        Ok(Some(Self {
            width,
            height,
            source_channels: n_ch,
            active_channels,
            inv_n,
            var_floor_ch: n_valid * FLAT_SIGMA_FLOOR * FLAT_SIGMA_FLOOR,
            unit_planes,
        }))
    }
}

/// 局部 ZNCC 窗口匹配的源图像通道视图（避免构造 OpenCV `Mat`）。
#[derive(Clone, Copy)]
pub enum DirectSourceChannels<'a> {
    U8 {
        planes: &'a [&'a [u8]],
        width: usize,
        height: usize,
        stride: usize,
    },
    F32 {
        planes: &'a [&'a [f32]],
        width: usize,
        height: usize,
        stride: usize,
    },
}

impl DirectSourceChannels<'_> {
    #[inline]
    pub fn dimensions(&self) -> (usize, usize) {
        match *self {
            Self::U8 { width, height, .. } | Self::F32 { width, height, .. } => (width, height),
        }
    }

    #[inline]
    pub fn channel_count(&self) -> usize {
        match *self {
            Self::U8 { planes, .. } => planes.len(),
            Self::F32 { planes, .. } => planes.len(),
        }
    }
}

/// [`direct_masked_zncc_window`] 复用的零分配工作区。
#[derive(Debug, Default, Clone)]
pub struct DirectZnccScratch {
    u8_f32_roi: Vec<f32>,
    sum_m: Vec<f32>,
    sum_m2: Vec<f32>,
    sum_tm: Vec<f32>,
    scores: Vec<f32>,
}

impl DirectZnccScratch {
    /// 获取最近一次窗口求值产生的 `(win_w * win_h)` 得分图（供测试或诊断读取）。
    pub fn last_scores(&self) -> &[f32] {
        &self.scores
    }
}

/// 3×3 二次曲面亚像素峰值拟合（纯切片版，逻辑与 `matchers::subpix_fit` 对齐）。
#[inline]
pub fn subpix_fit_grid(scores: &[f32], w: usize, h: usize, peak_x: usize, peak_y: usize) -> (f32, f32) {
    if w < 3 || h < 3 || scores.len() < w * h || peak_x >= w || peak_y >= h {
        return (peak_x as f32, peak_y as f32);
    }
    let cx = peak_x.clamp(1, w - 2);
    let cy = peak_y.clamp(1, h - 2);
    let v = [
        scores[(cy - 1) * w + (cx - 1)] as f64,
        scores[(cy - 1) * w + cx] as f64,
        scores[(cy - 1) * w + (cx + 1)] as f64,
        scores[cy * w + (cx - 1)] as f64,
        scores[cy * w + cx] as f64,
        scores[cy * w + (cx + 1)] as f64,
        scores[(cy + 1) * w + (cx - 1)] as f64,
        scores[(cy + 1) * w + cx] as f64,
        scores[(cy + 1) * w + (cx + 1)] as f64,
    ];
    let c0 = ((v[0] + v[2] + v[3] + v[5] + v[6] + v[8]) - 2.0 * (v[1] + v[4] + v[7])) / 6.0;
    let c1 = ((v[0] + v[1] + v[2] + v[6] + v[7] + v[8]) - 2.0 * (v[3] + v[4] + v[5])) / 6.0;
    let c2 = (v[0] - v[2] - v[6] + v[8]) / 4.0;
    let c3 = ((v[2] + v[5] + v[8]) - (v[0] + v[3] + v[6])) / 6.0;
    let c4 = ((v[6] + v[7] + v[8]) - (v[0] + v[1] + v[2])) / 6.0;

    let discriminant = c2 * c2 - 4.0 * c0 * c1;
    if !discriminant.is_finite() || discriminant.abs() < 1e-20 {
        return (peak_x as f32, peak_y as f32);
    }
    let ox = ((2.0 * c1 * c3 - c2 * c4) / discriminant).clamp(-1.0, 1.0);
    let oy = ((2.0 * c0 * c4 - c2 * c3) / discriminant).clamp(-1.0, 1.0);
    let fx = ox + cx as f64;
    let fy = oy + cy as f64;
    if !fx.is_finite()
        || !fy.is_finite()
        || (fx - peak_x as f64).abs() > 1.0
        || (fy - peak_y as f64).abs() > 1.0
    {
        (peak_x as f32, peak_y as f32)
    } else {
        (fx as f32, fy as f32)
    }
}

#[inline(always)]
fn accumulate_row_binary_scalar(
    src_row: &[f32],
    t_val: f32,
    sum_m: &mut [f32],
    sum_m2: &mut [f32],
    sum_tm: &mut [f32],
) {
    let n = sum_m.len();
    for ox in 0..n {
        let m = src_row[ox];
        sum_m[ox] += m;
        sum_m2[ox] += m * m;
        sum_tm[ox] += t_val * m;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn accumulate_row_binary_avx2(
    src_row: &[f32],
    t_val: f32,
    sum_m: &mut [f32],
    sum_m2: &mut [f32],
    sum_tm: &mut [f32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = sum_m.len();
    let tv = _mm256_set1_ps(t_val);
    let mut ox = 0usize;
    unsafe {
        while ox + 8 <= n {
            let m = _mm256_loadu_ps(src_row.as_ptr().add(ox));
            let sm = _mm256_loadu_ps(sum_m.as_ptr().add(ox));
            let sm2 = _mm256_loadu_ps(sum_m2.as_ptr().add(ox));
            let stm = _mm256_loadu_ps(sum_tm.as_ptr().add(ox));

            _mm256_storeu_ps(sum_m.as_mut_ptr().add(ox), _mm256_add_ps(sm, m));
            _mm256_storeu_ps(sum_m2.as_mut_ptr().add(ox), _mm256_fmadd_ps(m, m, sm2));
            _mm256_storeu_ps(sum_tm.as_mut_ptr().add(ox), _mm256_fmadd_ps(tv, m, stm));
            ox += 8;
        }
    }
    while ox < n {
        let m = src_row[ox];
        sum_m[ox] += m;
        sum_m2[ox] += m * m;
        sum_tm[ox] += t_val * m;
        ox += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn accumulate_channel_window_binary_avx2_small(
    src_plane: &[f32],
    src_stride: usize,
    x0: usize,
    y0: usize,
    win_w: usize,
    win_h: usize,
    ch: &PackedZnccChannel,
    inv_n: f32,
    var_floor: f32,
    is_first: bool,
    scores: &mut [f32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let weight = ch.weight;
    let dx_s = &ch.dx;
    let dy_s = &ch.dy;
    let t_s = &ch.t_val;
    let m_cnt = dx_s.len();
    let max_dx = dx_s.iter().copied().max().unwrap_or(0) as usize;
    let max_dy = dy_s.iter().copied().max().unwrap_or(0) as usize;

    // 检查尾部 8-float 块是否完全落在源切片边界内，若在边界内则纯 vmovups，否则用 vpmaskmovps 安全遮罩读取
    let tail_rem = win_w % 8;
    let padded_last_off = (y0 + win_h - 1 + max_dy) * src_stride + x0 + max_dx;
    let padded_win_w = (win_w + 7) & !7;
    let tail_mask = if tail_rem == 0 {
        _mm256_setzero_si256()
    } else {
        let mut arr = [0i32; 8];
        for v in &mut arr[..tail_rem] {
            *v = -1;
        }
        unsafe { _mm256_loadu_si256(arr.as_ptr() as *const __m256i) }
    };

    let mut sm_arr = [0.0f32; 24];
    let mut sm2_arr = [0.0f32; 24];
    let mut stm_arr = [0.0f32; 24];

    for oy in 0..win_h {
        let y_base = y0 + oy;
        let row_safe_full = padded_last_off + padded_win_w <= src_plane.len()
            && oy + 1 < win_h;
        let use_unmasked_tail = tail_rem == 0
            || row_safe_full
            || ((y_base + max_dy) * src_stride + x0 + max_dx + padded_win_w <= src_plane.len());

        unsafe {
            if win_w <= 8 {
                let mut sm0 = _mm256_setzero_ps();
                let mut sm2_0 = _mm256_setzero_ps();
                let mut stm0 = _mm256_setzero_ps();
                if use_unmasked_tail {
                    for i in 0..m_cnt {
                        let row_off = (y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize;
                        let m0 = _mm256_loadu_ps(src_plane.as_ptr().add(row_off));
                        let tv = _mm256_set1_ps(t_s[i]);
                        sm0 = _mm256_add_ps(sm0, m0);
                        sm2_0 = _mm256_fmadd_ps(m0, m0, sm2_0);
                        stm0 = _mm256_fmadd_ps(tv, m0, stm0);
                    }
                } else {
                    for i in 0..m_cnt {
                        let row_off = (y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize;
                        let m0 = _mm256_maskload_ps(src_plane.as_ptr().add(row_off), tail_mask);
                        let tv = _mm256_set1_ps(t_s[i]);
                        sm0 = _mm256_add_ps(sm0, m0);
                        sm2_0 = _mm256_fmadd_ps(m0, m0, sm2_0);
                        stm0 = _mm256_fmadd_ps(tv, m0, stm0);
                    }
                }
                _mm256_storeu_ps(sm_arr.as_mut_ptr(), sm0);
                _mm256_storeu_ps(sm2_arr.as_mut_ptr(), sm2_0);
                _mm256_storeu_ps(stm_arr.as_mut_ptr(), stm0);
            } else if win_w <= 16 {
                let mut sm0 = _mm256_setzero_ps();
                let mut sm1 = _mm256_setzero_ps();
                let mut sm2_0 = _mm256_setzero_ps();
                let mut sm2_1 = _mm256_setzero_ps();
                let mut stm0 = _mm256_setzero_ps();
                let mut stm1 = _mm256_setzero_ps();
                if use_unmasked_tail {
                    for i in 0..m_cnt {
                        let ptr = src_plane.as_ptr().add((y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize);
                        let m0 = _mm256_loadu_ps(ptr);
                        let m1 = _mm256_loadu_ps(ptr.add(8));
                        let tv = _mm256_set1_ps(t_s[i]);
                        sm0 = _mm256_add_ps(sm0, m0);
                        sm1 = _mm256_add_ps(sm1, m1);
                        sm2_0 = _mm256_fmadd_ps(m0, m0, sm2_0);
                        sm2_1 = _mm256_fmadd_ps(m1, m1, sm2_1);
                        stm0 = _mm256_fmadd_ps(tv, m0, stm0);
                        stm1 = _mm256_fmadd_ps(tv, m1, stm1);
                    }
                } else {
                    for i in 0..m_cnt {
                        let ptr = src_plane.as_ptr().add((y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize);
                        let m0 = _mm256_loadu_ps(ptr);
                        let m1 = _mm256_maskload_ps(ptr.add(8), tail_mask);
                        let tv = _mm256_set1_ps(t_s[i]);
                        sm0 = _mm256_add_ps(sm0, m0);
                        sm1 = _mm256_add_ps(sm1, m1);
                        sm2_0 = _mm256_fmadd_ps(m0, m0, sm2_0);
                        sm2_1 = _mm256_fmadd_ps(m1, m1, sm2_1);
                        stm0 = _mm256_fmadd_ps(tv, m0, stm0);
                        stm1 = _mm256_fmadd_ps(tv, m1, stm1);
                    }
                }
                _mm256_storeu_ps(sm_arr.as_mut_ptr(), sm0);
                _mm256_storeu_ps(sm_arr.as_mut_ptr().add(8), sm1);
                _mm256_storeu_ps(sm2_arr.as_mut_ptr(), sm2_0);
                _mm256_storeu_ps(sm2_arr.as_mut_ptr().add(8), sm2_1);
                _mm256_storeu_ps(stm_arr.as_mut_ptr(), stm0);
                _mm256_storeu_ps(stm_arr.as_mut_ptr().add(8), stm1);
            } else {
                // win_w in 17..=24（覆盖 17×17 快速追踪与 21×21 精匹配）：9 个 YMM 寄存器全程驻留！
                let mut sm0 = _mm256_setzero_ps();
                let mut sm1 = _mm256_setzero_ps();
                let mut sm2 = _mm256_setzero_ps();
                let mut sm2_0 = _mm256_setzero_ps();
                let mut sm2_1 = _mm256_setzero_ps();
                let mut sm2_2 = _mm256_setzero_ps();
                let mut stm0 = _mm256_setzero_ps();
                let mut stm1 = _mm256_setzero_ps();
                let mut stm2 = _mm256_setzero_ps();
                if use_unmasked_tail {
                    for i in 0..m_cnt {
                        let ptr = src_plane.as_ptr().add((y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize);
                        let m0 = _mm256_loadu_ps(ptr);
                        let m1 = _mm256_loadu_ps(ptr.add(8));
                        let m2 = _mm256_loadu_ps(ptr.add(16));
                        let tv = _mm256_set1_ps(t_s[i]);
                        sm0 = _mm256_add_ps(sm0, m0);
                        sm1 = _mm256_add_ps(sm1, m1);
                        sm2 = _mm256_add_ps(sm2, m2);
                        sm2_0 = _mm256_fmadd_ps(m0, m0, sm2_0);
                        sm2_1 = _mm256_fmadd_ps(m1, m1, sm2_1);
                        sm2_2 = _mm256_fmadd_ps(m2, m2, sm2_2);
                        stm0 = _mm256_fmadd_ps(tv, m0, stm0);
                        stm1 = _mm256_fmadd_ps(tv, m1, stm1);
                        stm2 = _mm256_fmadd_ps(tv, m2, stm2);
                    }
                } else {
                    for i in 0..m_cnt {
                        let ptr = src_plane.as_ptr().add((y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize);
                        let m0 = _mm256_loadu_ps(ptr);
                        let m1 = _mm256_loadu_ps(ptr.add(8));
                        let m2 = _mm256_maskload_ps(ptr.add(16), tail_mask);
                        let tv = _mm256_set1_ps(t_s[i]);
                        sm0 = _mm256_add_ps(sm0, m0);
                        sm1 = _mm256_add_ps(sm1, m1);
                        sm2 = _mm256_add_ps(sm2, m2);
                        sm2_0 = _mm256_fmadd_ps(m0, m0, sm2_0);
                        sm2_1 = _mm256_fmadd_ps(m1, m1, sm2_1);
                        sm2_2 = _mm256_fmadd_ps(m2, m2, sm2_2);
                        stm0 = _mm256_fmadd_ps(tv, m0, stm0);
                        stm1 = _mm256_fmadd_ps(tv, m1, stm1);
                        stm2 = _mm256_fmadd_ps(tv, m2, stm2);
                    }
                }
                _mm256_storeu_ps(sm_arr.as_mut_ptr(), sm0);
                _mm256_storeu_ps(sm_arr.as_mut_ptr().add(8), sm1);
                _mm256_storeu_ps(sm_arr.as_mut_ptr().add(16), sm2);
                _mm256_storeu_ps(sm2_arr.as_mut_ptr(), sm2_0);
                _mm256_storeu_ps(sm2_arr.as_mut_ptr().add(8), sm2_1);
                _mm256_storeu_ps(sm2_arr.as_mut_ptr().add(16), sm2_2);
                _mm256_storeu_ps(stm_arr.as_mut_ptr(), stm0);
                _mm256_storeu_ps(stm_arr.as_mut_ptr().add(8), stm1);
                _mm256_storeu_ps(stm_arr.as_mut_ptr().add(16), stm2);
            }
        }

        let dst_row = &mut scores[oy * win_w..(oy + 1) * win_w];
        for ox in 0..win_w {
            let m = sm_arr[ox];
            let d = sm2_arr[ox] - inv_n * m * m;
            let pos = if d > 0.0 { d } else { 0.0 };
            let contrib = weight * stm_arr[ox] / (pos + var_floor).sqrt();
            if is_first {
                dst_row[ox] = contrib;
            } else {
                dst_row[ox] += contrib;
            }
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn accumulate_channel_window_binary_avx2(
    src_plane: &[f32],
    src_stride: usize,
    x0: usize,
    y0: usize,
    win_w: usize,
    win_h: usize,
    ch: &PackedZnccChannel,
    inv_n: f32,
    var_floor: f32,
    is_first: bool,
    sum_m: &mut [f32],
    sum_m2: &mut [f32],
    sum_tm: &mut [f32],
    scores: &mut [f32],
) {
    if win_w <= 24 {
        unsafe {
            accumulate_channel_window_binary_avx2_small(
                src_plane, src_stride, x0, y0, win_w, win_h, ch, inv_n, var_floor, is_first,
                scores,
            );
        }
        return;
    }

    let weight = ch.weight;
    let dx_s = &ch.dx;
    let dy_s = &ch.dy;
    let t_s = &ch.t_val;
    let m_cnt = dx_s.len();

    for oy in 0..win_h {
        sum_m.fill(0.0);
        sum_m2.fill(0.0);
        sum_tm.fill(0.0);
        let y_base = y0 + oy;
        for i in 0..m_cnt {
            let row_off = (y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize;
            let src_row = &src_plane[row_off..row_off + win_w];
            unsafe {
                accumulate_row_binary_avx2(src_row, t_s[i], sum_m, sum_m2, sum_tm);
            }
        }
        let dst_row = &mut scores[oy * win_w..(oy + 1) * win_w];
        for ox in 0..win_w {
            let m = sum_m[ox];
            let d = sum_m2[ox] - inv_n * m * m;
            let pos = if d > 0.0 { d } else { 0.0 };
            let contrib = weight * sum_tm[ox] / (pos + var_floor).sqrt();
            if is_first {
                dst_row[ox] = contrib;
            } else {
                dst_row[ox] += contrib;
            }
        }
    }
}

fn accumulate_channel_window_scalar(
    src_plane: &[f32],
    src_stride: usize,
    x0: usize,
    y0: usize,
    win_w: usize,
    win_h: usize,
    ch: &PackedZnccChannel,
    inv_n: f32,
    var_floor: f32,
    is_first: bool,
    sum_m: &mut [f32],
    sum_m2: &mut [f32],
    sum_tm: &mut [f32],
    scores: &mut [f32],
) {
    let weight = ch.weight;
    let dx_s = &ch.dx;
    let dy_s = &ch.dy;
    let t_s = &ch.t_val;
    let m_cnt = dx_s.len();

    for oy in 0..win_h {
        sum_m.fill(0.0);
        sum_m2.fill(0.0);
        sum_tm.fill(0.0);
        let y_base = y0 + oy;
        if ch.is_binary_mask {
            for i in 0..m_cnt {
                let row_off = (y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize;
                let src_row = &src_plane[row_off..row_off + win_w];
                accumulate_row_binary_scalar(src_row, t_s[i], sum_m, sum_m2, sum_tm);
            }
        } else {
            let mv_s = &ch.m_val;
            for i in 0..m_cnt {
                let row_off = (y_base + dy_s[i] as usize) * src_stride + x0 + dx_s[i] as usize;
                let src_row = &src_plane[row_off..row_off + win_w];
                let mv = mv_s[i];
                let tv = t_s[i];
                for ox in 0..win_w {
                    let wm = src_row[ox] * mv;
                    sum_m[ox] += wm;
                    sum_m2[ox] += wm * wm;
                    sum_tm[ox] += tv * src_row[ox];
                }
            }
        }

        let dst_row = &mut scores[oy * win_w..(oy + 1) * win_w];
        for ox in 0..win_w {
            let m = sum_m[ox];
            let d = sum_m2[ox] - inv_n * m * m;
            let pos = if d > 0.0 { d } else { 0.0 };
            let contrib = weight * sum_tm[ox] / (pos + var_floor).sqrt();
            if is_first {
                dst_row[ox] = contrib;
            } else {
                dst_row[ox] += contrib;
            }
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn convert_u8_roi_to_f32_avx2(
    plane: &[u8],
    stride: usize,
    x0: usize,
    y0: usize,
    roi_w: usize,
    roi_h: usize,
    dst: &mut [f32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    for ry in 0..roi_h {
        let src_row = &plane[(y0 + ry) * stride + x0..(y0 + ry) * stride + x0 + roi_w];
        let dst_row = &mut dst[ry * roi_w..(ry + 1) * roi_w];
        let mut x = 0usize;
        unsafe {
            while x + 8 <= roi_w {
                let bytes = _mm_loadl_epi64(src_row.as_ptr().add(x) as *const __m128i);
                let ints = _mm256_cvtepu8_epi32(bytes);
                let floats = _mm256_cvtepi32_ps(ints);
                _mm256_storeu_ps(dst_row.as_mut_ptr().add(x), floats);
                x += 8;
            }
        }
        while x < roi_w {
            dst_row[x] = src_row[x] as f32;
            x += 1;
        }
    }
}

/// 在 `(win_w × win_h)` 局部搜索窗口内（顶左起点 `(x0, y0)`）直接计算逐通道独立掩膜 ZNCC 并返回亚像素偏移与最佳得分。
///
/// - 返回坐标 `(sub_x, sub_y)` 相对于 `(x0, y0)`，范围为 `[0, win_w - 1] × [0, win_h - 1]`；
/// - 复用 `scratch` 缓冲区，热路径零堆分配。
pub fn direct_masked_zncc_window(
    source: DirectSourceChannels<'_>,
    tpl: &PackedZnccTemplate,
    x0: usize,
    y0: usize,
    win_w: usize,
    win_h: usize,
    scratch: &mut DirectZnccScratch,
) -> Result<((f32, f32), f64), CvError> {
    if win_w == 0 || win_h == 0 || tpl.active_channels.is_empty() {
        return Err(CvError::InvalidImage("ZNCC 局部窗口或模板通道为空".into()));
    }
    let (src_w, src_h) = source.dimensions();
    let req_w = x0 + win_w - 1 + tpl.width;
    let req_h = y0 + win_h - 1 + tpl.height;
    if req_w > src_w || req_h > src_h {
        return Err(CvError::InvalidImage(format!(
            "ZNCC 局部窗口越界: req=({req_w}x{req_h}) > src=({src_w}x{src_h})"
        )));
    }

    let score_len = win_w * win_h;
    if scratch.scores.len() != score_len {
        scratch.scores.resize(score_len, 0.0);
    }
    if scratch.sum_m.len() != win_w {
        scratch.sum_m.resize(win_w, 0.0);
        scratch.sum_m2.resize(win_w, 0.0);
        scratch.sum_tm.resize(win_w, 0.0);
    }

    let inv_n = tpl.inv_n as f32;
    let var_floor = tpl.var_floor_ch as f32;

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let use_avx2 = std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma");
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let use_avx2 = false;

    match source {
        DirectSourceChannels::F32 { planes, stride, .. } => {
            if stride < src_w {
                return Err(CvError::InvalidImage("源图 f32 stride 小于宽度".into()));
            }
            for (step, ch) in tpl.active_channels.iter().enumerate() {
                let Some(&plane) = planes.get(ch.channel_idx) else {
                    return Err(CvError::InvalidImage(format!(
                        "ZNCC 通道索引越界: {} >= {}",
                        ch.channel_idx,
                        planes.len()
                    )));
                };
                if plane.len() < (req_h - 1) * stride + req_w {
                    return Err(CvError::InvalidImage("源图 f32 切片长度不足".into()));
                }
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if use_avx2 && ch.is_binary_mask {
                    unsafe {
                        accumulate_channel_window_binary_avx2(
                            plane,
                            stride,
                            x0,
                            y0,
                            win_w,
                            win_h,
                            ch,
                            inv_n,
                            var_floor,
                            step == 0,
                            &mut scratch.sum_m,
                            &mut scratch.sum_m2,
                            &mut scratch.sum_tm,
                            &mut scratch.scores,
                        );
                    }
                    continue;
                }
                accumulate_channel_window_scalar(
                    plane,
                    stride,
                    x0,
                    y0,
                    win_w,
                    win_h,
                    ch,
                    inv_n,
                    var_floor,
                    step == 0,
                    &mut scratch.sum_m,
                    &mut scratch.sum_m2,
                    &mut scratch.sum_tm,
                    &mut scratch.scores,
                );
            }
        }
        DirectSourceChannels::U8 { planes, stride, .. } => {
            if stride < src_w {
                return Err(CvError::InvalidImage("源图 u8 stride 小于宽度".into()));
            }
            let roi_w = win_w - 1 + tpl.width;
            let roi_h = win_h - 1 + tpl.height;
            let roi_len = roi_w * roi_h;
            // 末尾额外保留 8 个 f32 零填充，使 AVX2 寄存器分支可直接走无遮罩 vmovups
            if scratch.u8_f32_roi.len() < roi_len + 8 {
                scratch.u8_f32_roi.resize(roi_len + 8, 0.0);
            }
            for (step, ch) in tpl.active_channels.iter().enumerate() {
                let Some(&plane) = planes.get(ch.channel_idx) else {
                    return Err(CvError::InvalidImage(format!(
                        "ZNCC 通道索引越界: {} >= {}",
                        ch.channel_idx,
                        planes.len()
                    )));
                };
                if plane.len() < (req_h - 1) * stride + req_w {
                    return Err(CvError::InvalidImage("源图 u8 切片长度不足".into()));
                }
                // 仅将局部 ROI 区域转换为紧凑 f32（例如 140×140），可完全复用 AVX2/FMA 内核
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if use_avx2 {
                    unsafe {
                        convert_u8_roi_to_f32_avx2(
                            plane,
                            stride,
                            x0,
                            y0,
                            roi_w,
                            roi_h,
                            &mut scratch.u8_f32_roi,
                        );
                    }
                } else {
                    for ry in 0..roi_h {
                        let src_row = &plane[(y0 + ry) * stride + x0..(y0 + ry) * stride + x0 + roi_w];
                        let dst_row = &mut scratch.u8_f32_roi[ry * roi_w..(ry + 1) * roi_w];
                        for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                            *d = s as f32;
                        }
                    }
                }
                #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                for ry in 0..roi_h {
                    let src_row = &plane[(y0 + ry) * stride + x0..(y0 + ry) * stride + x0 + roi_w];
                    let dst_row = &mut scratch.u8_f32_roi[ry * roi_w..(ry + 1) * roi_w];
                    for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                        *d = s as f32;
                    }
                }
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if use_avx2 && ch.is_binary_mask {
                    unsafe {
                        accumulate_channel_window_binary_avx2(
                            &scratch.u8_f32_roi,
                            roi_w,
                            0,
                            0,
                            win_w,
                            win_h,
                            ch,
                            inv_n,
                            var_floor,
                            step == 0,
                            &mut scratch.sum_m,
                            &mut scratch.sum_m2,
                            &mut scratch.sum_tm,
                            &mut scratch.scores,
                        );
                    }
                    continue;
                }
                accumulate_channel_window_scalar(
                    &scratch.u8_f32_roi,
                    roi_w,
                    0,
                    0,
                    win_w,
                    win_h,
                    ch,
                    inv_n,
                    var_floor,
                    step == 0,
                    &mut scratch.sum_m,
                    &mut scratch.sum_m2,
                    &mut scratch.sum_tm,
                    &mut scratch.scores,
                );
            }
        }
    }

    let mut best_val = f32::NEG_INFINITY;
    let mut best_x = 0usize;
    let mut best_y = 0usize;
    for oy in 0..win_h {
        let row = &scratch.scores[oy * win_w..(oy + 1) * win_w];
        for (ox, &v) in row.iter().enumerate() {
            if v.is_finite() && v > best_val {
                best_val = v;
                best_x = ox;
                best_y = oy;
            }
        }
    }
    if !best_val.is_finite() {
        return Err(CvError::MatchFailed("ZNCC 窗口得分全部非有限值".into()));
    }
    let sub = subpix_fit_grid(&scratch.scores, win_w, win_h, best_x, best_y);
    Ok((sub, (best_val as f64).clamp(-1.0, 1.0)))
}

/// 纯 Rust 单遍积分图复用工作区（`sum_u32` 与 `sq_f64`，尺寸 `(w+1)*(h+1)`）。
#[derive(Debug, Default, Clone)]
pub struct IntegralBoxScratch {
    pub sum_u32: Vec<u32>,
    pub sq_f64: Vec<f64>,
    pub acc: Vec<f32>,
}

/// 单遍计算 `u8` 图像的 `(sum, sq_sum)` 积分图（首行首列补零，步长为 `w + 1`）。
///
/// `sum` 使用 `u32` 存储以减半常驻内存；要求 `255 * w * h <= u32::MAX`
/// （即单层不超过约 1680 万像素，当前最大底图 1024×2048 远低于该上限），
/// 超限时返回错误而不是静默溢出。`sq` 保持 `f64`：平方和可达 1e11 量级，
/// 降低精度会在盒式差分时产生不可接受的抵消误差。
pub fn compute_integral_u8_into(
    src: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    sum_out: &mut Vec<u32>,
    sq_out: &mut Vec<f64>,
) -> Result<(), CvError> {
    if stride < w || (h > 0 && src.len() < (h - 1) * stride + w) {
        return Err(CvError::InvalidImage("积分图输入切片尺寸不足".into()));
    }
    if 255u64.saturating_mul(w as u64).saturating_mul(h as u64) > u32::MAX as u64 {
        return Err(CvError::InvalidImage(format!(
            "积分图尺寸过大（{w}x{h}），u32 通道和会溢出"
        )));
    }
    let istride = w + 1;
    let total = istride * (h + 1);
    sum_out.clear();
    sum_out.resize(total, 0);
    sq_out.clear();
    sq_out.resize(total, 0.0);

    for y in 0..h {
        let src_row = &src[y * stride..y * stride + w];
        let prev_row = y * istride;
        let cur_row = (y + 1) * istride;
        let mut row_sum = 0u32;
        let mut row_sq = 0.0f64;
        for x in 0..w {
            let v = src_row[x] as u32;
            let vf = v as f64;
            row_sum += v;
            row_sq += vf * vf;
            sum_out[cur_row + x + 1] = sum_out[prev_row + x + 1] + row_sum;
            sq_out[cur_row + x + 1] = sq_out[prev_row + x + 1] + row_sq;
        }
    }
    Ok(())
}

/// 利用预计算好的 `(sum_u32, sq_f64)` 积分图与相关性分子图 `num` 累加单通道掩膜 ZNCC 分母正则化得分。
#[allow(clippy::too_many_arguments)]
pub fn box_zncc_accumulate_from_integrals(
    acc: &mut [f32],
    num: &[f32],
    sum_u32: &[u32],
    sq_f64: &[f64],
    istride: usize,
    out_cols: usize,
    out_rows: usize,
    w_box: usize,
    h_box: usize,
    inv_n: f64,
    var_floor_ch: f64,
    weight: f32,
    is_first: bool,
) {
    let box_area = (w_box * h_box).max(1) as f64;
    let inv_box = 1.0 / box_area;
    let scale_var = (1.0 / (inv_n * box_area)) as f32;
    let vf = var_floor_ch as f32;

    for y in 0..out_rows {
        let r0 = y * istride;
        let r1 = (y + h_box) * istride;
        let off = y * out_cols;
        let acc_row = &mut acc[off..off + out_cols];
        let num_row = &num[off..off + out_cols];
        let st_l = &sum_u32[r0..r0 + out_cols];
        let st_r = &sum_u32[r0 + w_box..r0 + w_box + out_cols];
        let sb_l = &sum_u32[r1..r1 + out_cols];
        let sb_r = &sum_u32[r1 + w_box..r1 + w_box + out_cols];
        let qt_l = &sq_f64[r0..r0 + out_cols];
        let qt_r = &sq_f64[r0 + w_box..r0 + w_box + out_cols];
        let qb_l = &sq_f64[r1..r1 + out_cols];
        let qb_r = &sq_f64[r1 + w_box..r1 + w_box + out_cols];

        if is_first {
            for x in 0..out_cols {
                // 在 f64 内完成 q - s²/box_area 减法再降为 f32，避免大模板或低正则底噪下的抵消误差
                let s = (sb_r[x] as i64 - st_r[x] as i64 - sb_l[x] as i64 + st_l[x] as i64) as f64;
                let q = qb_r[x] - qt_r[x] - qb_l[x] + qt_l[x];
                let d = (q - s * s * inv_box) as f32;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc_row[x] = weight * num_row[x] / (scale_var * pos + vf).sqrt();
            }
        } else {
            for x in 0..out_cols {
                let s = (sb_r[x] as i64 - st_r[x] as i64 - sb_l[x] as i64 + st_l[x] as i64) as f64;
                let q = qb_r[x] - qt_r[x] - qb_l[x] + qt_l[x];
                let d = (q - s * s * inv_box) as f32;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc_row[x] += weight * num_row[x] / (scale_var * pos + vf).sqrt();
            }
        }
    }
}

/// 128 维通用 `u8` 向量点积（运行时 AVX2 加速，无 AVX2 自动回退标量）。
#[inline]
pub fn dot_128_u32(a: &[u8; 128], b: &[u8; 128]) -> u32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::is_x86_feature_detected!("avx2") {
        return unsafe { dot_128_u32_avx2(a, b) };
    }
    dot_128_u32_scalar(a, b)
}

/// 128 维 `u7`（元素值 `<= 127`）RootSIFT 向量高速点积，利用 AVX2 `_mm256_maddubs_epi16` 单指令 32 字节乘加。
#[inline]
pub fn dot_128_u7_u32(a: &[u8; 128], b: &[u8; 128]) -> u32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::is_x86_feature_detected!("avx2") {
        return unsafe { dot_128_u7_u32_avx2(a, b) };
    }
    dot_128_u32_scalar(a, b)
}

#[inline(always)]
fn dot_128_u32_scalar(a: &[u8; 128], b: &[u8; 128]) -> u32 {
    let mut s = 0u32;
    for i in 0..128 {
        s += (a[i] as u32) * (b[i] as u32);
    }
    s
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn dot_128_u32_avx2(a: &[u8; 128], b: &[u8; 128]) -> u32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    unsafe {
        let mut acc = _mm256_setzero_si256();
        let mut offset = 0usize;
        while offset < 128 {
            let va16 = _mm256_cvtepu8_epi16(_mm_loadu_si128(a.as_ptr().add(offset) as *const __m128i));
            let vb16 = _mm256_cvtepu8_epi16(_mm_loadu_si128(b.as_ptr().add(offset) as *const __m128i));
            acc = _mm256_add_epi32(acc, _mm256_madd_epi16(va16, vb16));
            offset += 16;
        }
        let hi = _mm256_extracti128_si256::<1>(acc);
        let lo = _mm256_castsi256_si128(acc);
        let sum128 = _mm_add_epi32(lo, hi);
        let sum64 = _mm_add_epi32(sum128, _mm_srli_si128::<8>(sum128));
        let sum32 = _mm_add_epi32(sum64, _mm_srli_si128::<4>(sum64));
        _mm_cvtsi128_si32(sum32) as u32
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn dot_128_u7_u32_avx2(a: &[u8; 128], b: &[u8; 128]) -> u32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    unsafe {
        let ones16 = _mm256_set1_epi16(1);
        let mut acc = _mm256_setzero_si256();
        let mut offset = 0usize;
        while offset < 128 {
            let va = _mm256_loadu_si256(a.as_ptr().add(offset) as *const __m256i);
            let vb = _mm256_loadu_si256(b.as_ptr().add(offset) as *const __m256i);
            // u7 <= 127 保证 pairwise sum <= 2 * 127 * 127 = 32258 <= i16::MAX，无溢出
            let prod16 = _mm256_maddubs_epi16(va, vb);
            acc = _mm256_add_epi32(acc, _mm256_madd_epi16(prod16, ones16));
            offset += 32;
        }
        let hi = _mm256_extracti128_si256::<1>(acc);
        let lo = _mm256_castsi256_si128(acc);
        let sum128 = _mm_add_epi32(lo, hi);
        let sum64 = _mm_add_epi32(sum128, _mm_srli_si128::<8>(sum128));
        let sum32 = _mm_add_epi32(sum64, _mm_srli_si128::<4>(sum64));
        _mm_cvtsi128_si32(sum32) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_scalar_masked_zncc_at(
        planes: &[&[f32]],
        src_w: usize,
        tpl: &PackedZnccTemplate,
        ox: usize,
        oy: usize,
    ) -> f64 {
        let mut total = 0.0f64;
        for ch in &tpl.active_channels {
            let p = planes[ch.channel_idx];
            let mut sum_m = 0.0f64;
            let mut sum_m2 = 0.0f64;
            let mut sum_tm = 0.0f64;
            for i in 0..ch.dx.len() {
                let x = ox + ch.dx[i] as usize;
                let y = oy + ch.dy[i] as usize;
                let m = p[y * src_w + x] as f64;
                let mv = if ch.is_binary_mask { 1.0 } else { ch.m_val[i] as f64 };
                let wm = m * mv;
                sum_m += wm;
                sum_m2 += wm * wm;
                sum_tm += (ch.t_val[i] as f64) * m;
            }
            let var = (sum_m2 - tpl.inv_n * sum_m * sum_m).max(0.0);
            total += (ch.weight as f64) * sum_tm / (var + tpl.var_floor_ch).sqrt();
        }
        total
    }

    #[test]
    fn direct_masked_zncc_window_matches_naive_scalar_and_recovers_subpixel_peak() {
        let (sw, sh) = (48usize, 48usize);
        let (tw, th) = (24usize, 24usize);
        let mut src_ch0 = vec![0.0f32; sw * sh];
        let mut src_ch1 = vec![0.0f32; sw * sh];
        let mut src_ch2 = vec![0.0f32; sw * sh];
        for y in 0..sh {
            for x in 0..sw {
                let fx = x as f32;
                let fy = y as f32;
                src_ch0[y * sw + x] = 110.0 + 40.0 * (fx * 0.27).sin() + 30.0 * (fy * 0.31).cos();
                src_ch1[y * sw + x] = 120.0 + 35.0 * (fx * 0.22 + 0.5).cos() + 25.0 * (fy * 0.19).sin();
                src_ch2[y * sw + x] = 95.0 + 45.0 * ((fx + fy) * 0.17).sin();
            }
        }

        // 在 (13.3, 15.7) 采样带真实仿射光照偏置的模板
        let (gt_x, gt_y) = (13.3f32, 15.7f32);
        let sample_bilinear = |plane: &[f32], sx: f32, sy: f32| -> f32 {
            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let v00 = plane[y0 * sw + x0];
            let v10 = plane[y0 * sw + x0 + 1];
            let v01 = plane[(y0 + 1) * sw + x0];
            let v11 = plane[(y0 + 1) * sw + x0 + 1];
            v00 * (1.0 - fx) * (1.0 - fy)
                + v10 * fx * (1.0 - fy)
                + v01 * (1.0 - fx) * fy
                + v11 * fx * fy
        };

        let mut tpl_ch0 = vec![0.0f32; tw * th];
        let mut tpl_ch1 = vec![0.0f32; tw * th];
        let mut tpl_ch2 = vec![0.0f32; tw * th];
        let mut mask = vec![0u8; tw * th];
        for y in 0..th {
            for x in 0..tw {
                let dx = x as f32 - 11.5;
                let dy = y as f32 - 11.5;
                let r2 = dx * dx + dy * dy;
                if r2 <= 10.5 * 10.5 && r2 >= 3.0 * 3.0 {
                    mask[y * tw + x] = 255;
                }
                tpl_ch0[y * tw + x] = 1.15 * sample_bilinear(&src_ch0, gt_x + x as f32, gt_y + y as f32) + 18.0;
                tpl_ch1[y * tw + x] = 0.9 * sample_bilinear(&src_ch1, gt_x + x as f32, gt_y + y as f32) - 10.0;
                tpl_ch2[y * tw + x] = 1.05 * sample_bilinear(&src_ch2, gt_x + x as f32, gt_y + y as f32) + 5.0;
            }
        }
        // 在遮罩外注入强干扰，验证掩膜严格隔离
        tpl_ch0[12 * tw + 12] = 255.0;

        let tpl = PackedZnccTemplate::from_f32_channels(
            &[&tpl_ch0, &tpl_ch1, &tpl_ch2],
            tw,
            th,
            tw,
            &mask,
            tw,
        )
        .unwrap()
        .unwrap();

        let (x0, y0) = (8usize, 10usize);
        let (win_w, win_h) = (11usize, 11usize);
        let mut scratch = DirectZnccScratch::default();
        let src_planes = [&src_ch0[..], &src_ch1[..], &src_ch2[..]];
        let ((sub_x, sub_y), best_score) = direct_masked_zncc_window(
            DirectSourceChannels::F32 {
                planes: &src_planes,
                width: sw,
                height: sh,
                stride: sw,
            },
            &tpl,
            x0,
            y0,
            win_w,
            win_h,
            &mut scratch,
        )
        .unwrap();

        assert!(best_score > 0.98, "expected ZNCC > 0.98, got {best_score}");
        let est_x = x0 as f32 + sub_x;
        let est_y = y0 as f32 + sub_y;
        assert!(
            (est_x - gt_x).abs() < 0.25 && (est_y - gt_y).abs() < 0.25,
            "expected ({gt_x}, {gt_y}), got ({est_x}, {est_y})"
        );

        // 与逐点标量基准严格对齐（同时覆盖 win_w = 17/21 寄存器驻留热路径及边界紧切片）
        let scores = scratch.last_scores();
        for oy in 0..win_h {
            for ox in 0..win_w {
                let expected = naive_scalar_masked_zncc_at(&src_planes, sw, &tpl, x0 + ox, y0 + oy);
                let got = scores[oy * win_w + ox] as f64;
                assert!(
                    (got - expected).abs() < 1e-4,
                    "mismatch at ({ox}, {oy}): got={got} vs expected={expected}"
                );
            }
        }

        for &w_sz in &[7usize, 17, 21] {
            let max_x0 = sw - w_sz + 1 - tw;
            let max_y0 = sh - w_sz + 1 - th;
            let ((sx, sy), sc) = direct_masked_zncc_window(
                DirectSourceChannels::F32 {
                    planes: &src_planes,
                    width: sw,
                    height: sh,
                    stride: sw,
                },
                &tpl,
                max_x0,
                max_y0,
                w_sz,
                w_sz,
                &mut scratch,
            )
            .unwrap();
            assert!(sc.is_finite() && sx.is_finite() && sy.is_finite());
            let win_scores = scratch.last_scores();
            for oy in 0..w_sz {
                for ox in 0..w_sz {
                    let expected = naive_scalar_masked_zncc_at(
                        &src_planes,
                        sw,
                        &tpl,
                        max_x0 + ox,
                        max_y0 + oy,
                    );
                    let got = win_scores[oy * w_sz + ox] as f64;
                    assert!(
                        (got - expected).abs() < 1e-4,
                        "win={w_sz} mismatch at ({ox}, {oy}): got={got} vs expected={expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn dot_128_avx2_matches_scalar_and_handles_edge_values() {
        let mut a = [0u8; 128];
        let mut b = [0u8; 128];
        for i in 0..128 {
            a[i] = ((i * 37 + 11) % 128) as u8;
            b[i] = ((i * 53 + 7) % 128) as u8;
        }
        assert_eq!(dot_128_u7_u32(&a, &b), dot_128_u32_scalar(&a, &b));
        assert_eq!(dot_128_u32(&a, &b), dot_128_u32_scalar(&a, &b));

        let a_max = [255u8; 128];
        let b_max = [255u8; 128];
        assert_eq!(dot_128_u32(&a_max, &b_max), 128 * 255 * 255);
    }

    #[test]
    fn integral_and_degenerate_inputs_are_safe() {
        let empty_mask = vec![0u8; 20 * 20];
        let ones = vec![100u8; 20 * 20];
        assert!(
            PackedZnccTemplate::from_u8_channels(&[&ones], 20, 20, 20, &empty_mask, 20)
                .unwrap()
                .is_none()
        );

        let src = vec![10u8; 6 * 5];
        let mut sum = Vec::new();
        let mut sq = Vec::new();
        compute_integral_u8_into(&src, 6, 5, 6, &mut sum, &mut sq).unwrap();
        assert_eq!(sum[5 * 7 + 6], 300);
        assert!((sq[5 * 7 + 6] - 3000.0).abs() < 1e-9);

        // 超限尺寸必须返回错误而非静默溢出
        let big = vec![255u8; 1];
        let mut sum_big = Vec::new();
        let mut sq_big = Vec::new();
        assert!(compute_integral_u8_into(&big, 17000, 17000, 17000, &mut sum_big, &mut sq_big).is_err());
    }
}
