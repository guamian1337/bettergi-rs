//! 4-DOF 相似变换 RANSAC（Kabsch/Umeyama + Huber-IRLS）与 4-DOF ICIA 亚像素精修。

use crate::CvError;
use crate::math_loc::Similarity2D;
use crate::math_loc::zncc_kernel::compute_capped_energy_weights;

/// 4-DOF 相似变换 RANSAC 拟合：`q = scale * R(theta) * p + t`。
///
/// - 当匹配点数量 `n <= 45` 时穷举全部点对；`n > 45` 时使用确定性 `xorshift64` 采样并在内点率达到 `85%` 后早停；
/// - 最优假设经过闭式 Kabsch/Umeyama 精修，随后执行 2 轮 Huber-IRLS 加权最小二乘抑制边界外点；
/// - 严格校验 `scale_bounds`、`max_abs_rotation_rad` 与有限性约束。
pub fn fit_similarity_ransac(
    src: &[(f64, f64)],
    dst: &[(f64, f64)],
    reproj_thresh: f64,
    scale_bounds: (f64, f64),
    max_abs_rotation_rad: Option<f64>,
) -> Option<Similarity2D> {
    let n = src.len();
    if n < 2
        || n != dst.len()
        || !reproj_thresh.is_finite()
        || reproj_thresh <= 0.0
        || !scale_bounds.0.is_finite()
        || !scale_bounds.1.is_finite()
        || scale_bounds.0 <= 0.0
        || scale_bounds.0 > scale_bounds.1
    {
        return None;
    }
    if let Some(lim) = max_abs_rotation_rad
        && (!lim.is_finite() || lim < 0.0)
    {
        return None;
    }

    // 预过滤非有限点对，同时保留原始索引映射语义
    for k in 0..n {
        if !src[k].0.is_finite()
            || !src[k].1.is_finite()
            || !dst[k].0.is_finite()
            || !dst[k].1.is_finite()
        {
            return None;
        }
    }

    let thresh_sq = reproj_thresh * reproj_thresh;
    let mut best_inliers = 0usize;
    let mut best_err_sum = f64::INFINITY;
    let mut best_model: Option<(f64, f64, f64, f64)> = None; // (a, b, tx, ty)

    let evaluate_pair = |i: usize,
                         j: usize,
                         best_inliers: &mut usize,
                         best_err_sum: &mut f64,
                         best_model: &mut Option<(f64, f64, f64, f64)>| {
        let (sx0, sy0) = src[i];
        let (sx1, sy1) = src[j];
        let dsx = sx1 - sx0;
        let dsy = sy1 - sy0;
        let denom = dsx * dsx + dsy * dsy;
        if denom < 4.0 {
            return;
        }
        let (dx0, dy0) = dst[i];
        let (dx1, dy1) = dst[j];
        let ddx = dx1 - dx0;
        let ddy = dy1 - dy0;
        let a = (dsx * ddx + dsy * ddy) / denom;
        let b = (dsx * ddy - dsy * ddx) / denom;
        let scale = a.hypot(b);
        if !scale.is_finite() || scale < scale_bounds.0 || scale > scale_bounds.1 {
            return;
        }
        let theta = b.atan2(a);
        if !theta.is_finite() {
            return;
        }
        if let Some(lim) = max_abs_rotation_rad
            && theta.abs() > lim
        {
            return;
        }
        let tx = dx0 - (a * sx0 - b * sy0);
        let ty = dy0 - (b * sx0 + a * sy0);
        if !tx.is_finite() || !ty.is_finite() {
            return;
        }

        // 第二点一致性快筛
        let ex1 = (a * sx1 - b * sy1 + tx) - dx1;
        let ey1 = (b * sx1 + a * sy1 + ty) - dy1;
        if ex1 * ex1 + ey1 * ey1 > thresh_sq {
            return;
        }

        let mut inliers = 0usize;
        let mut err_sum = 0.0f64;
        for k in 0..n {
            let (sx, sy) = src[k];
            let (dx, dy) = dst[k];
            let ex = (a * sx - b * sy + tx) - dx;
            let ey = (b * sx + a * sy + ty) - dy;
            let e2 = ex * ex + ey * ey;
            if e2 <= thresh_sq {
                inliers += 1;
                err_sum += e2;
            }
        }
        if inliers > *best_inliers || (inliers == *best_inliers && err_sum < *best_err_sum) {
            *best_inliers = inliers;
            *best_err_sum = err_sum;
            *best_model = Some((a, b, tx, ty));
        }
    };

    if n <= 45 {
        for i in 0..n {
            for j in (i + 1)..n {
                evaluate_pair(i, j, &mut best_inliers, &mut best_err_sum, &mut best_model);
            }
        }
    } else {
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15 ^ (n as u64);
        let max_iters = 1500usize;
        for iter in 0..max_iters {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let i = (rng as usize) % n;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let mut j = (rng as usize) % (n - 1);
            if j >= i {
                j += 1;
            }
            evaluate_pair(i, j, &mut best_inliers, &mut best_err_sum, &mut best_model);
            if iter >= 200 && best_inliers * 100 >= n * 85 {
                break;
            }
        }
    }

    let (mut a, mut b, mut tx, mut ty) = best_model?;
    let mut final_inliers = best_inliers;

    // 1 轮闭式 Kabsch/Umeyama + 2 轮 Huber-IRLS 加权精修
    if best_inliers >= 3 {
        let huber_delta = (reproj_thresh * 0.5).max(0.25);
        for round in 0..3 {
            let mut w_sum = 0.0f64;
            let mut sum_sx = 0.0f64;
            let mut sum_sy = 0.0f64;
            let mut sum_dx = 0.0f64;
            let mut sum_dy = 0.0f64;
            let mut cnt = 0usize;

            for k in 0..n {
                let (sx, sy) = src[k];
                let (dx, dy) = dst[k];
                let ex = (a * sx - b * sy + tx) - dx;
                let ey = (b * sx + a * sy + ty) - dy;
                let e2 = ex * ex + ey * ey;
                if e2 <= thresh_sq {
                    let w = if round == 0 {
                        1.0
                    } else {
                        let e = e2.sqrt();
                        if e <= huber_delta { 1.0 } else { huber_delta / e }
                    };
                    cnt += 1;
                    w_sum += w;
                    sum_sx += w * sx;
                    sum_sy += w * sy;
                    sum_dx += w * dx;
                    sum_dy += w * dy;
                }
            }

            if cnt < 2 || w_sum <= 1e-12 {
                break;
            }
            let inv_w = 1.0 / w_sum;
            let mean_sx = sum_sx * inv_w;
            let mean_sy = sum_sy * inv_w;
            let mean_dx = sum_dx * inv_w;
            let mean_dy = sum_dy * inv_w;

            let mut num_a = 0.0f64;
            let mut num_b = 0.0f64;
            let mut den = 0.0f64;
            for k in 0..n {
                let (sx, sy) = src[k];
                let (dx, dy) = dst[k];
                let ex = (a * sx - b * sy + tx) - dx;
                let ey = (b * sx + a * sy + ty) - dy;
                let e2 = ex * ex + ey * ey;
                if e2 <= thresh_sq {
                    let w = if round == 0 {
                        1.0
                    } else {
                        let e = e2.sqrt();
                        if e <= huber_delta { 1.0 } else { huber_delta / e }
                    };
                    let csx = sx - mean_sx;
                    let csy = sy - mean_sy;
                    let cdx = dx - mean_dx;
                    let cdy = dy - mean_dy;
                    num_a += w * (csx * cdx + csy * cdy);
                    num_b += w * (csx * cdy - csy * cdx);
                    den += w * (csx * csx + csy * csy);
                }
            }

            if den < 1e-9 {
                break;
            }
            let na = num_a / den;
            let nb = num_b / den;
            let nscale = na.hypot(nb);
            let ntheta = nb.atan2(na);
            if !nscale.is_finite()
                || nscale < scale_bounds.0
                || nscale > scale_bounds.1
                || !ntheta.is_finite()
                || max_abs_rotation_rad.is_some_and(|lim| ntheta.abs() > lim)
            {
                break;
            }
            let ntx = mean_dx - (na * mean_sx - nb * mean_sy);
            let nty = mean_dy - (nb * mean_sx + na * mean_sy);
            if !ntx.is_finite() || !nty.is_finite() {
                break;
            }

            let new_inliers = (0..n)
                .filter(|&k| {
                    let ex = (na * src[k].0 - nb * src[k].1 + ntx) - dst[k].0;
                    let ey = (nb * src[k].0 + na * src[k].1 + nty) - dst[k].1;
                    ex * ex + ey * ey <= thresh_sq
                })
                .count();
            if new_inliers >= final_inliers || round > 0 {
                a = na;
                b = nb;
                tx = ntx;
                ty = nty;
                final_inliers = new_inliers;
            }
        }
    }

    let scale = a.hypot(b);
    let rotation_rad = b.atan2(a);
    let out = Similarity2D {
        tx,
        ty,
        scale,
        rotation_rad,
        inliers: final_inliers,
    };
    if !out.is_valid()
        || out.scale < scale_bounds.0
        || out.scale > scale_bounds.1
        || max_abs_rotation_rad.is_some_and(|lim| out.rotation_rad.abs() > lim)
    {
        return None;
    }
    Some(out)
}

/// ICIA 模板单通道预处理数据（已居中于 `(cx, cy)`）。
#[derive(Debug, Clone)]
pub struct IciaChannel {
    pub channel_idx: usize,
    pub weight: f32,
    pub mean_t: f64,
    pub std_t: f64,
    pub var_t: f64,
    /// `(ux, uy, t_val, gx, gy)`，其中 `(ux, uy)` 相对模板中心 `(cx, cy)`。
    pub ux: Vec<f32>,
    pub uy: Vec<f32>,
    pub t_val: Vec<f32>,
    pub gx: Vec<f32>,
    pub gy: Vec<f32>,
    /// 零均值单位向量的每像素值，用于单调 ZNCC 校验。
    pub unit_t: Vec<f32>,
}

/// 4-DOF 相似变换 ICIA 预处理模板。
#[derive(Debug, Clone)]
pub struct PreparedIciaTemplate {
    pub width: usize,
    pub height: usize,
    pub cx: f64,
    pub cy: f64,
    pub n_valid: usize,
    pub inv_n: f64,
    pub var_floor_ch: f64,
    pub channels: Vec<IciaChannel>,
}

impl PreparedIciaTemplate {
    /// 从 `u8` 分离通道 + 掩膜构建 ICIA 预处理模板（按 `sample_step` 均匀采样可降低大模板开销）。
    pub fn from_u8_channels(
        channels: &[&[u8]],
        width: usize,
        height: usize,
        stride: usize,
        mask: &[u8],
        mask_stride: usize,
        sample_step: usize,
    ) -> Result<Option<Self>, CvError> {
        Self::build_internal(
            channels.len(),
            width,
            height,
            mask,
            mask_stride,
            sample_step,
            |c, y, x| channels[c][y * stride + x] as f64,
            |c| channels[c].len() >= (height.saturating_sub(1)) * stride + width,
        )
    }

    /// 从 `f32` 分离通道 + 掩膜构建 ICIA 预处理模板。
    pub fn from_f32_channels(
        channels: &[&[f32]],
        width: usize,
        height: usize,
        stride: usize,
        mask: &[u8],
        mask_stride: usize,
        sample_step: usize,
    ) -> Result<Option<Self>, CvError> {
        Self::build_internal(
            channels.len(),
            width,
            height,
            mask,
            mask_stride,
            sample_step,
            |c, y, x| channels[c][y * stride + x] as f64,
            |c| channels[c].len() >= (height.saturating_sub(1)) * stride + width,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_internal<F, C>(
        n_ch: usize,
        width: usize,
        height: usize,
        mask: &[u8],
        mask_stride: usize,
        sample_step: usize,
        get_px: F,
        check_ch: C,
    ) -> Result<Option<Self>, CvError>
    where
        F: Fn(usize, usize, usize) -> f64,
        C: Fn(usize) -> bool,
    {
        if n_ch == 0 || width < 3 || height < 3 {
            return Ok(None);
        }
        if mask_stride < width || mask.len() < (height - 1) * mask_stride + width {
            return Err(CvError::InvalidImage("ICIA 掩膜长度不足".into()));
        }
        for c in 0..n_ch {
            if !check_ch(c) {
                return Err(CvError::InvalidImage("ICIA 模板通道长度不足".into()));
            }
        }
        let step = sample_step.max(1);
        let cx = (width as f64 - 1.0) * 0.5;
        let cy = (height as f64 - 1.0) * 0.5;

        let mut coords: Vec<(usize, usize)> = Vec::new();
        for y in (1..(height - 1)).step_by(step) {
            let row = &mask[y * mask_stride..y * mask_stride + width];
            for x in (1..(width - 1)).step_by(step) {
                if row[x] > 0 {
                    coords.push((x, y));
                }
            }
        }
        if coords.len() < 16 {
            return Ok(None);
        }
        let n_valid = coords.len();
        let inv_n = 1.0 / (n_valid as f64);

        let mut built: Vec<(usize, f64, IciaChannel)> = Vec::with_capacity(n_ch);
        for c in 0..n_ch {
            let mut sum = 0.0f64;
            let mut valid = true;
            for &(x, y) in &coords {
                let v = get_px(c, y, x);
                if !v.is_finite() {
                    valid = false;
                    break;
                }
                sum += v;
            }
            if !valid {
                continue;
            }
            let mean_t = sum * inv_n;
            let mut norm_sq = 0.0f64;
            let mut vals = Vec::with_capacity(n_valid);
            for &(x, y) in &coords {
                let v = get_px(c, y, x);
                let d = v - mean_t;
                norm_sq += d * d;
                vals.push(v);
            }
            if !norm_sq.is_finite() || norm_sq <= 1e-6 {
                continue;
            }
            let var_t = norm_sq * inv_n;
            let std_t = var_t.sqrt();
            if std_t < 1.5 {
                continue;
            }
            let inv_norm = (1.0 / norm_sq.sqrt()) as f32;

            let mut ux = Vec::with_capacity(n_valid);
            let mut uy = Vec::with_capacity(n_valid);
            let mut t_val = Vec::with_capacity(n_valid);
            let mut gx = Vec::with_capacity(n_valid);
            let mut gy = Vec::with_capacity(n_valid);
            let mut unit_t = Vec::with_capacity(n_valid);

            for (&(x, y), &v) in coords.iter().zip(vals.iter()) {
                let m_l = mask[y * mask_stride + (x - 1)] > 0;
                let m_r = mask[y * mask_stride + (x + 1)] > 0;
                let m_u = mask[(y - 1) * mask_stride + x] > 0;
                let m_d = mask[(y + 1) * mask_stride + x] > 0;

                let grad_x = if m_l && m_r {
                    0.5 * (get_px(c, y, x + 1) - get_px(c, y, x - 1))
                } else if m_r {
                    get_px(c, y, x + 1) - v
                } else if m_l {
                    v - get_px(c, y, x - 1)
                } else {
                    0.0
                };
                let grad_y = if m_u && m_d {
                    0.5 * (get_px(c, y + 1, x) - get_px(c, y - 1, x))
                } else if m_d {
                    get_px(c, y + 1, x) - v
                } else if m_u {
                    v - get_px(c, y - 1, x)
                } else {
                    0.0
                };

                ux.push((x as f64 - cx) as f32);
                uy.push((y as f64 - cy) as f32);
                t_val.push(v as f32);
                gx.push(if grad_x.is_finite() { grad_x as f32 } else { 0.0 });
                gy.push(if grad_y.is_finite() { grad_y as f32 } else { 0.0 });
                unit_t.push(((v - mean_t) as f32) * inv_norm);
            }

            built.push((
                c,
                std_t,
                IciaChannel {
                    channel_idx: c,
                    weight: 1.0,
                    mean_t,
                    std_t,
                    var_t,
                    ux,
                    uy,
                    t_val,
                    gx,
                    gy,
                    unit_t,
                },
            ));
        }

        if built.is_empty() {
            return Ok(None);
        }
        let stddevs: Vec<f64> = built.iter().map(|(_, sd, _)| *sd).collect();
        let weights = compute_capped_energy_weights(&stddevs);
        let mut channels_out = Vec::with_capacity(built.len());
        for ((_, _, mut ch), w) in built.into_iter().zip(weights) {
            ch.weight = w;
            channels_out.push(ch);
        }

        Ok(Some(Self {
            width,
            height,
            cx,
            cy,
            n_valid,
            inv_n,
            var_floor_ch: (n_valid as f64) * 36.0,
            channels: channels_out,
        }))
    }
}

/// ICIA 目标参考图像视图。
#[derive(Clone, Copy)]
pub enum IciaSource<'a> {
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

impl IciaSource<'_> {
    #[inline]
    fn dimensions(&self) -> (usize, usize) {
        match *self {
            Self::U8 { width, height, .. } | Self::F32 { width, height, .. } => (width, height),
        }
    }

    #[inline]
    fn sample_bilinear(&self, ch: usize, x: f64, y: f64) -> Option<f32> {
        let (w, h) = self.dimensions();
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > (w - 1) as f64 || y > (h - 1) as f64 {
            return None;
        }
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let fx = (x - x0 as f64) as f32;
        let fy = (y - y0 as f64) as f32;
        let (v00, v10, v01, v11) = match *self {
            Self::U8 { planes, stride, .. } => {
                let p = planes.get(ch)?;
                (
                    p[y0 * stride + x0] as f32,
                    p[y0 * stride + x1] as f32,
                    p[y1 * stride + x0] as f32,
                    p[y1 * stride + x1] as f32,
                )
            }
            Self::F32 { planes, stride, .. } => {
                let p = planes.get(ch)?;
                (
                    p[y0 * stride + x0],
                    p[y0 * stride + x1],
                    p[y1 * stride + x0],
                    p[y1 * stride + x1],
                )
            }
        };
        let val = v00 * (1.0 - fx) * (1.0 - fy)
            + v10 * fx * (1.0 - fy)
            + v01 * (1.0 - fx) * fy
            + v11 * fx * fy;
        if val.is_finite() { Some(val) } else { None }
    }
}

/// 4-DOF ICIA 精修参数配置。
#[derive(Debug, Clone, Copy)]
pub struct IciaConfig {
    pub max_iters: usize,
    pub scale_bounds: (f64, f64),
    pub max_abs_rotation_rad: Option<f64>,
    pub huber_delta: f64,
    pub eps_translation_px: f64,
    pub eps_rotation_rad: f64,
    pub eps_scale: f64,
}

impl Default for IciaConfig {
    fn default() -> Self {
        Self {
            max_iters: 10,
            scale_bounds: (0.4, 2.5),
            max_abs_rotation_rad: None,
            huber_delta: 12.0,
            eps_translation_px: 0.03,
            eps_rotation_rad: 0.05_f64.to_radians(),
            eps_scale: 5e-4,
        }
    }
}

/// ICIA 复用缓冲区（避免迭代过程中产生堆分配）。
#[derive(Debug, Default, Clone)]
pub struct IciaScratch {
    sampled: Vec<f32>,
    valid_idx: Vec<usize>,
}

/// 4-DOF ICIA 精修输出结果。
#[derive(Debug, Clone, Copy)]
pub struct IciaResult {
    pub pose: Similarity2D,
    pub zncc: f64,
    pub iterations: usize,
    pub converged: bool,
}

/// 4×4 对称正定矩阵 Cholesky 求解器 `A * x = b`（带微弱对角线阻尼兜底）。
fn cholesky_solve_4x4(a: &[f64; 16], b: &[f64; 4]) -> Option<[f64; 4]> {
    for &damping in &[0.0, 1e-6, 1e-3] {
        let mut l = [0.0f64; 16];
        let mut ok = true;
        for i in 0..4 {
            for j in 0..=i {
                let mut sum = a[i * 4 + j];
                if i == j {
                    sum += damping * a[i * 4 + i].abs().max(1.0);
                }
                for k in 0..j {
                    sum -= l[i * 4 + k] * l[j * 4 + k];
                }
                if i == j {
                    if !sum.is_finite() || sum <= 1e-12 {
                        ok = false;
                        break;
                    }
                    l[i * 4 + j] = sum.sqrt();
                } else {
                    l[i * 4 + j] = sum / l[j * 4 + j];
                }
            }
            if !ok {
                break;
            }
        }
        if !ok {
            continue;
        }
        // 前向替换 L * y = b
        let mut y = [0.0f64; 4];
        for i in 0..4 {
            let mut sum = b[i];
            for k in 0..i {
                sum -= l[i * 4 + k] * y[k];
            }
            y[i] = sum / l[i * 4 + i];
        }
        // 后向替换 L^T * x = y
        let mut x = [0.0f64; 4];
        for i in (0..4).rev() {
            let mut sum = y[i];
            for k in (i + 1)..4 {
                sum -= l[k * 4 + i] * x[k];
            }
            x[i] = sum / l[i * 4 + i];
            if !x[i].is_finite() {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(x);
        }
    }
    None
}

/// 评估给定相似变换下的多通道掩膜 ZNCC 得分（并在 `build_system == true` 时同步构造 4×4 Gauss-Newton 系统）。
#[allow(clippy::too_many_arguments)]
fn evaluate_zncc_and_system(
    source: IciaSource<'_>,
    tpl: &PreparedIciaTemplate,
    tx_c: f64,
    ty_c: f64,
    scale: f64,
    theta: f64,
    huber_delta: f64,
    build_system: bool,
    scratch: &mut IciaScratch,
    h_out: &mut [f64; 16],
    b_out: &mut [f64; 4],
) -> Option<f64> {
    if !tx_c.is_finite() || !ty_c.is_finite() || !scale.is_finite() || scale <= 0.0 || !theta.is_finite() {
        return None;
    }
    let (sin_t, cos_t) = theta.sin_cos();
    let a = scale * cos_t;
    let b = scale * sin_t;

    if build_system {
        h_out.fill(0.0);
        b_out.fill(0.0);
    }

    let mut total_zncc = 0.0f64;
    let min_valid = (tpl.n_valid * 3 / 5).max(16);

    for ch in &tpl.channels {
        let m = ch.ux.len();
        scratch.sampled.clear();
        scratch.valid_idx.clear();
        let mut sum_i = 0.0f64;
        for idx in 0..m {
            let ux = ch.ux[idx] as f64;
            let uy = ch.uy[idx] as f64;
            let sx = a * ux - b * uy + tx_c;
            let sy = b * ux + a * uy + ty_c;
            if let Some(iv) = source.sample_bilinear(ch.channel_idx, sx, sy) {
                scratch.sampled.push(iv);
                scratch.valid_idx.push(idx);
                sum_i += iv as f64;
            }
        }

        let cnt = scratch.sampled.len();
        if cnt < min_valid {
            return None;
        }
        let inv_cnt = 1.0 / (cnt as f64);
        let mean_i = sum_i * inv_cnt;

        // 同步计算精确 ZNCC（缩放样本覆盖比例到全模板像素以对齐 var_floor_ch）与在线仿射光度归一化 (alpha, beta)
        let mut sum_sq_diff_i = 0.0f64;
        let mut cov_ti = 0.0f64;
        let mut sum_unit_ti = 0.0f64;
        let mut mean_t_sub = 0.0f64;
        for (&iv, &idx) in scratch.sampled.iter().zip(scratch.valid_idx.iter()) {
            let d = iv as f64 - mean_i;
            sum_sq_diff_i += d * d;
            mean_t_sub += ch.t_val[idx] as f64;
            sum_unit_ti += (ch.unit_t[idx] as f64) * d;
        }
        mean_t_sub *= inv_cnt;
        for (&iv, &idx) in scratch.sampled.iter().zip(scratch.valid_idx.iter()) {
            let di = iv as f64 - mean_i;
            let dt = ch.t_val[idx] as f64 - mean_t_sub;
            cov_ti += dt * di;
        }

        let var_floor = tpl.var_floor_ch * (cnt as f64 * tpl.inv_n);
        let zncc_ch = (ch.weight as f64) * sum_unit_ti / (sum_sq_diff_i.max(0.0) + var_floor).sqrt();
        if !zncc_ch.is_finite() {
            return None;
        }
        total_zncc += zncc_ch;

        if build_system {
            let var_i = sum_sq_diff_i * inv_cnt;
            let (alpha, beta) = if var_i > 1e-4 {
                let std_i = var_i.sqrt();
                // 使用方差匹配 (std_t / std_i) 保持真实梯度幅值，避免离峰期相关系数偏低导致步长被过度压缩
                let raw_a = (ch.std_t / std_i).clamp(0.1, 10.0);
                let a_sign = if cov_ti >= 0.0 { raw_a } else { 0.1 };
                (a_sign, mean_t_sub - a_sign * mean_i)
            } else {
                (1.0, mean_t_sub - mean_i)
            };

            let inv_var_t = (ch.weight as f64) / ch.var_t.max(16.0);
            for (&iv, &idx) in scratch.sampled.iter().zip(scratch.valid_idx.iter()) {
                let err = (alpha * iv as f64 + beta) - ch.t_val[idx] as f64;
                let abs_e = err.abs();
                let w = inv_var_t * if abs_e <= huber_delta { 1.0 } else { huber_delta / abs_e };
                let gx = ch.gx[idx] as f64;
                let gy = ch.gy[idx] as f64;
                let ux = ch.ux[idx] as f64;
                let uy = ch.uy[idx] as f64;
                let j = [gx, gy, ux * gx + uy * gy, -uy * gx + ux * gy];

                for r in 0..4 {
                    b_out[r] += w * j[r] * err;
                    for c in r..4 {
                        h_out[r * 4 + c] += w * j[r] * j[c];
                    }
                }
            }
        }
    }

    if build_system {
        for r in 0..4 {
            for c in 0..r {
                h_out[r * 4 + c] = h_out[c * 4 + r];
            }
        }
    }

    if total_zncc.is_finite() {
        Some(total_zncc.clamp(-1.0, 1.0))
    } else {
        None
    }
}

/// 4-DOF 相似变换逆向组合图像对齐（ICIA）亚像素精修。
///
/// 具备以下工程保障：
/// 1. 在线逐通道仿射光度归一化（$(\alpha, \beta)$），抵抗红雾/紫雾/暗夜与亮度漂移；
/// 2. Huber 鲁棒加权 + 4×4 Cholesky 高斯牛顿求解；
/// 3. **单调 ZNCC 保险丝**：若精修过程中 ZNCC 降低或出现非有限数值，绝不返回比初始位姿更差的结果。
pub fn refine_similarity_icia(
    source: IciaSource<'_>,
    tpl: &PreparedIciaTemplate,
    initial: Similarity2D,
    config: IciaConfig,
    scratch: &mut IciaScratch,
) -> Result<IciaResult, CvError> {
    if !initial.is_valid() || tpl.channels.is_empty() {
        return Err(CvError::InvalidImage("ICIA 初始位姿或模板无效".into()));
    }
    let (sw, sh) = source.dimensions();
    if sw < 3 || sh < 3 {
        return Err(CvError::InvalidImage("ICIA 目标图像过小".into()));
    }

    // 转换到以模板中心 (cx, cy) 为锚点的平移坐标
    let (mut tx_c, mut ty_c) = initial.map_point(tpl.cx, tpl.cy);
    let mut scale = initial.scale.clamp(config.scale_bounds.0, config.scale_bounds.1);
    let mut theta = initial.rotation_rad;
    if let Some(lim) = config.max_abs_rotation_rad {
        theta = theta.clamp(-lim, lim);
    }

    let mut h_mat = [0.0f64; 16];
    let mut b_vec = [0.0f64; 4];

    let Some(initial_zncc) = evaluate_zncc_and_system(
        source,
        tpl,
        tx_c,
        ty_c,
        scale,
        theta,
        config.huber_delta,
        true,
        scratch,
        &mut h_mat,
        &mut b_vec,
    ) else {
        return Err(CvError::MatchFailed("ICIA 初始位姿越界或有效像素不足".into()));
    };

    let mut best_zncc = initial_zncc;
    let mut best_state = (tx_c, ty_c, scale, theta);
    let mut converged = false;
    let mut iters_run = 0usize;

    for iter in 0..config.max_iters {
        iters_run = iter + 1;
        if iter > 0 {
            let Some(cur_z) = evaluate_zncc_and_system(
                source,
                tpl,
                tx_c,
                ty_c,
                scale,
                theta,
                config.huber_delta,
                true,
                scratch,
                &mut h_mat,
                &mut b_vec,
            ) else {
                break;
            };
            if cur_z > best_zncc {
                best_zncc = cur_z;
                best_state = (tx_c, ty_c, scale, theta);
            }
        }

        let Some(dp) = cholesky_solve_4x4(&h_mat, &b_vec) else {
            break;
        };

        let dtx = dp[0].clamp(-6.0, 6.0);
        let dty = dp[1].clamp(-6.0, 6.0);
        let dk = dp[2].clamp(-0.15, 0.15);
        let dtheta = dp[3].clamp(-0.20, 0.20);

        let scale_cand = (scale / (1.0 + dk)).clamp(config.scale_bounds.0, config.scale_bounds.1);
        let mut theta_cand = theta - dtheta;
        if let Some(lim) = config.max_abs_rotation_rad {
            theta_cand = theta_cand.clamp(-lim, lim);
        }
        let (sin_c, cos_c) = theta_cand.sin_cos();
        let tx_c_cand = tx_c - scale_cand * (cos_c * dtx - sin_c * dty);
        let ty_c_cand = ty_c - scale_cand * (sin_c * dtx + cos_c * dty);

        let Some(cand_zncc) = evaluate_zncc_and_system(
            source,
            tpl,
            tx_c_cand,
            ty_c_cand,
            scale_cand,
            theta_cand,
            config.huber_delta,
            false,
            scratch,
            &mut h_mat,
            &mut b_vec,
        ) else {
            break;
        };

        if cand_zncc > best_zncc {
            best_zncc = cand_zncc;
            best_state = (tx_c_cand, ty_c_cand, scale_cand, theta_cand);
        }

        // 若单步恶化超过容忍阈值，停止迭代并由单调保险丝回退至 best_state
        if cand_zncc + 0.02 < best_zncc {
            break;
        }

        tx_c = tx_c_cand;
        ty_c = ty_c_cand;
        scale = scale_cand;
        theta = theta_cand;

        if dtx.hypot(dty) < config.eps_translation_px
            && dtheta.abs() < config.eps_rotation_rad
            && dk.abs() < config.eps_scale
        {
            converged = true;
            break;
        }
    }

    let (final_tx_c, final_ty_c, final_scale, final_theta) = best_state;
    let (sin_f, cos_f) = final_theta.sin_cos();
    let final_tx = final_tx_c - final_scale * (cos_f * tpl.cx - sin_f * tpl.cy);
    let final_ty = final_ty_c - final_scale * (sin_f * tpl.cx + cos_f * tpl.cy);

    let final_pose = Similarity2D {
        tx: final_tx,
        ty: final_ty,
        scale: final_scale,
        rotation_rad: final_theta,
        inliers: initial.inliers,
    };
    if !final_pose.is_valid() {
        return Ok(IciaResult {
            pose: initial,
            zncc: initial_zncc,
            iterations: iters_run,
            converged: false,
        });
    }

    Ok(IciaResult {
        pose: final_pose,
        zncc: best_zncc,
        iterations: iters_run,
        converged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_similarity_ransac_recovers_rotation_scale_and_rejects_outliers() {
        let gt = Similarity2D {
            tx: 120.5,
            ty: -42.25,
            scale: 1.35,
            rotation_rad: 32.0_f64.to_radians(),
            inliers: 0,
        };
        let mut src = Vec::new();
        let mut dst = Vec::new();
        for i in 0..30 {
            let x = ((i % 6) as f64) * 30.0 + 10.0;
            let y = ((i / 6) as f64) * 28.0 + 15.0;
            src.push((x, y));
            if i < 24 {
                let (dx, dy) = gt.map_point(x, y);
                let jitter = if i % 3 == 0 { 0.35 } else { -0.2 };
                dst.push((dx + jitter, dy - jitter * 0.5));
            } else {
                // 强外点
                dst.push((x * 0.3 + 500.0, y * 1.9 - 200.0));
            }
        }

        let fit = fit_similarity_ransac(&src, &dst, 3.0, (0.5, 2.5), None).unwrap();
        assert!(fit.inliers >= 24, "expected >= 24 inliers, got {}", fit.inliers);
        assert!((fit.scale - gt.scale).abs() < 0.01, "scale={}", fit.scale);
        assert!(
            (fit.rotation_rad - gt.rotation_rad).abs() < 0.01,
            "rot={}",
            fit.rotation_rad.to_degrees()
        );
        assert!((fit.tx - gt.tx).abs() < 1.0 && (fit.ty - gt.ty).abs() < 1.0);

        // 大样本分支 (> 45)
        let mut src_big = Vec::new();
        let mut dst_big = Vec::new();
        for i in 0..80 {
            let x = ((i % 10) as f64) * 20.0;
            let y = ((i / 10) as f64) * 20.0;
            src_big.push((x, y));
            if i < 65 {
                dst_big.push(gt.map_point(x, y));
            } else {
                dst_big.push((800.0 - x, 900.0 - y));
            }
        }
        let fit_big = fit_similarity_ransac(&src_big, &dst_big, 2.5, (0.5, 2.5), None).unwrap();
        assert!(fit_big.inliers >= 65);
        assert!((fit_big.scale - gt.scale).abs() < 1e-3);
    }

    #[test]
    fn refine_similarity_icia_converges_under_photometric_shift_and_is_monotonic() {
        let (sw, sh) = (160usize, 160usize);
        let (tw, th) = (64usize, 64usize);
        let mut src = vec![0.0f32; sw * sh];
        let eval_field = |x: f64, y: f64| -> f64 {
            120.0
                + 35.0 * (x * 0.14).sin()
                + 28.0 * (y * 0.17).cos()
                + 22.0 * ((x + y) * 0.11).sin()
                + 15.0 * ((x * 0.05) * (y * 0.04)).cos()
        };
        for y in 0..sh {
            for x in 0..sw {
                src[y * sw + x] = eval_field(x as f64, y as f64) as f32;
            }
        }

        // 在源图构造旋转 + 缩放 + 平移 + 强烈仿射光照偏移的模板
        let gt = Similarity2D {
            tx: 44.6,
            ty: 48.2,
            scale: 1.12,
            rotation_rad: (-11.5_f64).to_radians(),
            inliers: 0,
        };
        let mut tpl = vec![0.0f32; tw * th];
        let mut mask = vec![0u8; tw * th];
        for y in 0..th {
            for x in 0..tw {
                let dx = x as f64 - 31.5;
                let dy = y as f64 - 31.5;
                if dx * dx + dy * dy <= 28.0 * 28.0 {
                    mask[y * tw + x] = 255;
                }
                let (sx, sy) = gt.map_point(x as f64, y as f64);
                tpl[y * tw + x] = (0.72 * eval_field(sx, sy) + 38.0) as f32;
            }
        }

        let prep = PreparedIciaTemplate::from_f32_channels(&[&tpl], tw, th, tw, &mask, tw, 1)
            .unwrap()
            .unwrap();
        // 施加明显初始误差：平移 ~3.5 px，缩放偏差 6%，角度偏差 5°
        let init_c = gt.map_point(prep.cx, prep.cy);
        let perturb_theta = gt.rotation_rad + 5.0_f64.to_radians();
        let perturb_scale = gt.scale * 0.94;
        let (sp, cp) = perturb_theta.sin_cos();
        let init_pose = Similarity2D {
            tx: (init_c.0 + 2.8) - perturb_scale * (cp * prep.cx - sp * prep.cy),
            ty: (init_c.1 - 2.3) - perturb_scale * (sp * prep.cx + cp * prep.cy),
            scale: perturb_scale,
            rotation_rad: perturb_theta,
            inliers: 0,
        };

        let mut scratch = IciaScratch::default();
        let res = refine_similarity_icia(
            IciaSource::F32 {
                planes: &[&src],
                width: sw,
                height: sh,
                stride: sw,
            },
            &prep,
            init_pose,
            IciaConfig::default(),
            &mut scratch,
        )
        .unwrap();

        let (est_cx, est_cy) = res.pose.map_point(prep.cx, prep.cy);
        let err_c = (est_cx - init_c.0).hypot(est_cy - init_c.1);
        assert!(res.zncc > 0.98, "expected ZNCC > 0.98, got {}", res.zncc);
        assert!(err_c < 0.15, "center error too large: {err_c}");
        assert!((res.pose.scale - gt.scale).abs() < 0.01, "scale={}", res.pose.scale);
        assert!(
            (res.pose.rotation_rad - gt.rotation_rad).abs().to_degrees() < 0.4,
            "rot_err={}",
            (res.pose.rotation_rad - gt.rotation_rad).abs().to_degrees()
        );
    }

    #[test]
    fn similarity_rejects_degenerate_and_nan_inputs() {
        assert!(
            fit_similarity_ransac(
                &[(0.0, 0.0), (10.0, 10.0)],
                &[(f64::NAN, 0.0), (10.0, 10.0)],
                3.0,
                (0.5, 2.0),
                None,
            )
            .is_none()
        );
        assert!(fit_similarity_ransac(&[(0.0, 0.0)], &[(1.0, 1.0)], 3.0, (0.5, 2.0), None).is_none());
    }
}
