//! 纯 Rust 1D/2D 复数 FFT、2D 相位相关、对数极坐标 Fourier-Mellin 相似变换与缓存频谱掩膜 ZNCC。

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::{Arc, Mutex, OnceLock};

use crate::CvError;
use crate::math_loc::Similarity2D;
use crate::math_loc::zncc_kernel::{
    PackedZnccTemplate, box_zncc_accumulate_from_integrals, compute_integral_u8_into,
    subpix_fit_grid,
};

/// 单精度复数。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[repr(C)]
pub struct Complex32 {
    pub re: f32,
    pub im: f32,
}

impl Complex32 {
    pub const ZERO: Self = Self { re: 0.0, im: 0.0 };

    #[inline(always)]
    pub const fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    #[inline(always)]
    pub const fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    #[inline(always)]
    pub fn norm_sq(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    #[inline(always)]
    pub fn abs(self) -> f32 {
        self.norm_sq().sqrt()
    }

    #[inline(always)]
    pub fn add(self, rhs: Self) -> Self {
        Self {
            re: self.re + rhs.re,
            im: self.im + rhs.im,
        }
    }

    #[inline(always)]
    pub fn sub(self, rhs: Self) -> Self {
        Self {
            re: self.re - rhs.re,
            im: self.im - rhs.im,
        }
    }

    #[inline(always)]
    pub fn mul(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }

    #[inline(always)]
    pub fn mul_conj(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re + self.im * rhs.im,
            im: self.im * rhs.re - self.re * rhs.im,
        }
    }

    #[inline(always)]
    pub fn scale(self, s: f32) -> Self {
        Self {
            re: self.re * s,
            im: self.im * s,
        }
    }
}

/// 判断整数 `n` 是否为仅含 `{2, 3, 5}` 质因子的平滑 FFT 尺寸。
#[inline]
pub fn is_smooth_235(mut n: usize) -> bool {
    if n == 0 {
        return false;
    }
    while n % 2 == 0 {
        n /= 2;
    }
    while n % 3 == 0 {
        n /= 3;
    }
    while n % 5 == 0 {
        n /= 5;
    }
    n == 1
}

/// 判断平滑尺寸是否对 AVX2 radix-2/4 友好（避免 `5^k` 与 `3²·5` 等全标量高开销分解）。
#[inline]
fn is_avx2_friendly_smooth(n: usize) -> bool {
    if !is_smooth_235(n) {
        return false;
    }
    if n < 32 {
        return true;
    }
    n % 4 == 0 && n % 25 != 0 && !(n % 9 == 0 && n % 5 == 0)
}

/// 返回不小于 `n` 的最小 `{2, 3, 5}` 平滑尺寸（`>= 1`），
/// 在仅增加少量填充（`<= ~8.3%`）时自动升级到 AVX2 友好分解（如 `625→640`, `150→160`, `720→768`），
/// 严格保证幂等性（`next_smooth_size(next_smooth_size(n)) == next_smooth_size(n)`）。
#[inline]
pub fn next_smooth_size(n: usize) -> usize {
    if n <= 1 {
        return 1;
    }
    let mut cur = n;
    while !is_smooth_235(cur) {
        cur += 1;
    }
    if is_avx2_friendly_smooth(cur) {
        return cur;
    }
    let limit = cur + (cur / 12).max(4);
    let mut cand = cur + 1;
    while cand <= limit {
        if is_avx2_friendly_smooth(cand) {
            return cand;
        }
        cand += 1;
    }
    cur
}

#[derive(Debug, Clone)]
struct RadixStage {
    radix: usize,
    m: usize,
    q: usize,
    /// `m == 1` 时为空；否则存储 `(radix - 1) * m` 个旋转因子（第 `s - 1` 组对应 `W_{r*m}^{s*k}`）。
    twiddles_fwd: Vec<Complex32>,
    twiddles_inv: Vec<Complex32>,
}

/// 预计算旋转因子的混合基（2 / 3 / 4 / 5）Stockham 1D FFT 计划。
#[derive(Debug, Clone)]
pub struct FftPlan1D {
    len: usize,
    stages: Vec<RadixStage>,
}

impl FftPlan1D {
    /// 为 `{2, 3, 5}` 平滑长度 `len` 创建 1D FFT 计划。
    pub fn new(len: usize) -> Result<Self, CvError> {
        if !is_smooth_235(len) {
            return Err(CvError::InvalidImage(format!(
                "FFT 长度 {len} 必须为 2/3/5 平滑尺寸"
            )));
        }
        let mut radices = Vec::new();
        let mut rem = len;
        while rem % 4 == 0 {
            radices.push(4);
            rem /= 4;
        }
        while rem % 2 == 0 {
            radices.push(2);
            rem /= 2;
        }
        while rem % 3 == 0 {
            radices.push(3);
            rem /= 3;
        }
        while rem % 5 == 0 {
            radices.push(5);
            rem /= 5;
        }

        let mut stages = Vec::with_capacity(radices.len());
        let mut m = 1usize;
        for radix in radices {
            let q = len / (radix * m);
            let mut twiddles_fwd = Vec::new();
            let mut twiddles_inv = Vec::new();
            if m > 1 {
                let rm = (radix * m) as f32;
                twiddles_fwd.reserve((radix - 1) * m);
                twiddles_inv.reserve((radix - 1) * m);
                for s in 1..radix {
                    for k in 0..m {
                        let angle = -TAU * ((s * k) as f32) / rm;
                        let (sin_a, cos_a) = angle.sin_cos();
                        twiddles_fwd.push(Complex32::new(cos_a, sin_a));
                        twiddles_inv.push(Complex32::new(cos_a, -sin_a));
                    }
                }
            }
            stages.push(RadixStage {
                radix,
                m,
                q,
                twiddles_fwd,
                twiddles_inv,
            });
            m *= radix;
        }

        Ok(Self { len, stages })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// 执行原地 1D 复数 FFT（`inverse == true` 时做未归一化的反向变换）。
    pub fn transform_with_scratch(
        &self,
        data: &mut [Complex32],
        scratch: &mut [Complex32],
        inverse: bool,
    ) {
        if self.len <= 1 || self.stages.is_empty() {
            return;
        }
        debug_assert!(data.len() >= self.len && scratch.len() >= self.len);

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let use_avx2 = std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma");
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        let use_avx2 = false;

        let mut in_is_data = true;
        for stage in &self.stages {
            let (src, dst) = if in_is_data {
                (&data[..self.len], &mut scratch[..self.len])
            } else {
                (&scratch[..self.len], &mut data[..self.len])
            };
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if use_avx2 && stage.m >= 4 && (stage.radix == 2 || stage.radix == 4) {
                unsafe {
                    Self::exec_stage_avx2(stage, src, dst, inverse);
                }
                in_is_data = !in_is_data;
                continue;
            }
            Self::exec_stage(stage, src, dst, inverse);
            in_is_data = !in_is_data;
        }

        if !in_is_data {
            data[..self.len].copy_from_slice(&scratch[..self.len]);
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn exec_stage_avx2(
        stage: &RadixStage,
        src: &[Complex32],
        dst: &mut [Complex32],
        inverse: bool,
    ) {
        #[cfg(target_arch = "x86")]
        use std::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use std::arch::x86_64::*;

        #[inline(always)]
        unsafe fn cmul_avx2(a: __m256, b: __m256) -> __m256 {
            unsafe {
                let b_re = _mm256_moveldup_ps(b);
                let b_im = _mm256_movehdup_ps(b);
                let a_swap = _mm256_permute_ps::<0xB1>(a);
                let prod_im = _mm256_mul_ps(a_swap, b_im);
                _mm256_fmaddsub_ps(a, b_re, prod_im)
            }
        }

        let m = stage.m;
        let q = stage.q;
        let r = stage.radix;
        let qm = q * m;
        let rm = r * m;
        let tw = if inverse {
            &stage.twiddles_inv
        } else {
            &stage.twiddles_fwd
        };

        if r == 2 {
            for j in 0..q {
                let in0 = &src[j * m..j * m + m];
                let in1 = &src[(q + j) * m..(q + j) * m + m];
                let (out0, out1) = dst[j * rm..j * rm + 2 * m].split_at_mut(m);
                let mut k = 0usize;
                unsafe {
                    while k + 4 <= m {
                        let a = _mm256_loadu_ps(in0.as_ptr().add(k) as *const f32);
                        let b_raw = _mm256_loadu_ps(in1.as_ptr().add(k) as *const f32);
                        let w = _mm256_loadu_ps(tw.as_ptr().add(k) as *const f32);
                        let b = cmul_avx2(b_raw, w);
                        _mm256_storeu_ps(out0.as_mut_ptr().add(k) as *mut f32, _mm256_add_ps(a, b));
                        _mm256_storeu_ps(out1.as_mut_ptr().add(k) as *mut f32, _mm256_sub_ps(a, b));
                        k += 4;
                    }
                }
                while k < m {
                    let a = in0[k];
                    let b = in1[k].mul(tw[k]);
                    out0[k] = a.add(b);
                    out1[k] = a.sub(b);
                    k += 1;
                }
            }
        } else {
            // r == 4
            let sign = if inverse { 1.0f32 } else { -1.0f32 };
            let rot_mask = _mm256_set_ps(sign, -sign, sign, -sign, sign, -sign, sign, -sign);
            let tw1 = &tw[0..m];
            let tw2 = &tw[m..2 * m];
            let tw3 = &tw[2 * m..3 * m];
            for j in 0..q {
                let base_in = j * m;
                let base_out = j * rm;
                let mut k = 0usize;
                unsafe {
                    while k + 4 <= m {
                        let x0 = _mm256_loadu_ps(src.as_ptr().add(base_in + k) as *const f32);
                        let x1_raw = _mm256_loadu_ps(src.as_ptr().add(qm + base_in + k) as *const f32);
                        let x2_raw = _mm256_loadu_ps(src.as_ptr().add(2 * qm + base_in + k) as *const f32);
                        let x3_raw = _mm256_loadu_ps(src.as_ptr().add(3 * qm + base_in + k) as *const f32);

                        let w1 = _mm256_loadu_ps(tw1.as_ptr().add(k) as *const f32);
                        let w2 = _mm256_loadu_ps(tw2.as_ptr().add(k) as *const f32);
                        let w3 = _mm256_loadu_ps(tw3.as_ptr().add(k) as *const f32);

                        let x1 = cmul_avx2(x1_raw, w1);
                        let x2 = cmul_avx2(x2_raw, w2);
                        let x3 = cmul_avx2(x3_raw, w3);

                        let t0 = _mm256_add_ps(x0, x2);
                        let t1 = _mm256_sub_ps(x0, x2);
                        let t2 = _mm256_add_ps(x1, x3);
                        let t3 = _mm256_sub_ps(x1, x3);
                        let t3_rot = _mm256_mul_ps(_mm256_permute_ps::<0xB1>(t3), rot_mask);

                        _mm256_storeu_ps(dst.as_mut_ptr().add(base_out + k) as *mut f32, _mm256_add_ps(t0, t2));
                        _mm256_storeu_ps(dst.as_mut_ptr().add(base_out + m + k) as *mut f32, _mm256_add_ps(t1, t3_rot));
                        _mm256_storeu_ps(dst.as_mut_ptr().add(base_out + 2 * m + k) as *mut f32, _mm256_sub_ps(t0, t2));
                        _mm256_storeu_ps(dst.as_mut_ptr().add(base_out + 3 * m + k) as *mut f32, _mm256_sub_ps(t1, t3_rot));
                        k += 4;
                    }
                }
                while k < m {
                    let x0 = src[base_in + k];
                    let x1 = src[qm + base_in + k].mul(tw1[k]);
                    let x2 = src[2 * qm + base_in + k].mul(tw2[k]);
                    let x3 = src[3 * qm + base_in + k].mul(tw3[k]);

                    let t0 = x0.add(x2);
                    let t1 = x0.sub(x2);
                    let t2 = x1.add(x3);
                    let t3 = x1.sub(x3);
                    let t3_rot = Complex32::new(-sign * t3.im, sign * t3.re);

                    dst[base_out + k] = t0.add(t2);
                    dst[base_out + m + k] = t1.add(t3_rot);
                    dst[base_out + 2 * m + k] = t0.sub(t2);
                    dst[base_out + 3 * m + k] = t1.sub(t3_rot);
                    k += 1;
                }
            }
        }
    }

    #[inline]
    fn exec_stage(stage: &RadixStage, src: &[Complex32], dst: &mut [Complex32], inverse: bool) {
        let m = stage.m;
        let q = stage.q;
        let r = stage.radix;
        let qm = q * m;
        let rm = r * m;
        let tw = if inverse {
            &stage.twiddles_inv
        } else {
            &stage.twiddles_fwd
        };

        match r {
            2 => {
                if m == 1 {
                    for j in 0..q {
                        let a = src[j];
                        let b = src[q + j];
                        dst[j * 2] = a.add(b);
                        dst[j * 2 + 1] = a.sub(b);
                    }
                } else {
                    for j in 0..q {
                        let in0 = &src[j * m..j * m + m];
                        let in1 = &src[(q + j) * m..(q + j) * m + m];
                        let (out0, out1) = dst[j * rm..j * rm + 2 * m].split_at_mut(m);
                        for k in 0..m {
                            let a = in0[k];
                            let b = in1[k].mul(tw[k]);
                            out0[k] = a.add(b);
                            out1[k] = a.sub(b);
                        }
                    }
                }
            }
            4 => {
                // inverse -> +i (-90° 共轭为 +90°), forward -> -i
                let sign = if inverse { 1.0f32 } else { -1.0f32 };
                if m == 1 {
                    for j in 0..q {
                        let x0 = src[j];
                        let x1 = src[qm + j];
                        let x2 = src[2 * qm + j];
                        let x3 = src[3 * qm + j];

                        let t0 = x0.add(x2);
                        let t1 = x0.sub(x2);
                        let t2 = x1.add(x3);
                        let t3 = x1.sub(x3);
                        let t3_rot = Complex32::new(-sign * t3.im, sign * t3.re);

                        let base = j * 4;
                        dst[base] = t0.add(t2);
                        dst[base + 1] = t1.add(t3_rot);
                        dst[base + 2] = t0.sub(t2);
                        dst[base + 3] = t1.sub(t3_rot);
                    }
                } else {
                    let tw1 = &tw[0..m];
                    let tw2 = &tw[m..2 * m];
                    let tw3 = &tw[2 * m..3 * m];
                    for j in 0..q {
                        let base_in = j * m;
                        let base_out = j * rm;
                        for k in 0..m {
                            let x0 = src[base_in + k];
                            let x1 = src[qm + base_in + k].mul(tw1[k]);
                            let x2 = src[2 * qm + base_in + k].mul(tw2[k]);
                            let x3 = src[3 * qm + base_in + k].mul(tw3[k]);

                            let t0 = x0.add(x2);
                            let t1 = x0.sub(x2);
                            let t2 = x1.add(x3);
                            let t3 = x1.sub(x3);
                            let t3_rot = Complex32::new(-sign * t3.im, sign * t3.re);

                            dst[base_out + k] = t0.add(t2);
                            dst[base_out + m + k] = t1.add(t3_rot);
                            dst[base_out + 2 * m + k] = t0.sub(t2);
                            dst[base_out + 3 * m + k] = t1.sub(t3_rot);
                        }
                    }
                }
            }
            3 => {
                const COS_2PI_3: f32 = -0.5;
                let sin_2pi_3 = if inverse { 0.866_025_4 } else { -0.866_025_4 };
                for j in 0..q {
                    let base_in = j * m;
                    let base_out = j * rm;
                    for k in 0..m {
                        let x0 = src[base_in + k];
                        let x1 = if m == 1 {
                            src[qm + base_in + k]
                        } else {
                            src[qm + base_in + k].mul(tw[k])
                        };
                        let x2 = if m == 1 {
                            src[2 * qm + base_in + k]
                        } else {
                            src[2 * qm + base_in + k].mul(tw[m + k])
                        };
                        let t1 = x1.add(x2);
                        let t2 = x1.sub(x2);
                        let m_re = x0.re + COS_2PI_3 * t1.re;
                        let m_im = x0.im + COS_2PI_3 * t1.im;
                        let c_re = -sin_2pi_3 * t2.im;
                        let c_im = sin_2pi_3 * t2.re;

                        dst[base_out + k] = x0.add(t1);
                        dst[base_out + m + k] = Complex32::new(m_re + c_re, m_im + c_im);
                        dst[base_out + 2 * m + k] = Complex32::new(m_re - c_re, m_im - c_im);
                    }
                }
            }
            5 => {
                let sign = if inverse { 1.0f32 } else { -1.0f32 };
                const C1: f32 = 0.309_016_97; // cos(2pi/5)
                const C2: f32 = -0.809_017; // cos(4pi/5)
                let s1 = sign * 0.951_056_5; // sin(2pi/5)
                let s2 = sign * 0.587_785_24; // sin(4pi/5)
                for j in 0..q {
                    let base_in = j * m;
                    let base_out = j * rm;
                    for k in 0..m {
                        let x0 = src[base_in + k];
                        let x1 = if m == 1 {
                            src[qm + base_in + k]
                        } else {
                            src[qm + base_in + k].mul(tw[k])
                        };
                        let x2 = if m == 1 {
                            src[2 * qm + base_in + k]
                        } else {
                            src[2 * qm + base_in + k].mul(tw[m + k])
                        };
                        let x3 = if m == 1 {
                            src[3 * qm + base_in + k]
                        } else {
                            src[3 * qm + base_in + k].mul(tw[2 * m + k])
                        };
                        let x4 = if m == 1 {
                            src[4 * qm + base_in + k]
                        } else {
                            src[4 * qm + base_in + k].mul(tw[3 * m + k])
                        };

                        let t1 = x1.add(x4);
                        let t2 = x2.add(x3);
                        let d1 = x1.sub(x4);
                        let d2 = x2.sub(x3);

                        dst[base_out + k] = x0.add(t1).add(t2);

                        let r1 = Complex32::new(x0.re + C1 * t1.re + C2 * t2.re, x0.im + C1 * t1.im + C2 * t2.im);
                        let r2 = Complex32::new(x0.re + C2 * t1.re + C1 * t2.re, x0.im + C2 * t1.im + C1 * t2.im);
                        let i1 = Complex32::new(-(s1 * d1.im + s2 * d2.im), s1 * d1.re + s2 * d2.re);
                        let i2 = Complex32::new(-(s2 * d1.im - s1 * d2.im), s2 * d1.re - s1 * d2.re);

                        dst[base_out + m + k] = r1.add(i1);
                        dst[base_out + 4 * m + k] = r1.sub(i1);
                        dst[base_out + 2 * m + k] = r2.add(i2);
                        dst[base_out + 3 * m + k] = r2.sub(i2);
                    }
                }
            }
            _ => unreachable!("unsupported FFT radix {r}"),
        }
    }
}

/// 2D FFT 复用工作区。
#[derive(Debug, Default, Clone)]
pub struct Fft2DScratch {
    transposed: Vec<Complex32>,
    line_scratch: Vec<Complex32>,
}

static FFT_PLAN_2D_CACHE: OnceLock<Mutex<HashMap<(usize, usize), Arc<FftPlan2D>>>> =
    OnceLock::new();

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn transpose_complex_avx2(src: &[Complex32], dst: &mut [Complex32], w: usize, h: usize) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let w4 = w & !3;
    let h4 = h & !3;
    let mut y = 0usize;
    unsafe {
        while y < h4 {
            let mut x = 0usize;
            while x < w4 {
                let p0 = src.as_ptr().add(y * w + x) as *const f64;
                let p1 = src.as_ptr().add((y + 1) * w + x) as *const f64;
                let p2 = src.as_ptr().add((y + 2) * w + x) as *const f64;
                let p3 = src.as_ptr().add((y + 3) * w + x) as *const f64;

                let r0 = _mm256_loadu_pd(p0);
                let r1 = _mm256_loadu_pd(p1);
                let r2 = _mm256_loadu_pd(p2);
                let r3 = _mm256_loadu_pd(p3);

                let t0 = _mm256_unpacklo_pd(r0, r1);
                let t1 = _mm256_unpackhi_pd(r0, r1);
                let t2 = _mm256_unpacklo_pd(r2, r3);
                let t3 = _mm256_unpackhi_pd(r2, r3);

                let o0 = _mm256_permute2f128_pd::<0x20>(t0, t2);
                let o1 = _mm256_permute2f128_pd::<0x20>(t1, t3);
                let o2 = _mm256_permute2f128_pd::<0x31>(t0, t2);
                let o3 = _mm256_permute2f128_pd::<0x31>(t1, t3);

                let q0 = dst.as_mut_ptr().add(x * h + y) as *mut f64;
                let q1 = dst.as_mut_ptr().add((x + 1) * h + y) as *mut f64;
                let q2 = dst.as_mut_ptr().add((x + 2) * h + y) as *mut f64;
                let q3 = dst.as_mut_ptr().add((x + 3) * h + y) as *mut f64;

                _mm256_storeu_pd(q0, o0);
                _mm256_storeu_pd(q1, o1);
                _mm256_storeu_pd(q2, o2);
                _mm256_storeu_pd(q3, o3);
                x += 4;
            }
            for x_rem in w4..w {
                for dy in 0..4 {
                    dst[x_rem * h + (y + dy)] = src[(y + dy) * w + x_rem];
                }
            }
            y += 4;
        }
    }
    for y_rem in h4..h {
        for x in 0..w {
            dst[x * h + y_rem] = src[y_rem * w + x];
        }
    }
}

fn transpose_complex(src: &[Complex32], dst: &mut [Complex32], w: usize, h: usize) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::is_x86_feature_detected!("avx2") && w >= 4 && h >= 4 {
        unsafe {
            transpose_complex_avx2(src, dst, w, h);
        }
        return;
    }
    for y in 0..h {
        for x in 0..w {
            dst[x * h + y] = src[y * w + x];
        }
    }
}

/// 预计算行/列旋转因子的 2D 复数 FFT 计划。
#[derive(Debug, Clone)]
pub struct FftPlan2D {
    pub width: usize,
    pub height: usize,
    row_plan: FftPlan1D,
    col_plan: FftPlan1D,
}

impl FftPlan2D {
    pub fn new(width: usize, height: usize) -> Result<Self, CvError> {
        Ok(Self {
            width,
            height,
            row_plan: FftPlan1D::new(width)?,
            col_plan: FftPlan1D::new(height)?,
        })
    }

    /// 从全局进程缓存获取或构建 `Arc<FftPlan2D>`，避免逐帧/逐线程重复计算旋转因子三角表。
    pub fn cached(width: usize, height: usize) -> Result<Arc<Self>, CvError> {
        let cache = FFT_PLAN_2D_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(plan) = guard.get(&(width, height)) {
                return Ok(Arc::clone(plan));
            }
        }
        let plan = Arc::new(Self::new(width, height)?);
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .entry((width, height))
            .or_insert_with(|| Arc::clone(&plan));
        Ok(Arc::clone(entry))
    }

    pub fn fft2d_inplace(&self, data: &mut [Complex32], scratch: &mut Fft2DScratch) {
        self.run_2d(data, scratch, false);
    }

    /// 原地 2D 逆向 FFT（已按 `1 / (width * height)` 归一化）。
    pub fn ifft2d_inplace(&self, data: &mut [Complex32], scratch: &mut Fft2DScratch) {
        self.run_2d(data, scratch, true);
        let inv = 1.0 / ((self.width * self.height).max(1) as f32);
        for v in &mut data[..self.width * self.height] {
            v.re *= inv;
            v.im *= inv;
        }
    }

    fn run_2d(&self, data: &mut [Complex32], scratch: &mut Fft2DScratch, inverse: bool) {
        let w = self.width;
        let h = self.height;
        if w == 0 || h == 0 {
            return;
        }
        debug_assert!(data.len() >= w * h);
        let max_dim = w.max(h);
        if scratch.line_scratch.len() < max_dim {
            scratch.line_scratch.resize(max_dim, Complex32::ZERO);
        }

        // 行变换（连续内存切片）
        for y in 0..h {
            let row = &mut data[y * w..(y + 1) * w];
            self.row_plan
                .transform_with_scratch(row, &mut scratch.line_scratch, inverse);
        }

        // 列变换：先做 AVX2 分块转置使每列变成连续内存行，再批量执行 1D FFT 并转置回
        if h > 1 {
            let total = w * h;
            if scratch.transposed.len() < total {
                scratch.transposed.resize(total, Complex32::ZERO);
            }
            transpose_complex(&data[..total], &mut scratch.transposed[..total], w, h);
            for x in 0..w {
                let col_row = &mut scratch.transposed[x * h..(x + 1) * h];
                self.col_plan
                    .transform_with_scratch(col_row, &mut scratch.line_scratch, inverse);
            }
            transpose_complex(&scratch.transposed[..total], &mut data[..total], h, w);
        }
    }
}

/// 2D 相位相关输出结果。
///
/// 约定：若 `query(u, v) ≈ reference(u + dx, v + dy)`，则输出位移 `(dx, dy)` 为正向偏移。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseCorrelationResult {
    pub dx: f32,
    pub dy: f32,
    pub peak: f32,
    pub psr: f32,
}

/// 2D 相位相关复用工作区。
#[derive(Debug, Default, Clone)]
pub struct PhaseCorrelateScratch {
    fft_scratch: Fft2DScratch,
    spec_q: Vec<Complex32>,
    spec_r: Vec<Complex32>,
    corr: Vec<f32>,
}

/// 生成 `[0..n)` 上对称 1D Hann 窗权重。
#[inline]
fn hann_weight(i: usize, n: usize) -> f32 {
    if n <= 1 {
        return 1.0;
    }
    0.5 * (1.0 - (TAU * (i as f32) / ((n - 1) as f32)).cos())
}

/// 在给定 `FftPlan2D` 上执行带 2D Hann 窗、频谱白化、3×3 亚像素峰值与 PSR 评估的 2D 相位相关。
///
/// `window_x` / `window_y` 控制是否在 x/y 方向应用 Hann 窗（对数极坐标旋转角方向应关闭水平窗以保持周期性）。
pub fn phase_correlate_2d_with_plan(
    plan: &FftPlan2D,
    query: &[f32],
    reference: &[f32],
    window_x: bool,
    window_y: bool,
    scratch: &mut PhaseCorrelateScratch,
) -> Result<PhaseCorrelationResult, CvError> {
    let w = plan.width;
    let h = plan.height;
    let len = w * h;
    if w < 4 || h < 4 || query.len() < len || reference.len() < len {
        return Err(CvError::InvalidImage("相位相关输入尺寸不足或无效".into()));
    }

    if scratch.spec_q.len() != len {
        scratch.spec_q.resize(len, Complex32::ZERO);
        scratch.spec_r.resize(len, Complex32::ZERO);
        scratch.corr.resize(len, 0.0);
    }

    let mut mean_q = 0.0f64;
    let mut mean_r = 0.0f64;
    for i in 0..len {
        let qv = query[i];
        let rv = reference[i];
        if !qv.is_finite() || !rv.is_finite() {
            return Err(CvError::InvalidImage("相位相关输入包含 NaN/Inf".into()));
        }
        mean_q += qv as f64;
        mean_r += rv as f64;
    }
    let mq = (mean_q / len as f64) as f32;
    let mr = (mean_r / len as f64) as f32;

    for y in 0..h {
        let wy = if window_y { hann_weight(y, h) } else { 1.0 };
        let row_off = y * w;
        for x in 0..w {
            let wx = if window_x { hann_weight(x, w) } else { 1.0 };
            let win = wx * wy;
            let idx = row_off + x;
            scratch.spec_q[idx] = Complex32::new((query[idx] - mq) * win, 0.0);
            scratch.spec_r[idx] = Complex32::new((reference[idx] - mr) * win, 0.0);
        }
    }

    plan.fft2d_inplace(&mut scratch.spec_q, &mut scratch.fft_scratch);
    plan.fft2d_inplace(&mut scratch.spec_r, &mut scratch.fft_scratch);

    // 交叉功率谱 R = F_ref * conj(F_query) / (|...| + reg) 并抑止 DC
    let mut max_mag = 0.0f32;
    for i in 0..len {
        let c = scratch.spec_r[i].mul_conj(scratch.spec_q[i]);
        let m = c.abs();
        if m > max_mag {
            max_mag = m;
        }
        scratch.spec_r[i] = c;
    }
    let reg = max_mag * 2e-3 + 1e-12;
    scratch.spec_r[0] = Complex32::ZERO;
    for i in 1..len {
        let c = scratch.spec_r[i];
        let m = c.abs();
        scratch.spec_r[i] = c.scale(1.0 / (m + reg));
    }

    plan.ifft2d_inplace(&mut scratch.spec_r, &mut scratch.fft_scratch);

    let half_w = w / 2;
    let half_h = h / 2;
    // fftshift 以便邻域亚像素拟合与 PSR 计算连续
    let mut best_val = f32::NEG_INFINITY;
    let mut best_x = 0usize;
    let mut best_y = 0usize;
    for sy in 0..h {
        let src_y = (sy + h - half_h) % h;
        for sx in 0..w {
            let src_x = (sx + w - half_w) % w;
            let v = scratch.spec_r[src_y * w + src_x].re;
            scratch.corr[sy * w + sx] = v;
            if v.is_finite() && v > best_val {
                best_val = v;
                best_x = sx;
                best_y = sy;
            }
        }
    }
    if !best_val.is_finite() {
        return Err(CvError::MatchFailed("相位相关响应全为非有限值".into()));
    }

    // 相位相关峰值呈现 sinc 分布，使用 Foroosh 解析亚像素公式（循环邻域）
    let xm = (best_x + w - 1) % w;
    let xp = (best_x + 1) % w;
    let ym = (best_y + h - 1) % h;
    let yp = (best_y + 1) % h;
    let r0 = scratch.corr[best_y * w + best_x].max(1e-9);
    let rl = scratch.corr[best_y * w + xm];
    let rr = scratch.corr[best_y * w + xp];
    let ru = scratch.corr[ym * w + best_x];
    let rd = scratch.corr[yp * w + best_x];
    let ox = if rr > rl && rr > 0.0 {
        (rr / (rr + r0)).clamp(-0.5, 0.5)
    } else if rl > 0.0 {
        -(rl / (rl + r0)).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let oy = if rd > ru && rd > 0.0 {
        (rd / (rd + r0)).clamp(-0.5, 0.5)
    } else if ru > 0.0 {
        -(ru / (ru + r0)).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let dx = (best_x as f32 + ox) - half_w as f32;
    let dy = (best_y as f32 + oy) - half_h as f32;

    // Peak-to-Sidelobe Ratio（排除峰值 ±2 邻域）
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut cnt = 0usize;
    for sy in 0..h {
        let dy_p = sy.abs_diff(best_y);
        for sx in 0..w {
            let dx_p = sx.abs_diff(best_x);
            if dx_p <= 2 && dy_p <= 2 {
                continue;
            }
            let v = scratch.corr[sy * w + sx] as f64;
            sum += v;
            sum_sq += v * v;
            cnt += 1;
        }
    }
    let psr = if cnt > 0 {
        let mean = sum / cnt as f64;
        let std = (sum_sq / cnt as f64 - mean * mean).max(0.0).sqrt().max(1e-6);
        ((best_val as f64 - mean) / std) as f32
    } else {
        0.0
    };

    Ok(PhaseCorrelationResult {
        dx,
        dy,
        peak: best_val,
        psr,
    })
}

/// 便捷入口：自动构建平滑尺寸 `FftPlan2D` 并执行 2D 相位相关。
pub fn phase_correlate_2d(
    query: &[f32],
    reference: &[f32],
    width: usize,
    height: usize,
    scratch: &mut PhaseCorrelateScratch,
) -> Result<PhaseCorrelationResult, CvError> {
    if is_smooth_235(width) && is_smooth_235(height) {
        let plan = FftPlan2D::cached(width, height)?;
        return phase_correlate_2d_with_plan(&plan, query, reference, true, true, scratch);
    }
    let fw = next_smooth_size(width);
    let fh = next_smooth_size(height);
    let plan = FftPlan2D::cached(fw, fh)?;
    let mut pq = vec![0.0f32; fw * fh];
    let mut pr = vec![0.0f32; fw * fh];
    for y in 0..height {
        pq[y * fw..y * fw + width].copy_from_slice(&query[y * width..(y + 1) * width]);
        pr[y * fw..y * fw + width].copy_from_slice(&reference[y * width..(y + 1) * width]);
    }
    phase_correlate_2d_with_plan(&plan, &pq, &pr, true, true, scratch)
}

#[inline]
fn bilinear_sample_zero(src: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > (w - 1) as f32 || y > (h - 1) as f32 {
        return 0.0;
    }
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let v00 = src[y0 * w + x0];
    let v10 = src[y0 * w + x1];
    let v01 = src[y1 * w + x0];
    let v11 = src[y1 * w + x1];
    v00 * (1.0 - fx) * (1.0 - fy)
        + v10 * fx * (1.0 - fy)
        + v01 * (1.0 - fx) * fy
        + v11 * fx * fy
}

/// Fourier-Mellin 对数极坐标相似变换求解：
/// 从单通道灰度 `query` (`qw × qh`) 与 `reference` (`rw × rh`) 中恢复 4-DOF `Similarity2D`
/// (`p_ref = scale * R(theta) * p_query + (tx, ty)`) 及验证后的掩膜 ZNCC 得分。
///
/// 流程：
/// 1. 在同比例零填充平滑正方形画布上计算加窗 FFT 对数幅值谱 + 高通滤波；
/// 2. 重采样至对数极坐标网格（$\phi \in [0, \pi)$, $\rho \in [\ln r_{\min}, \ln r_{\max}]$）；
/// 3. 对数极坐标 2D 相位相关提取前 2 个尺度/旋转候选峰；
/// 4. 对每个候选 `(s, theta)` 与 `(s, theta + 180°)` 执行空间变换 + 空间 2D 相位相关消歧 $180^\circ$，
///    并以精确掩膜 ZNCC 验证返回最优解。
#[allow(clippy::too_many_arguments)]
pub fn fourier_mellin_similarity(
    query: &[f32],
    qw: usize,
    qh: usize,
    query_mask: Option<&[u8]>,
    reference: &[f32],
    rw: usize,
    rh: usize,
    scale_range: (f64, f64),
) -> Option<(Similarity2D, f32)> {
    if qw < 16 || qh < 16 || rw < 16 || rh < 16 {
        return None;
    }
    if query.len() < qw * qh || reference.len() < rw * rh {
        return None;
    }
    if let Some(m) = query_mask
        && m.len() < qw * qh
    {
        return None;
    }
    if !scale_range.0.is_finite()
        || !scale_range.1.is_finite()
        || scale_range.0 <= 0.0
        || scale_range.0 > scale_range.1
    {
        return None;
    }

    let n = next_smooth_size(qw.max(qh).max(rw).max(rh).max(128));
    let plan = FftPlan2D::cached(n, n).ok()?;
    let mut fft_scratch = Fft2DScratch::default();

    let compute_log_mag = |img: &[f32], w: usize, h: usize, fft_scratch: &mut Fft2DScratch| -> Option<Vec<f32>> {
        let mut buf = vec![Complex32::ZERO; n * n];
        let cx_i = (w as f32 - 1.0) * 0.5;
        let cy_i = (h as f32 - 1.0) * 0.5;
        let rad = (w.min(h) as f32) * 0.5;

        // 仅在各向同性内切圆内统计均值，消除矩形边框导致的 0°/90° 十字频谱伪影
        let mut sum = 0.0f64;
        let mut w_sum = 0.0f64;
        for y in 0..h {
            let dy = y as f32 - cy_i;
            for x in 0..w {
                let v = img[y * w + x];
                if !v.is_finite() {
                    return None;
                }
                let r = ((x as f32 - cx_i).hypot(dy) / rad).min(1.0);
                let win = 0.5 * (1.0 + (PI * r).cos());
                sum += (v as f64) * (win as f64);
                w_sum += win as f64;
            }
        }
        let mean = (sum / w_sum.max(1.0)) as f32;
        let ox = (n - w) / 2;
        let oy = (n - h) / 2;
        for y in 0..h {
            let dy = y as f32 - cy_i;
            for x in 0..w {
                let r = ((x as f32 - cx_i).hypot(dy) / rad).min(1.0);
                let win = 0.5 * (1.0 + (PI * r).cos());
                let v = (img[y * w + x] - mean) * win;
                buf[(oy + y) * n + (ox + x)] = Complex32::new(v, 0.0);
            }
        }
        plan.fft2d_inplace(&mut buf, fft_scratch);

        // 归一化幅度谱以消除裁剪尺寸差异带来的整体能量倍增
        let mut mean_amp = 0.0f64;
        for c in &buf {
            mean_amp += c.abs() as f64;
        }
        let amp_scale = (buf.len() as f64 / mean_amp.max(1e-9)) as f32;

        // fftshift + log(1 + norm_amp) * 高通滤波器 H(wx, wy)
        let half = n / 2;
        let mut mag = vec![0.0f32; n * n];
        for sy in 0..n {
            let fy = (sy + n - half) % n;
            let wy = (sy as f32 - half as f32) / half as f32;
            let cy = (PI * wy * 0.5).cos();
            for sx in 0..n {
                let fx = (sx + n - half) % n;
                let wx = (sx as f32 - half as f32) / half as f32;
                let cx = (PI * wx * 0.5).cos();
                let c_xy = cx * cy;
                let hp = (1.0 - c_xy) * (2.0 - c_xy);
                let a = buf[fy * n + fx].abs() * amp_scale;
                mag[sy * n + sx] = (1.0 + a).ln() * hp;
            }
        }
        Some(mag)
    };

    let mag_q = compute_log_mag(query, qw, qh, &mut fft_scratch)?;
    let mag_r = compute_log_mag(reference, rw, rh, &mut fft_scratch)?;

    // 对数极坐标网格：phi in [0, pi) (256 bins), rho in [ln(r_min), ln(0.42*n)] (192 bins)
    let n_phi = 256usize;
    let n_rho = 192usize;
    let r_min = (n as f32 * 0.03).max(5.0);
    let r_max = (n as f32 * 0.42).max(r_min * 2.0);
    let ln_r_min = r_min.ln();
    let ln_r_max = r_max.ln();
    let rho_step = (ln_r_max - ln_r_min) / ((n_rho - 1) as f32);
    let phi_step = PI / (n_phi as f32);
    let half = (n as f32) * 0.5;

    let resample_log_polar = |mag: &[f32]| -> Vec<f32> {
        let mut lp = vec![0.0f32; n_phi * n_rho];
        for ir in 0..n_rho {
            let r = (ln_r_min + ir as f32 * rho_step).exp();
            // 对径向端点施加柔和余弦收边，角度维度保持严格周期性
            let taper = if ir < 8 {
                0.5 * (1.0 - (PI * ir as f32 / 8.0).cos())
            } else if ir + 8 >= n_rho {
                0.5 * (1.0 - (PI * (n_rho - 1 - ir) as f32 / 8.0).cos())
            } else {
                1.0
            };
            for ip in 0..n_phi {
                let phi = ip as f32 * phi_step;
                let (sin_p, cos_p) = phi.sin_cos();
                let sx = half + r * cos_p;
                let sy = half + r * sin_p;
                lp[ir * n_phi + ip] = bilinear_sample_zero(mag, n, n, sx, sy) * taper;
            }
        }
        lp
    };

    let lp_q = resample_log_polar(&mag_q);
    let lp_r = resample_log_polar(&mag_r);

    let lp_plan = FftPlan2D::cached(n_phi, n_rho).ok()?;
    let mut pc_scratch = PhaseCorrelateScratch::default();
    let _primary_lp = phase_correlate_2d_with_plan(&lp_plan, &lp_q, &lp_r, false, false, &mut pc_scratch).ok()?;

    // 从相位相关响应图提取前 2 个分离峰（应对强纹理别名峰），并各做 3x3 亚像素拟合
    let half_phi = n_phi / 2;
    let half_rho = n_rho / 2;
    let mut peaks: Vec<(usize, usize, f32)> = Vec::with_capacity(4);
    for _ in 0..2 {
        let mut best_v = f32::NEG_INFINITY;
        let mut bx = 0usize;
        let mut by = 0usize;
        for ry in 0..n_rho {
            for rx in 0..n_phi {
                if peaks
                    .iter()
                    .any(|&(px, py, _)| px.abs_diff(rx).min(n_phi - px.abs_diff(rx)) <= 4 && py.abs_diff(ry) <= 4)
                {
                    continue;
                }
                let v = pc_scratch.corr[ry * n_phi + rx];
                if v > best_v {
                    best_v = v;
                    bx = rx;
                    by = ry;
                }
            }
        }
        if best_v.is_finite() {
            peaks.push((bx, by, best_v));
        }
    }

    let q_cx = (qw as f64 - 1.0) * 0.5;
    let q_cy = (qh as f64 - 1.0) * 0.5;
    let r_cx = (rw as f64 - 1.0) * 0.5;
    let r_cy = (rh as f64 - 1.0) * 0.5;

    // 预计算参考图去均值数组用于空间相位相关与 ZNCC 验真
    let mut best_candidate: Option<(Similarity2D, f32)> = None;
    let mut sp_scratch = PhaseCorrelateScratch::default();
    let mut warped_q = vec![0.0f32; n * n];
    let mut padded_r = vec![0.0f32; n * n];

    let ox_r = (n - rw) / 2;
    let oy_r = (n - rh) / 2;
    let r_mean = (reference[..rw * rh].iter().map(|&v| v as f64).sum::<f64>() / (rw * rh) as f64) as f32;
    for y in 0..rh {
        let wy = hann_weight(y, rh);
        for x in 0..rw {
            let wx = hann_weight(x, rw);
            padded_r[(oy_r + y) * n + (ox_r + x)] = (reference[y * rw + x] - r_mean) * wx * wy;
        }
    }

    let eval_masked_zncc = |pose: Similarity2D| -> Option<f32> {
        let mut sum_t = 0.0f64;
        let mut sum_m = 0.0f64;
        let mut sum_t2 = 0.0f64;
        let mut sum_m2 = 0.0f64;
        let mut sum_tm = 0.0f64;
        let mut cnt = 0usize;
        for y in 0..qh {
            for x in 0..qw {
                if let Some(mask) = query_mask
                    && mask[y * qw + x] == 0
                {
                    continue;
                }
                let (rx, ry) = pose.map_point(x as f64, y as f64);
                if rx < 0.0 || ry < 0.0 || rx > (rw - 1) as f64 || ry > (rh - 1) as f64 {
                    continue;
                }
                let mv = bilinear_sample_zero(reference, rw, rh, rx as f32, ry as f32) as f64;
                let tv = query[y * qw + x] as f64;
                sum_t += tv;
                sum_m += mv;
                sum_t2 += tv * tv;
                sum_m2 += mv * mv;
                sum_tm += tv * mv;
                cnt += 1;
            }
        }
        let min_req = (qw * qh) / 4;
        if cnt < min_req.max(16) {
            return None;
        }
        let n_f = cnt as f64;
        let var_t = (sum_t2 - sum_t * sum_t / n_f).max(0.0);
        let var_m = (sum_m2 - sum_m * sum_m / n_f).max(0.0);
        let cov = sum_tm - (sum_t * sum_m) / n_f;
        let var_floor = n_f * 36.0;
        let zncc = cov / ((var_t + 1e-6).sqrt() * (var_m + var_floor).sqrt());
        if zncc.is_finite() {
            Some(zncc.clamp(-1.0, 1.0) as f32)
        } else {
            None
        }
    };

    for &(bx, by, _) in &peaks {
        let (sub_x, sub_y) = subpix_fit_grid(&pc_scratch.corr, n_phi, n_rho, bx, by);
        let dx_phi = sub_x - half_phi as f32;
        let dy_rho = sub_y - half_rho as f32;

        // 由 L_query(rho, phi) = L_ref(rho - ln s, phi + theta) 推导：
        // dy_rho * rho_step = -ln s => s = exp(-dy_rho * rho_step)
        let scale = (-dy_rho * rho_step).exp() as f64;
        if !scale.is_finite() || scale < scale_range.0 || scale > scale_range.1 {
            continue;
        }
        let theta_base = (dx_phi * phi_step) as f64;

        for &theta in &[theta_base, theta_base + std::f64::consts::PI] {
            // 归一化旋转角至 (-pi, pi]
            let mut theta_norm = (theta + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
            if theta_norm <= -std::f64::consts::PI {
                theta_norm += std::f64::consts::TAU;
            }
            let (sin_t, cos_t) = theta_norm.sin_cos();

            // 将 query 按 (scale, theta_norm) 围绕画布中心重采样至 n×n，用于空间相位相关消歧 180° 与求解平移
            warped_q.fill(0.0);
            let mut q_vals_sum = 0.0f64;
            let mut q_vals_cnt = 0usize;
            for y in 0..qh {
                for x in 0..qw {
                    if let Some(m) = query_mask
                        && m[y * qw + x] == 0
                    {
                        continue;
                    }
                    q_vals_sum += query[y * qw + x] as f64;
                    q_vals_cnt += 1;
                }
            }
            let q_mean = (q_vals_sum / q_vals_cnt.max(1) as f64) as f32;
            let inv_s = 1.0 / scale;
            let half_n = (n as f64 - 1.0) * 0.5;
            for dy in 0..n {
                let uy = dy as f64 - half_n;
                for dx in 0..n {
                    let ux = dx as f64 - half_n;
                    // 逆映射: p_query = (1/s) R(-theta) * u + c_query
                    let qx = inv_s * (cos_t * ux + sin_t * uy) + q_cx;
                    let qy = inv_s * (-sin_t * ux + cos_t * uy) + q_cy;
                    if qx >= 0.0 && qy >= 0.0 && qx <= (qw - 1) as f64 && qy <= (qh - 1) as f64 {
                        if let Some(m) = query_mask {
                            let mx = (qx.round() as usize).min(qw - 1);
                            let my = (qy.round() as usize).min(qh - 1);
                            if m[my * qw + mx] == 0 {
                                continue;
                            }
                        }
                        let v = bilinear_sample_zero(query, qw, qh, qx as f32, qy as f32) - q_mean;
                        warped_q[dy * n + dx] = v;
                    }
                }
            }

            let Ok(sp_res) = phase_correlate_2d_with_plan(
                &plan,
                &warped_q,
                &padded_r,
                false,
                false,
                &mut sp_scratch,
            ) else {
                continue;
            };

            // warped_q 中心 (half_n, half_n) 在 padded_r 中的位置为 (half_n + sp_res.dx, half_n + sp_res.dy)
            // padded_r 中心是 (ox_r + r_cx, oy_r + r_cy) == (half_n_ref_center)
            let ref_center_x = (half_n - ox_r as f64) + sp_res.dx as f64;
            let ref_center_y = (half_n - oy_r as f64) + sp_res.dy as f64;
            // 补偿画布奇偶差异导致的 (half_n - (ox_r + r_cx)) 微小偏置
            let offset_x = (ox_r as f64 + r_cx) - half_n;
            let offset_y = (oy_r as f64 + r_cy) - half_n;
            let est_cx = r_cx + sp_res.dx as f64 - offset_x;
            let est_cy = r_cy + sp_res.dy as f64 - offset_y;
            let _ = (ref_center_x, ref_center_y);

            let tx = est_cx - scale * (cos_t * q_cx - sin_t * q_cy);
            let ty = est_cy - scale * (sin_t * q_cx + cos_t * q_cy);
            let cand_pose = Similarity2D {
                tx,
                ty,
                scale,
                rotation_rad: theta_norm,
                inliers: 0,
            };
            if !cand_pose.is_valid() {
                continue;
            }
            if let Some(zncc) = eval_masked_zncc(cand_pose)
                && best_candidate.is_none_or(|(_, best_z)| zncc > best_z)
            {
                best_candidate = Some((cand_pose, zncc));
            }
        }
    }

    if let Some((mut best_pose, mut best_zncc)) = best_candidate {
        // 利用 4-DOF ICIA 对对数极坐标离散分箱初值做轻量亚像素/亚度精修（单调保险丝保障不会变差）
        let default_mask;
        let mask_slice = if let Some(m) = query_mask {
            m
        } else {
            default_mask = vec![255u8; qw * qh];
            &default_mask
        };
        let step = if qw * qh > 128 * 128 { 2 } else { 1 };
        if let Ok(Some(icia_tpl)) =
            crate::math_loc::similarity::PreparedIciaTemplate::from_f32_channels(
                &[query],
                qw,
                qh,
                qw,
                mask_slice,
                qw,
                step,
            )
        {
            let mut icia_scratch = crate::math_loc::similarity::IciaScratch::default();
            let cfg = crate::math_loc::similarity::IciaConfig {
                max_iters: 8,
                scale_bounds: scale_range,
                ..Default::default()
            };
            if let Ok(res) = crate::math_loc::similarity::refine_similarity_icia(
                crate::math_loc::similarity::IciaSource::F32 {
                    planes: &[reference],
                    width: rw,
                    height: rh,
                    stride: rw,
                },
                &icia_tpl,
                best_pose,
                cfg,
                &mut icia_scratch,
            ) && res.pose.is_valid()
            {
                if let Some(refined_zncc) = eval_masked_zncc(res.pose)
                    && refined_zncc >= best_zncc
                {
                    best_pose = res.pose;
                    best_zncc = refined_zncc;
                }
            }
        }
        return Some((best_pose, best_zncc));
    }

    None
}

/// 单通道静态底图预计算频谱与积分图。
#[derive(Debug, Clone)]
pub struct CachedChannelSpectrum {
    pub channel_idx: usize,
    pub spec: Vec<Complex32>,
    pub integral_sum: Vec<u32>,
    pub integral_sq: Vec<f64>,
    pub integral_stride: usize,
}

/// 静态底图（如 `MapBack_*` `0.1x`/`0.2x` 或 `Teyvat_0_256` 金字塔层）缓存频谱与积分图。
///
/// 每次查询仅需对零均值单位模板执行 1 次前向 FFT + 复数共轭点乘 + 1 次 IFFT，
/// 配合预计算盒式积分图输出与 `FastZnccMatcher::match_slices` 数学等价的逐通道掩膜 ZNCC。
#[derive(Debug, Clone)]
pub struct CachedMapZncc {
    pub map_w: usize,
    pub map_h: usize,
    pub fft_w: usize,
    pub fft_h: usize,
    plan: Arc<FftPlan2D>,
    channels: Vec<CachedChannelSpectrum>,
}

/// [`CachedMapZncc::correlate_masked_zncc`] 复用的工作区。
#[derive(Debug, Default, Clone)]
pub struct CachedZnccScratch {
    fft_scratch: Fft2DScratch,
    tpl_buf: Vec<Complex32>,
    acc: Vec<f32>,
    num: Vec<f32>,
}

impl CachedMapZncc {
    /// 从静态底图的 `u8` 分离通道预计算 2D FFT 频谱与盒式积分图。
    pub fn from_u8_planes(
        planes: &[&[u8]],
        width: usize,
        height: usize,
        stride: usize,
    ) -> Result<Self, CvError> {
        if planes.is_empty() || width == 0 || height == 0 || stride < width {
            return Err(CvError::InvalidImage("缓存频谱底图参数无效".into()));
        }
        let fft_w = next_smooth_size(width);
        let fft_h = next_smooth_size(height);
        let plan = FftPlan2D::cached(fft_w, fft_h)?;
        let mut fft_scratch = Fft2DScratch::default();
        let mut channels = Vec::with_capacity(planes.len());

        for (c, &plane) in planes.iter().enumerate() {
            if plane.len() < (height - 1) * stride + width {
                return Err(CvError::InvalidImage("缓存频谱底图通道长度不足".into()));
            }
            let mut spec = vec![Complex32::ZERO; fft_w * fft_h];
            for y in 0..height {
                let row = &plane[y * stride..y * stride + width];
                let dst = &mut spec[y * fft_w..y * fft_w + width];
                for (d, &s) in dst.iter_mut().zip(row.iter()) {
                    d.re = s as f32;
                }
            }
            plan.fft2d_inplace(&mut spec, &mut fft_scratch);

            let mut integral_sum = Vec::new();
            let mut integral_sq = Vec::new();
            compute_integral_u8_into(
                plane,
                width,
                height,
                stride,
                &mut integral_sum,
                &mut integral_sq,
            )?;

            channels.push(CachedChannelSpectrum {
                channel_idx: c,
                spec,
                integral_sum,
                integral_sq,
                integral_stride: width + 1,
            });
        }

        Ok(Self {
            map_w: width,
            map_h: height,
            fft_w,
            fft_h,
            plan,
            channels,
        })
    }

    pub fn memory_bytes(&self) -> usize {
        self.channels
            .iter()
            .map(|c| {
                c.spec.len() * std::mem::size_of::<Complex32>()
                    + c.integral_sum.len() * std::mem::size_of::<u32>()
                    + c.integral_sq.len() * std::mem::size_of::<f64>()
            })
            .sum()
    }

    /// 计算缓存底图与预打包模板的精确逐通道掩膜 ZNCC，返回最优整数起点 `(x, y)` 与得分。
    pub fn correlate_masked_zncc(
        &self,
        tpl: &PackedZnccTemplate,
        scratch: &mut CachedZnccScratch,
    ) -> Result<((usize, usize), f64), CvError> {
        if tpl.width == 0
            || tpl.height == 0
            || tpl.width > self.map_w
            || tpl.height > self.map_h
            || tpl.unit_planes.is_empty()
        {
            return Err(CvError::InvalidImage("模板尺寸超过底图或模板为空".into()));
        }

        let out_w = self.map_w - tpl.width + 1;
        let out_h = self.map_h - tpl.height + 1;
        let fft_len = self.fft_w * self.fft_h;
        if scratch.tpl_buf.len() != fft_len {
            scratch.tpl_buf.resize(fft_len, Complex32::ZERO);
        }
        if scratch.acc.len() != out_w * out_h {
            scratch.acc.resize(out_w * out_h, 0.0);
        }
        if scratch.num.len() != out_w * out_h {
            scratch.num.resize(out_w * out_h, 0.0);
        }

        let n_planes = tpl.unit_planes.len();
        let mut step = 0usize;
        while step < n_planes {
            if step + 1 < n_planes {
                // 双实数通道打包进单次复数 FFT：Z = T_a + i * T_b，逆变换同时输出 Re=Corr_a、Im=Corr_b
                let (ch_a, weight_a, ref unit_a) = tpl.unit_planes[step];
                let (ch_b, weight_b, ref unit_b) = tpl.unit_planes[step + 1];
                let Some(map_a) = self.channels.get(ch_a) else {
                    return Err(CvError::InvalidImage(format!("缓存底图缺少通道 {ch_a}")));
                };
                let Some(map_b) = self.channels.get(ch_b) else {
                    return Err(CvError::InvalidImage(format!("缓存底图缺少通道 {ch_b}")));
                };

                scratch.tpl_buf.fill(Complex32::ZERO);
                for y in 0..tpl.height {
                    let row_a = &unit_a[y * tpl.width..(y + 1) * tpl.width];
                    let row_b = &unit_b[y * tpl.width..(y + 1) * tpl.width];
                    let dst_row = &mut scratch.tpl_buf[y * self.fft_w..y * self.fft_w + tpl.width];
                    for x in 0..tpl.width {
                        dst_row[x] = Complex32::new(row_a[x], row_b[x]);
                    }
                }

                self.plan
                    .fft2d_inplace(&mut scratch.tpl_buf, &mut scratch.fft_scratch);

                let w = self.fft_w;
                let h = self.fft_h;
                let spec_a = &map_a.spec;
                let spec_b = &map_b.spec;
                let buf = &mut scratch.tpl_buf;

                #[inline(always)]
                fn combine_pair(
                    buf: &mut [Complex32],
                    spec_a: &[Complex32],
                    spec_b: &[Complex32],
                    p: usize,
                    q: usize,
                ) {
                    if p == q {
                        let z = buf[p];
                        let ca = spec_a[p].mul_conj(Complex32::new(z.re, 0.0));
                        let cb = spec_b[p].mul_conj(Complex32::new(z.im, 0.0));
                        buf[p] = Complex32::new(ca.re - cb.im, ca.im + cb.re);
                    } else {
                        let z = buf[p];
                        let zs = buf[q];
                        let ta = Complex32::new(0.5 * (z.re + zs.re), 0.5 * (z.im - zs.im));
                        let tb = Complex32::new(0.5 * (z.im + zs.im), 0.5 * (zs.re - z.re));
                        let ca_p = spec_a[p].mul_conj(ta);
                        let cb_p = spec_b[p].mul_conj(tb);
                        buf[p] = Complex32::new(ca_p.re - cb_p.im, ca_p.im + cb_p.re);
                        let ca_q = spec_a[q].mul(ta);
                        let cb_q = spec_b[q].mul(tb);
                        buf[q] = Complex32::new(ca_q.re - cb_q.im, ca_q.im + cb_q.re);
                    }
                }

                // 自共轭行 v = 0 与（偶数高时）v = h / 2
                for &v in &[0usize, h / 2] {
                    if v == h / 2 && (h % 2 != 0 || v == 0) {
                        continue;
                    }
                    let row_off = v * w;
                    for u in 0..=w / 2 {
                        let u_sym = if u == 0 { 0 } else { w - u };
                        if u <= u_sym {
                            combine_pair(buf, spec_a, spec_b, row_off + u, row_off + u_sym);
                        }
                    }
                }
                // 配对行 1 <= v < (h + 1) / 2
                for v in 1..((h + 1) / 2) {
                    let row_p = v * w;
                    let row_q = (h - v) * w;
                    for u in 0..w {
                        let u_sym = if u == 0 { 0 } else { w - u };
                        combine_pair(buf, spec_a, spec_b, row_p + u, row_q + u_sym);
                    }
                }

                self.plan
                    .ifft2d_inplace(&mut scratch.tpl_buf, &mut scratch.fft_scratch);

                for y in 0..out_h {
                    let src_row = &scratch.tpl_buf[y * self.fft_w..y * self.fft_w + out_w];
                    let dst_row = &mut scratch.num[y * out_w..(y + 1) * out_w];
                    for (d, s) in dst_row.iter_mut().zip(src_row.iter()) {
                        *d = s.re;
                    }
                }
                box_zncc_accumulate_from_integrals(
                    &mut scratch.acc,
                    &scratch.num,
                    &map_a.integral_sum,
                    &map_a.integral_sq,
                    map_a.integral_stride,
                    out_w,
                    out_h,
                    tpl.width,
                    tpl.height,
                    tpl.inv_n,
                    tpl.var_floor_ch,
                    weight_a,
                    step == 0,
                );

                for y in 0..out_h {
                    let src_row = &scratch.tpl_buf[y * self.fft_w..y * self.fft_w + out_w];
                    let dst_row = &mut scratch.num[y * out_w..(y + 1) * out_w];
                    for (d, s) in dst_row.iter_mut().zip(src_row.iter()) {
                        *d = s.im;
                    }
                }
                box_zncc_accumulate_from_integrals(
                    &mut scratch.acc,
                    &scratch.num,
                    &map_b.integral_sum,
                    &map_b.integral_sq,
                    map_b.integral_stride,
                    out_w,
                    out_h,
                    tpl.width,
                    tpl.height,
                    tpl.inv_n,
                    tpl.var_floor_ch,
                    weight_b,
                    false,
                );

                step += 2;
            } else {
                let (ch_idx, weight, ref unit_dense) = tpl.unit_planes[step];
                let Some(map_ch) = self.channels.get(ch_idx) else {
                    return Err(CvError::InvalidImage(format!(
                        "缓存底图缺少通道 {ch_idx}"
                    )));
                };
                scratch.tpl_buf.fill(Complex32::ZERO);
                for y in 0..tpl.height {
                    let src_row = &unit_dense[y * tpl.width..(y + 1) * tpl.width];
                    let dst_row = &mut scratch.tpl_buf[y * self.fft_w..y * self.fft_w + tpl.width];
                    for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                        d.re = s;
                    }
                }

                self.plan
                    .fft2d_inplace(&mut scratch.tpl_buf, &mut scratch.fft_scratch);

                // Corr = IFFT( F_map * conj(F_tpl) )
                for i in 0..fft_len {
                    scratch.tpl_buf[i] = map_ch.spec[i].mul_conj(scratch.tpl_buf[i]);
                }
                self.plan
                    .ifft2d_inplace(&mut scratch.tpl_buf, &mut scratch.fft_scratch);

                for y in 0..out_h {
                    let src_row = &scratch.tpl_buf[y * self.fft_w..y * self.fft_w + out_w];
                    let dst_row = &mut scratch.num[y * out_w..(y + 1) * out_w];
                    for (d, s) in dst_row.iter_mut().zip(src_row.iter()) {
                        *d = s.re;
                    }
                }

                box_zncc_accumulate_from_integrals(
                    &mut scratch.acc,
                    &scratch.num,
                    &map_ch.integral_sum,
                    &map_ch.integral_sq,
                    map_ch.integral_stride,
                    out_w,
                    out_h,
                    tpl.width,
                    tpl.height,
                    tpl.inv_n,
                    tpl.var_floor_ch,
                    weight,
                    step == 0,
                );
                step += 1;
            }
        }

        let mut best_val = f32::NEG_INFINITY;
        let mut best_x = 0usize;
        let mut best_y = 0usize;
        for y in 0..out_h {
            let row = &scratch.acc[y * out_w..(y + 1) * out_w];
            for (x, &v) in row.iter().enumerate() {
                if v.is_finite() && v > best_val {
                    best_val = v;
                    best_x = x;
                    best_y = y;
                }
            }
        }
        if !best_val.is_finite() {
            return Err(CvError::MatchFailed("缓存频谱 ZNCC 结果无效".into()));
        }
        Ok(((best_x, best_y), (best_val as f64).clamp(-1.0, 1.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math_loc::zncc_kernel::{DirectSourceChannels, DirectZnccScratch, direct_masked_zncc_window};

    #[test]
    fn next_smooth_size_avoids_scalar_5_powers_and_is_idempotent() {
        assert_eq!(next_smooth_size(608), 640);
        assert_eq!(next_smooth_size(625), 640);
        assert_eq!(next_smooth_size(150), 160);
        assert_eq!(next_smooth_size(720), 768);
        assert_eq!(next_smooth_size(125), 128);
        for n in 1..=2048 {
            let s = next_smooth_size(n);
            assert!(s >= n && is_smooth_235(s), "n={n} -> s={s}");
            assert_eq!(next_smooth_size(s), s, "not idempotent at n={n} -> s={s}");
        }
    }

    #[test]
    fn fft1d_matches_naive_dft_for_smooth_sizes() {
        for &n in &[16usize, 32, 48, 72, 80, 128] {
            let plan = FftPlan1D::new(n).unwrap();
            let mut input = Vec::with_capacity(n);
            for i in 0..n {
                input.push(Complex32::new(
                    ((i as f32 * 0.37).sin() * 10.0) + (i as f32 * 0.1),
                    (i as f32 * 0.23).cos() * 5.0,
                ));
            }
            let mut fft_out = input.clone();
            let mut scratch = vec![Complex32::ZERO; n];
            plan.transform_with_scratch(&mut fft_out, &mut scratch, false);

            for k in 0..n {
                let mut ref_sum = Complex32::ZERO;
                for t in 0..n {
                    let ang = -TAU * ((k * t) as f32) / (n as f32);
                    let (s, c) = ang.sin_cos();
                    ref_sum = ref_sum.add(input[t].mul(Complex32::new(c, s)));
                }
                assert!(
                    (fft_out[k].re - ref_sum.re).abs() < 1e-2
                        && (fft_out[k].im - ref_sum.im).abs() < 1e-2,
                    "n={n} k={k}: got={:?} ref={:?}",
                    fft_out[k],
                    ref_sum
                );
            }
        }
    }

    #[test]
    fn fft_roundtrip_mixed_radix_matches_input() {
        for &(w, h) in &[(32usize, 32usize), (48, 36), (60, 45), (128, 96)] {
            let plan = FftPlan2D::new(w, h).unwrap();
            let mut scratch = Fft2DScratch::default();
            let mut orig = Vec::with_capacity(w * h);
            for y in 0..h {
                for x in 0..w {
                    orig.push(Complex32::new(
                        ((x as f32 * 7.0 + y as f32 * 13.0) * 0.13).sin() * 25.0 + 40.0,
                        ((x as f32 * 3.0 - y as f32 * 5.0) * 0.09).cos() * 10.0,
                    ));
                }
            }
            let mut buf = orig.clone();
            plan.fft2d_inplace(&mut buf, &mut scratch);
            plan.ifft2d_inplace(&mut buf, &mut scratch);

            for (a, b) in orig.iter().zip(buf.iter()) {
                assert!(
                    (a.re - b.re).abs() < 1e-3 && (a.im - b.im).abs() < 1e-3,
                    "size=({w}x{h}) roundtrip diff: ({}, {}) vs ({}, {})",
                    a.re,
                    a.im,
                    b.re,
                    b.im
                );
            }
        }
    }

    #[test]
    fn phase_correlate_2d_recovers_subpixel_shift() {
        let (w, h) = (128usize, 128usize);
        let field = |x: f32, y: f32| -> f32 {
            let mut acc = 100.0f32;
            for k in 1..=12 {
                let kf = k as f32;
                let wx = 0.13 * kf + 0.05;
                let wy = 0.17 * kf - 0.03;
                acc += (18.0 / kf.sqrt()) * (wx * x + wy * y + kf).sin();
                acc += (14.0 / kf.sqrt()) * (wy * x - wx * y + 0.7 * kf).cos();
            }
            acc
        };
        let mut ref_img = vec![0.0f32; w * h];
        let mut query_img = vec![0.0f32; w * h];
        let (dx_gt, dy_gt) = (11.35f32, -7.65f32);
        for y in 0..h {
            for x in 0..w {
                ref_img[y * w + x] = field(x as f32, y as f32);
                query_img[y * w + x] = field(x as f32 + dx_gt, y as f32 + dy_gt);
            }
        }
        let mut scratch = PhaseCorrelateScratch::default();
        let res = phase_correlate_2d(&query_img, &ref_img, w, h, &mut scratch).unwrap();
        assert!(res.psr > 15.0, "expected high PSR, got {}", res.psr);
        assert!(
            (res.dx - dx_gt).abs() < 0.25 && (res.dy - dy_gt).abs() < 0.25,
            "expected ({dx_gt}, {dy_gt}), got ({}, {})",
            res.dx,
            res.dy
        );

        // 退化与 NaN 输入防护
        let mut bad = ref_img.clone();
        bad[10] = f32::NAN;
        assert!(phase_correlate_2d(&bad, &ref_img, w, h, &mut scratch).is_err());
        assert!(phase_correlate_2d(&[1.0; 4], &[1.0; 4], 2, 2, &mut scratch).is_err());
        assert!(fourier_mellin_similarity(&bad, w, h, None, &ref_img, w, h, (0.7, 1.5)).is_none());
        assert!(fourier_mellin_similarity(&[1.0; 16], 4, 4, None, &ref_img, w, h, (0.7, 1.5)).is_none());
    }

    #[test]
    fn fourier_mellin_recovers_rotations_and_scales() {
        let (rw, rh) = (220usize, 220usize);
        let (qw, qh) = (110usize, 110usize);
        let field = |x: f64, y: f64| -> f32 {
            (120.0
                + 38.0 * (x * 0.17).sin()
                + 32.0 * (y * 0.21).cos()
                + 26.0 * ((x * 0.13 + y * 0.09)).sin()
                + 20.0 * ((x * 0.08 - y * 0.14)).cos()
                + 12.0 * ((x * 0.31).sin() * (y * 0.27).cos())) as f32
        };

        let mut reference = vec![0.0f32; rw * rh];
        for y in 0..rh {
            for x in 0..rw {
                reference[y * rw + x] = field(x as f64, y as f64);
            }
        }

        let cases = [
            (-45.0f64, 1.0f64),
            (30.0f64, 1.0f64),
            (90.0f64, 1.0f64),
            (180.0f64, 1.0f64),
            (0.0f64, 0.80f64),
            (0.0f64, 1.25f64),
            (25.0f64, 1.20f64),
        ];

        for &(deg, scale_gt) in &cases {
            let rad_gt = deg.to_radians();
            let (sin_t, cos_t) = rad_gt.sin_cos();
            let qcx = (qw as f64 - 1.0) * 0.5;
            let qcy = (qh as f64 - 1.0) * 0.5;
            let target_cx = 118.0f64;
            let target_cy = 104.0f64;
            let mut query = vec![0.0f32; qw * qh];
            let mut mask = vec![0u8; qw * qh];
            for y in 0..qh {
                for x in 0..qw {
                    let dx = x as f64 - qcx;
                    let dy = y as f64 - qcy;
                    if dx * dx + dy * dy <= 48.0 * 48.0 {
                        mask[y * qw + x] = 255;
                    }
                    let rx = target_cx + scale_gt * (cos_t * dx - sin_t * dy);
                    let ry = target_cy + scale_gt * (sin_t * dx + cos_t * dy);
                    query[y * qw + x] = field(rx, ry);
                }
            }

            let (fit, zncc) = fourier_mellin_similarity(
                &query,
                qw,
                qh,
                Some(&mask),
                &reference,
                rw,
                rh,
                (0.65, 1.60),
            )
            .unwrap_or_else(|| panic!("FM failed for deg={deg}, scale={scale_gt}"));

            let (est_cx, est_cy) = fit.map_point(qcx, qcy);
            let pos_err = (est_cx - target_cx).hypot(est_cy - target_cy);
            let ang_err = ((fit.rotation_deg() as f64 - deg + 180.0).rem_euclid(360.0) - 180.0).abs();
            let scale_err = (fit.scale - scale_gt).abs();
            assert!(
                zncc > 0.85 && pos_err < 2.5 && ang_err < 2.5 && scale_err < 0.05,
                "FM case (deg={deg}, scale={scale_gt}): got (center=({est_cx:.2},{est_cy:.2}) pos_err={pos_err:.2}, rot={:.2} ang_err={ang_err:.2}, s={:.3}, zncc={zncc:.3})",
                fit.rotation_deg(),
                fit.scale
            );
        }
    }

    #[test]
    fn cached_map_zncc_matches_direct_window_zncc() {
        let (mw, mh) = (80usize, 70usize);
        let (tw, th) = (24usize, 24usize);
        let mut map_u8 = vec![0u8; mw * mh];
        for y in 0..mh {
            for x in 0..mw {
                let fx = x as f32;
                let fy = y as f32;
                let blob = 50.0 * (-((fx - 43.0).powi(2) + (fy - 34.0).powi(2)) / 90.0).exp();
                let v = 100.0
                    + blob
                    + 30.0 * (fx * 0.21).sin()
                    + 28.0 * (fy * 0.17).cos()
                    + 22.0 * ((fx * 0.13 + fy * 0.29)).sin();
                map_u8[y * mw + x] = v.clamp(10.0, 245.0) as u8;
            }
        }
        let (gt_x, gt_y) = (31usize, 22usize);
        let mut tpl_u8 = vec![0u8; tw * th];
        let mut mask = vec![255u8; tw * th];
        for y in 0..th {
            for x in 0..tw {
                tpl_u8[y * tw + x] = map_u8[(gt_y + y) * mw + (gt_x + x)];
            }
        }
        // 全框掩膜下，CachedMapZncc（盒式分母）与 direct_masked_zncc_window 必须数值完全一致
        let tpl = PackedZnccTemplate::from_u8_channels(&[&tpl_u8], tw, th, tw, &mask, tw)
            .unwrap()
            .unwrap();
        let cached = CachedMapZncc::from_u8_planes(&[&map_u8], mw, mh, mw).unwrap();
        let mut c_scratch = CachedZnccScratch::default();
        let ((cx, cy), c_score) = cached.correlate_masked_zncc(&tpl, &mut c_scratch).unwrap();
        assert_eq!((cx, cy), (gt_x, gt_y));
        assert!(c_score > 0.97, "expected c_score > 0.97, got {c_score}");

        // 也验证带圆形掩膜时同样能稳定命中峰值
        for y in 0..th {
            for x in 0..tw {
                let dx = x as f32 - 11.5;
                let dy = y as f32 - 11.5;
                if dx * dx + dy * dy > 10.5 * 10.5 {
                    mask[y * tw + x] = 0;
                }
            }
        }
        let tpl_circle = PackedZnccTemplate::from_u8_channels(&[&tpl_u8], tw, th, tw, &mask, tw)
            .unwrap()
            .unwrap();
        let ((ccx, ccy), cc_score) = cached.correlate_masked_zncc(&tpl_circle, &mut c_scratch).unwrap();
        assert!(
            ccx.abs_diff(gt_x) <= 2 && ccy.abs_diff(gt_y) <= 2,
            "circular coarse peak ({ccx}, {ccy}) too far from ({gt_x}, {gt_y})"
        );
        assert!(cc_score > 0.90);

        let mut d_scratch = DirectZnccScratch::default();
        let (_, d_score) = direct_masked_zncc_window(
            DirectSourceChannels::U8 {
                planes: &[&map_u8],
                width: mw,
                height: mh,
                stride: mw,
            },
            &tpl,
            gt_x,
            gt_y,
            1,
            1,
            &mut d_scratch,
        )
        .unwrap();
        assert!((c_score - d_score).abs() < 1e-3, "c={c_score} d={d_score}");
    }

    #[test]
    fn cached_map_zncc_3ch_paired_fft_matches_direct_window_zncc() {
        // 奇数平滑尺寸 (75×45) 验证双实数通道打包（含 Nyquist/非偶数行配对）与 3 通道合并
        let (mw, mh) = (75usize, 45usize);
        let (tw, th) = (20usize, 18usize);
        let mut p0 = vec![0u8; mw * mh];
        let mut p1 = vec![0u8; mw * mh];
        let mut p2 = vec![0u8; mw * mh];
        for y in 0..mh {
            for x in 0..mw {
                let fx = x as f32;
                let fy = y as f32;
                let blob = 55.0 * (-((fx - 41.0).powi(2) + (fy - 24.0).powi(2)) / 70.0).exp();
                p0[y * mw + x] = (95.0 + blob + 30.0 * (fx * 0.23).sin() + 25.0 * (fy * 0.19).cos()).clamp(5.0, 250.0) as u8;
                p1[y * mw + x] = (115.0 + blob * 0.8 + 28.0 * (fx * 0.17 + 0.4).cos() + 22.0 * (fy * 0.27).sin()).clamp(5.0, 250.0) as u8;
                p2[y * mw + x] = (105.0 + blob * 1.1 + 32.0 * ((fx + fy) * 0.15).sin()).clamp(5.0, 250.0) as u8;
            }
        }

        let (gt_x, gt_y) = (31usize, 15usize);
        let mut t0 = vec![0u8; tw * th];
        let mut t1 = vec![0u8; tw * th];
        let mut t2 = vec![0u8; tw * th];
        let mask = vec![255u8; tw * th];
        for y in 0..th {
            for x in 0..tw {
                let idx = (gt_y + y) * mw + (gt_x + x);
                t0[y * tw + x] = p0[idx];
                t1[y * tw + x] = p1[idx];
                t2[y * tw + x] = p2[idx];
            }
        }

        let tpl = PackedZnccTemplate::from_u8_channels(&[&t0, &t1, &t2], tw, th, tw, &mask, tw)
            .unwrap()
            .unwrap();
        assert_eq!(tpl.unit_planes.len(), 3);
        let cached = CachedMapZncc::from_u8_planes(&[&p0, &p1, &p2], mw, mh, mw).unwrap();
        let mut c_scratch = CachedZnccScratch::default();
        let ((cx, cy), c_score) = cached.correlate_masked_zncc(&tpl, &mut c_scratch).unwrap();
        assert_eq!((cx, cy), (gt_x, gt_y));

        let mut d_scratch = DirectZnccScratch::default();
        let (_, d_score) = direct_masked_zncc_window(
            DirectSourceChannels::U8 {
                planes: &[&p0, &p1, &p2],
                width: mw,
                height: mh,
                stride: mw,
            },
            &tpl,
            gt_x,
            gt_y,
            1,
            1,
            &mut d_scratch,
        )
        .unwrap();
        assert!((c_score - d_score).abs() < 1e-3, "3ch paired c={c_score} d={d_score}");
    }
}
