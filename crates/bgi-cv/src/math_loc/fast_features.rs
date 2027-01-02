//! 纯 Rust 多尺度 FAST-9 + Harris + 旋转舵向 256-bit rBRIEF + 4×16-bit MIH 索引 + 空间 Hough 投票。

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::sync::LazyLock;

use crate::CvError;

/// 5 尺度图像金字塔比例（`1.0, 0.707, 0.5, 0.354, 0.25`）。
pub const PYRAMID_SCALES: [f32; 5] = [1.0, 0.707_106_77, 0.5, 0.353_553_38, 0.25];
/// rBRIEF 描述子采样对生成固定随机种子。
pub const RBRIEF_SEED: u64 = 0x5EED_B610_4202_2026;
/// 正北方向预过滤默认环形角容差（`22 / 256 * 360° ≈ ±30.9°`）。
pub const NORTH_UP_ANGLE_TOL_U8: u8 = 22;
/// 全角度旋转回退环形角容差（`±180°`）。
pub const FULL_ANGLE_TOL_U8: u8 = 128;

const FAST_MARGIN: usize = 18;
const NMS_CELL_PX: usize = 8;
const INDEX_GRID_CELL_PX: usize = 16;
const INDEX_GRID_CAP: usize = 12;
const INDEX_MAX_KEYPOINTS: usize = 25_000;

/// 单层灰度金字塔数据。
#[derive(Debug, Clone)]
pub struct PyramidLevel {
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    pub gray: Vec<u8>,
}

/// 5 尺度 `[1,4,6,4,1]/16` 可分离平滑灰度金字塔。
#[derive(Debug, Clone)]
pub struct GrayPyramid {
    pub base_width: usize,
    pub base_height: usize,
    pub levels: Vec<PyramidLevel>,
}

/// 对 `u8` 单通道图像执行 `[1, 4, 6, 4, 1] / 16` 可分离 5-tap 高斯平滑。
/// 使用 5 行环形缓冲（`5 * w * 2B`，5632 宽仅 ~56 KiB）替代全图 `Vec<u16>`（~52 MiB），
/// 输出与原实现逐比特一致且大幅降低峰值 `VmHWM` 与缓存未命中。
fn smooth_14641_u8(src: &[u8], w: usize, h: usize, stride: usize) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let horiz_row = |sy: usize, dst: &mut [u16]| {
        let row = &src[sy * stride..sy * stride + w];
        for x in 0..w {
            let x_m2 = x.saturating_sub(2);
            let x_m1 = x.saturating_sub(1);
            let x_p1 = (x + 1).min(w - 1);
            let x_p2 = (x + 2).min(w - 1);
            dst[x] = row[x_m2] as u16
                + 4 * (row[x_m1] as u16)
                + 6 * (row[x] as u16)
                + 4 * (row[x_p1] as u16)
                + row[x_p2] as u16;
        }
    };

    let mut ring = [
        vec![0u16; w],
        vec![0u16; w],
        vec![0u16; w],
        vec![0u16; w],
        vec![0u16; w],
    ];
    let mut ring_y = [usize::MAX; 5];
    let mut out = vec![0u8; w * h];

    for y in 0..h {
        let ys = [
            y.saturating_sub(2),
            y.saturating_sub(1),
            y,
            (y + 1).min(h - 1),
            (y + 2).min(h - 1),
        ];
        for &sy in &ys {
            let slot = sy % 5;
            if ring_y[slot] != sy {
                horiz_row(sy, &mut ring[slot]);
                ring_y[slot] = sy;
            }
        }
        let r0 = &ring[ys[0] % 5];
        let r1 = &ring[ys[1] % 5];
        let r2 = &ring[ys[2] % 5];
        let r3 = &ring[ys[3] % 5];
        let r4 = &ring[ys[4] % 5];
        let dst = &mut out[y * w..(y + 1) * w];
        for x in 0..w {
            let v = r0[x] as u32
                + 4 * (r1[x] as u32)
                + 6 * (r2[x] as u32)
                + 4 * (r3[x] as u32)
                + r4[x] as u32;
            dst[x] = ((v + 128) >> 8).min(255) as u8;
        }
    }
    out
}

/// 双线性下采样平滑后的图像至目标尺寸 `(dst_w, dst_h)`。
fn resize_bilinear_u8(src: &[u8], src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> Vec<u8> {
    if dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    if src_w == dst_w && src_h == dst_h {
        return src[..src_w * src_h].to_vec();
    }
    let mut out = vec![0u8; dst_w * dst_h];
    let sx_scale = src_w as f32 / dst_w as f32;
    let sy_scale = src_h as f32 / dst_h as f32;
    for y in 0..dst_h {
        let sy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = sy - y0 as f32;
        let row0 = &src[y0 * src_w..(y0 + 1) * src_w];
        let row1 = &src[y1 * src_w..(y1 + 1) * src_w];
        let dst_row = &mut out[y * dst_w..(y + 1) * dst_w];
        for x in 0..dst_w {
            let sx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = sx - x0 as f32;
            let v = (row0[x0] as f32 * (1.0 - fx) + row0[x1] as f32 * fx) * (1.0 - fy)
                + (row1[x0] as f32 * (1.0 - fx) + row1[x1] as f32 * fx) * fy;
            dst_row[x] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

impl GrayPyramid {
    /// 构建 5 尺度金字塔（`[1.0, 0.707, 0.5, 0.354, 0.25]`）。
    pub fn build(
        gray: &[u8],
        width: usize,
        height: usize,
        stride: usize,
    ) -> Result<Self, CvError> {
        if width < 8 || height < 8 || stride < width || gray.len() < (height - 1) * stride + width {
            return Err(CvError::InvalidImage("金字塔输入灰度图像尺寸无效".into()));
        }
        let mut l0 = Vec::with_capacity(width * height);
        for y in 0..height {
            l0.extend_from_slice(&gray[y * stride..y * stride + width]);
        }
        Self::build_owned(l0, width, height)
    }

    /// 零拷贝接管紧凑 `L0` 灰度缓冲并构建 5 尺度金字塔，避免重复分配整张大图。
    pub fn build_owned(l0: Vec<u8>, width: usize, height: usize) -> Result<Self, CvError> {
        if width < 8 || height < 8 || l0.len() < width * height {
            return Err(CvError::InvalidImage("金字塔输入灰度图像尺寸无效".into()));
        }
        let mut l0 = l0;
        l0.truncate(width * height);

        let mut levels = Vec::with_capacity(5);
        levels.push(PyramidLevel {
            width,
            height,
            scale: PYRAMID_SCALES[0],
            gray: l0,
        });

        for &scale in &PYRAMID_SCALES[1..] {
            let prev = levels.last().unwrap();
            let smoothed = smooth_14641_u8(&prev.gray, prev.width, prev.height, prev.width);
            let nw = ((width as f32) * scale).round().max(4.0) as usize;
            let nh = ((height as f32) * scale).round().max(4.0) as usize;
            let down = resize_bilinear_u8(&smoothed, prev.width, prev.height, nw, nh);
            levels.push(PyramidLevel {
                width: nw,
                height: nh,
                scale,
                gray: down,
            });
        }

        Ok(Self {
            base_width: width,
            base_height: height,
            levels,
        })
    }

    /// 返回 `1.0x` 层（索引 0）。
    #[inline]
    pub fn level_1_0(&self) -> &PyramidLevel {
        &self.levels[0]
    }

    /// 返回 `0.5x` 层（索引 2）。
    #[inline]
    pub fn level_0_5(&self) -> &PyramidLevel {
        &self.levels[2]
    }

    /// 返回 `0.25x` 层（索引 4）。
    #[inline]
    pub fn level_0_25(&self) -> &PyramidLevel {
        &self.levels[4]
    }
}

/// FAST-9 + 256-bit 旋转舵向 rBRIEF 关键点（坐标均已折算至原始 `1.0x` 图尺度）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FastKeypoint {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub angle_u8: u8,
    pub score: f32,
    pub desc: [u64; 4],
}

/// 256 对 rBRIEF 高斯采样偏置（半径 `<= 12` 像素，固定种子 `0x5EED_B610_4202_2026`）。
static RBRIEF_PAIRS: LazyLock<[(i8, i8, i8, i8); 256]> = LazyLock::new(|| {
    let mut rng = RBRIEF_SEED;
    let mut next_u64 = || -> u64 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut next_gauss = || -> i8 {
        // 中心极限定理近似：4 个均匀分布之和居中至 [-12, 12]
        let mut s = 0i32;
        for _ in 0..4 {
            s += (next_u64() % 7) as i32 - 3;
        }
        s.clamp(-12, 12) as i8
    };

    let mut pairs = [(0i8, 0i8, 0i8, 0i8); 256];
    for p in &mut pairs {
        let mut x1 = next_gauss();
        let mut y1 = next_gauss();
        let mut x2 = next_gauss();
        let mut y2 = next_gauss();
        if x1 == x2 && y1 == y2 {
            x2 = (x2 + 3).clamp(-12, 12);
            y2 = (y2 - 2).clamp(-12, 12);
        }
        p.0 = x1;
        p.1 = y1;
        p.2 = x2;
        p.3 = y2;
        let _ = (&mut x1, &mut y1);
    }
    pairs
});

const FAST_CIRCLE_OFFSETS: [(isize, isize); 16] = [
    (0, -3),
    (1, -3),
    (2, -2),
    (3, -1),
    (3, 0),
    (3, 1),
    (2, 2),
    (1, 3),
    (0, 3),
    (-1, 3),
    (-2, 2),
    (-3, 1),
    (-3, 0),
    (-3, -1),
    (-2, -2),
    (-1, -3),
];

/// 判断 16 位圆环掩码中是否存在至少 9 个连续 `1` 位。
#[inline(always)]
fn has_fast9_arc(mask16: u32) -> bool {
    let m32 = mask16 | (mask16 << 16);
    let m2 = m32 & (m32 >> 1);
    let m4 = m2 & (m2 >> 2);
    let m8 = m4 & (m4 >> 4);
    (m8 & (m32 >> 8) & 0xFFFF) != 0
}

/// 计算单点 `(x, y)` 处 `5×5` 邻域 Harris 角点响应 `R = det(M) - 0.04 * tr(M)^2`。
#[inline]
fn harris_score_5x5(gray: &[u8], w: usize, x: usize, y: usize) -> f32 {
    let mut ixx = 0.0f32;
    let mut iyy = 0.0f32;
    let mut ixy = 0.0f32;
    for dy in -2isize..=2 {
        let ry = (y as isize + dy) as usize;
        let row_u = &gray[(ry - 1) * w..ry * w];
        let row_c = &gray[ry * w..(ry + 1) * w];
        let row_d = &gray[(ry + 1) * w..(ry + 2) * w];
        for dx in -2isize..=2 {
            let cx = (x as isize + dx) as usize;
            let gx = (row_c[cx + 1] as f32) - (row_c[cx - 1] as f32);
            let gy = (row_d[cx] as f32) - (row_u[cx] as f32);
            ixx += gx * gx;
            iyy += gy * gy;
            ixy += gx * gy;
        }
    }
    let trace = ixx + iyy;
    (ixx * iyy - ixy * ixy) - 0.04 * trace * trace
}

/// 基于 `r = 7` 圆形灰度质心计算局部主方向并量化为 `u8`（`256 == 360°`）。
#[inline]
fn intensity_centroid_angle_u8(gray: &[u8], w: usize, x: usize, y: usize) -> u8 {
    // dy in -7..=7 对应圆内 x 半径 floor(sqrt(49 - dy^2))
    const ROW_HALF_W: [isize; 15] = [0, 3, 4, 5, 6, 6, 6, 7, 6, 6, 6, 5, 4, 3, 0];
    let mut m10 = 0.0f32;
    let mut m01 = 0.0f32;
    for (idx, &hw) in ROW_HALF_W.iter().enumerate() {
        let dy = idx as isize - 7;
        let ry = (y as isize + dy) as usize;
        let row = &gray[ry * w..(ry + 1) * w];
        for dx in -hw..=hw {
            let val = row[(x as isize + dx) as usize] as f32;
            m10 += (dx as f32) * val;
            m01 += (dy as f32) * val;
        }
    }
    let angle = m01.atan2(m10).rem_euclid(TAU);
    ((angle * (256.0 / TAU)).round() as i32).rem_euclid(256) as u8
}

/// rBRIEF 旋转后最大坐标偏移为 `round(sqrt(12²+12²)) = 17`，局部平滑补丁边长为 `35×35`。
const RBRIEF_PATCH_RADIUS: usize = 17;
const RBRIEF_PATCH_SIDE: usize = RBRIEF_PATCH_RADIUS * 2 + 1;
const RBRIEF_PATCH_AREA: usize = RBRIEF_PATCH_SIDE * RBRIEF_PATCH_SIDE;
const RBRIEF_HORIZ_ROWS: usize = RBRIEF_PATCH_SIDE + 4;

/// 针对单个关键点 `(kx, ky)` 周围 `35×35` 区域执行可分离 `[1,4,6,4,1]/16` 平滑，
/// 边界钳制与全图 [`smooth_14641_u8`] 逐比特一致，且完全驻留 L1 缓存（~3.9 KiB）。
fn smooth_local_patch_14641_u8(
    src: &[u8],
    w: usize,
    h: usize,
    kx: usize,
    ky: usize,
    horiz_buf: &mut [u16; RBRIEF_HORIZ_ROWS * RBRIEF_PATCH_SIDE],
    patch_out: &mut [u8; RBRIEF_PATCH_AREA],
) {
    let x0 = kx as isize - RBRIEF_PATCH_RADIUS as isize;
    let y0 = ky as isize - RBRIEF_PATCH_RADIUS as isize;
    let max_x = w.saturating_sub(1);
    let max_y = h.saturating_sub(1);

    for ry in 0..RBRIEF_HORIZ_ROWS {
        let sy = (y0 + ry as isize - 2).clamp(0, max_y as isize) as usize;
        let row = &src[sy * w..(sy + 1) * w];
        let dst = &mut horiz_buf[ry * RBRIEF_PATCH_SIDE..(ry + 1) * RBRIEF_PATCH_SIDE];
        for rx in 0..RBRIEF_PATCH_SIDE {
            let sx = (x0 + rx as isize).clamp(0, max_x as isize) as usize;
            let xm2 = sx.saturating_sub(2);
            let xm1 = sx.saturating_sub(1);
            let xp1 = (sx + 1).min(max_x);
            let xp2 = (sx + 2).min(max_x);
            dst[rx] = row[xm2] as u16
                + 4 * (row[xm1] as u16)
                + 6 * (row[sx] as u16)
                + 4 * (row[xp1] as u16)
                + row[xp2] as u16;
        }
    }

    for py in 0..RBRIEF_PATCH_SIDE {
        let r0 = &horiz_buf[py * RBRIEF_PATCH_SIDE..(py + 1) * RBRIEF_PATCH_SIDE];
        let r1 = &horiz_buf[(py + 1) * RBRIEF_PATCH_SIDE..(py + 2) * RBRIEF_PATCH_SIDE];
        let r2 = &horiz_buf[(py + 2) * RBRIEF_PATCH_SIDE..(py + 3) * RBRIEF_PATCH_SIDE];
        let r3 = &horiz_buf[(py + 3) * RBRIEF_PATCH_SIDE..(py + 4) * RBRIEF_PATCH_SIDE];
        let r4 = &horiz_buf[(py + 4) * RBRIEF_PATCH_SIDE..(py + 5) * RBRIEF_PATCH_SIDE];
        let dst = &mut patch_out[py * RBRIEF_PATCH_SIDE..(py + 1) * RBRIEF_PATCH_SIDE];
        for px in 0..RBRIEF_PATCH_SIDE {
            let v = r0[px] as u32
                + 4 * (r1[px] as u32)
                + 6 * (r2[px] as u32)
                + 4 * (r3[px] as u32)
                + r4[px] as u32;
            dst[px] = ((v + 128) >> 8).min(255) as u8;
        }
    }
}

/// 从 `35×35` 局部平滑补丁抽取 256-bit 旋转舵向 rBRIEF 描述子（与全图版本逐比特一致）。
#[inline]
fn compute_steered_rbrief_from_patch(
    patch: &[u8; RBRIEF_PATCH_AREA],
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    angle_u8: u8,
) -> [u64; 4] {
    let theta = (angle_u8 as f32) * (TAU / 256.0);
    let (sin_t, cos_t) = theta.sin_cos();
    let pairs = &*RBRIEF_PAIRS;
    let mut desc = [0u64; 4];
    let cx = x as f32;
    let cy = y as f32;
    let x0 = x as isize - RBRIEF_PATCH_RADIUS as isize;
    let y0 = y as isize - RBRIEF_PATCH_RADIUS as isize;
    let max_x = w.saturating_sub(1) as isize;
    let max_y = h.saturating_sub(1) as isize;
    let max_p = (RBRIEF_PATCH_SIDE - 1) as isize;

    for word_idx in 0..4 {
        let mut word = 0u64;
        let base = word_idx * 64;
        for bit in 0..64 {
            let (px1, py1, px2, py2) = pairs[base + bit];
            let rx1 = ((cx + cos_t * (px1 as f32) - sin_t * (py1 as f32)).round() as isize)
                .clamp(0, max_x);
            let ry1 = ((cy + sin_t * (px1 as f32) + cos_t * (py1 as f32)).round() as isize)
                .clamp(0, max_y);
            let rx2 = ((cx + cos_t * (px2 as f32) - sin_t * (py2 as f32)).round() as isize)
                .clamp(0, max_x);
            let ry2 = ((cy + sin_t * (px2 as f32) + cos_t * (py2 as f32)).round() as isize)
                .clamp(0, max_y);
            let lx1 = (rx1 - x0).clamp(0, max_p) as usize;
            let ly1 = (ry1 - y0).clamp(0, max_p) as usize;
            let lx2 = (rx2 - x0).clamp(0, max_p) as usize;
            let ly2 = (ry2 - y0).clamp(0, max_p) as usize;
            let v1 = patch[ly1 * RBRIEF_PATCH_SIDE + lx1];
            let v2 = patch[ly2 * RBRIEF_PATCH_SIDE + lx2];
            if v1 < v2 {
                word |= 1u64 << bit;
            }
        }
        desc[word_idx] = word;
    }
    desc
}

/// 对平滑后灰度图在 `(x, y)` 处按舵向角 `angle_u8` 抽取 256-bit rBRIEF 描述子。
#[inline]
fn compute_steered_rbrief(
    smoothed: &[u8],
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    angle_u8: u8,
) -> [u64; 4] {
    let theta = (angle_u8 as f32) * (TAU / 256.0);
    let (sin_t, cos_t) = theta.sin_cos();
    let pairs = &*RBRIEF_PAIRS;
    let mut desc = [0u64; 4];
    let cx = x as f32;
    let cy = y as f32;
    let max_x = w.saturating_sub(1) as isize;
    let max_y = h.saturating_sub(1) as isize;

    for word_idx in 0..4 {
        let mut word = 0u64;
        let base = word_idx * 64;
        for bit in 0..64 {
            let (px1, py1, px2, py2) = pairs[base + bit];
            let rx1 = ((cx + cos_t * (px1 as f32) - sin_t * (py1 as f32)).round() as isize)
                .clamp(0, max_x);
            let ry1 = ((cy + sin_t * (px1 as f32) + cos_t * (py1 as f32)).round() as isize)
                .clamp(0, max_y);
            let rx2 = ((cx + cos_t * (px2 as f32) - sin_t * (py2 as f32)).round() as isize)
                .clamp(0, max_x);
            let ry2 = ((cy + sin_t * (px2 as f32) + cos_t * (py2 as f32)).round() as isize)
                .clamp(0, max_y);
            let v1 = smoothed[(ry1 as usize) * w + (rx1 as usize)];
            let v2 = smoothed[(ry2 as usize) * w + (rx2 as usize)];
            if v1 < v2 {
                word |= 1u64 << bit;
            }
        }
        desc[word_idx] = word;
    }
    desc
}

/// 从已构建好的 5 尺度 [`GrayPyramid`] 提取多尺度 FAST-9 + Harris + rBRIEF 关键点。
pub fn extract_fast_features_from_pyramid(
    pyr: &GrayPyramid,
    mask: Option<&[u8]>,
    mask_stride: usize,
    fast_thresh: u8,
    max_keypoints: usize,
) -> Result<Vec<FastKeypoint>, CvError> {
    if let Some(m) = mask
        && (mask_stride < pyr.base_width
            || m.len() < (pyr.base_height.saturating_sub(1)) * mask_stride + pyr.base_width)
    {
        return Err(CvError::InvalidImage("特征提取掩膜尺寸不足".into()));
    }

    let thresh = fast_thresh as i32;
    let mut all_kps: Vec<FastKeypoint> = Vec::new();
    let per_level_budget = if max_keypoints == 0 {
        usize::MAX
    } else {
        (max_keypoints / 2).max(64)
    };

    for level in &pyr.levels {
        let w = level.width;
        let h = level.height;
        if w <= FAST_MARGIN * 2 + 2 || h <= FAST_MARGIN * 2 + 2 {
            continue;
        }
        let gray = &level.gray;

        let cell_cols = (w / NMS_CELL_PX).max(1);
        let cell_rows = (h / NMS_CELL_PX).max(1);
        let mut cell_best: Vec<(u32, u32, f32)> = vec![(0, 0, 0.0); cell_rows * cell_cols];

        let mut offsets_idx = [0isize; 16];
        for (k, &(dx, dy)) in FAST_CIRCLE_OFFSETS.iter().enumerate() {
            offsets_idx[k] = dy * (w as isize) + dx;
        }

        for y in FAST_MARGIN..(h - FAST_MARGIN) {
            let cy = y / NMS_CELL_PX;
            for x in FAST_MARGIN..(w - FAST_MARGIN) {
                if let Some(m) = mask {
                    let bx = ((x as f32 / level.scale).round() as usize).min(pyr.base_width - 1);
                    let by = ((y as f32 / level.scale).round() as usize).min(pyr.base_height - 1);
                    if m[by * mask_stride + bx] == 0 {
                        continue;
                    }
                }

                let idx = y * w + x;
                let c = gray[idx] as i32;
                let hi = c + thresh;
                let lo = c - thresh;

                // 4 方向快速剪枝（索引 0, 4, 8, 12）
                let p0 = gray[(idx as isize + offsets_idx[0]) as usize] as i32;
                let p4 = gray[(idx as isize + offsets_idx[4]) as usize] as i32;
                let p8 = gray[(idx as isize + offsets_idx[8]) as usize] as i32;
                let p12 = gray[(idx as isize + offsets_idx[12]) as usize] as i32;

                let hi_card = (p0 > hi) as u8 + (p4 > hi) as u8 + (p8 > hi) as u8 + (p12 > hi) as u8;
                let lo_card = (p0 < lo) as u8 + (p4 < lo) as u8 + (p8 < lo) as u8 + (p12 < lo) as u8;
                if hi_card < 2 && lo_card < 2 {
                    continue;
                }

                let mut hi_mask = 0u32;
                let mut lo_mask = 0u32;
                if hi_card >= 2 {
                    for k in 0..16 {
                        let pv = gray[(idx as isize + offsets_idx[k]) as usize] as i32;
                        if pv > hi {
                            hi_mask |= 1u32 << k;
                        }
                    }
                }
                if lo_card >= 2 {
                    for k in 0..16 {
                        let pv = gray[(idx as isize + offsets_idx[k]) as usize] as i32;
                        if pv < lo {
                            lo_mask |= 1u32 << k;
                        }
                    }
                }

                if !(hi_card >= 2 && has_fast9_arc(hi_mask))
                    && !(lo_card >= 2 && has_fast9_arc(lo_mask))
                {
                    continue;
                }

                let score = harris_score_5x5(gray, w, x, y);
                if !score.is_finite() || score <= 0.0 {
                    continue;
                }

                let cx = (x / NMS_CELL_PX).min(cell_cols - 1);
                let cell_idx = cy.min(cell_rows - 1) * cell_cols + cx;
                if score > cell_best[cell_idx].2 {
                    cell_best[cell_idx] = (x as u32, y as u32, score);
                }
            }
        }

        let mut lvl_pts: Vec<(usize, usize, f32)> = cell_best
            .into_iter()
            .filter(|&(_, _, s)| s > 0.0)
            .map(|(x, y, s)| (x as usize, y as usize, s))
            .collect();
        if lvl_pts.is_empty() {
            continue;
        }
        if lvl_pts.len() > per_level_budget {
            lvl_pts.select_nth_unstable_by(per_level_budget, |a, b| b.2.total_cmp(&a.2));
            lvl_pts.truncate(per_level_budget);
        }

        let inv_scale = 1.0 / level.scale;
        // 关键点稀疏时改用 L1 驻留的 35×35 局部平滑补丁，避免对 L0/L1/L2 做二次全图平滑与整帧分配
        if lvl_pts.len().saturating_mul(RBRIEF_PATCH_AREA) < w.saturating_mul(h) {
            let mut horiz_buf = [0u16; RBRIEF_HORIZ_ROWS * RBRIEF_PATCH_SIDE];
            let mut patch_buf = [0u8; RBRIEF_PATCH_AREA];
            for (x, y, score) in lvl_pts {
                let angle_u8 = intensity_centroid_angle_u8(gray, w, x, y);
                smooth_local_patch_14641_u8(gray, w, h, x, y, &mut horiz_buf, &mut patch_buf);
                let desc = compute_steered_rbrief_from_patch(&patch_buf, w, h, x, y, angle_u8);
                all_kps.push(FastKeypoint {
                    x: x as f32 * inv_scale,
                    y: y as f32 * inv_scale,
                    scale: level.scale,
                    angle_u8,
                    score,
                    desc,
                });
            }
        } else {
            let smoothed = smooth_14641_u8(gray, w, h, w);
            for (x, y, score) in lvl_pts {
                let angle_u8 = intensity_centroid_angle_u8(gray, w, x, y);
                let desc = compute_steered_rbrief(&smoothed, w, h, x, y, angle_u8);
                all_kps.push(FastKeypoint {
                    x: x as f32 * inv_scale,
                    y: y as f32 * inv_scale,
                    scale: level.scale,
                    angle_u8,
                    score,
                    desc,
                });
            }
        }
    }

    if max_keypoints > 0 && all_kps.len() > max_keypoints {
        all_kps.select_nth_unstable_by(max_keypoints, |a, b| b.score.total_cmp(&a.score));
        all_kps.truncate(max_keypoints);
    }

    Ok(all_kps)
}

/// 一步式从单通道灰度图提取多尺度 FAST-9 + rBRIEF 关键点。
pub fn extract_fast_features(
    gray: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    mask: Option<&[u8]>,
    fast_thresh: u8,
    max_keypoints: usize,
) -> Result<Vec<FastKeypoint>, CvError> {
    let pyr = GrayPyramid::build(gray, width, height, stride)?;
    extract_fast_features_from_pyramid(&pyr, mask, width, fast_thresh, max_keypoints)
}

#[inline(always)]
fn circ_dist_u8(a: u8, b: u8) -> u8 {
    let d = a.wrapping_sub(b);
    d.min(d.wrapping_neg())
}

#[inline(always)]
fn hamming_256(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    (a[0] ^ b[0]).count_ones()
        + (a[1] ^ b[1]).count_ones()
        + (a[2] ^ b[2]).count_ones()
        + (a[3] ^ b[3]).count_ones()
}

/// 4×16-bit 多索引哈希（MIH）+ 1-bit 多探针（每表 17 探针）二值特征索引。
pub struct BinaryFeatureIndex {
    pub pts: Vec<[f32; 2]>,
    pub scales: Vec<f32>,
    pub angles: Vec<u8>,
    pub descs: Vec<[u64; 4]>,
    /// 4 张 16-bit 表的 CSR 桶偏移（`65537` 项）。
    table_offsets: Vec<Vec<u32>>,
    table_entries: Vec<Vec<u32>>,
}

/// [`BinaryFeatureIndex`] 查询复用缓冲（零分配重复查询）。
#[derive(Debug, Default, Clone)]
pub struct BinaryMatchScratch {
    visited_stamp: Vec<u32>,
    stamp: u32,
}

/// 单对匹配记录（供 Hough 投票与 RANSAC 消费）。
#[derive(Debug, Clone, Copy)]
pub struct FeatureMatchPair {
    pub query_idx: usize,
    pub train_idx: usize,
    pub hamming_dist: u32,
}

impl BinaryFeatureIndex {
    /// 构建二值特征索引，自动实施 `16×16` 空间网格每格 `<= 12` 点上限与 `<= 25,000` 全局预算。
    pub fn build(mut keypoints: Vec<FastKeypoint>, map_w: usize, map_h: usize) -> Self {
        if keypoints.is_empty() {
            return Self {
                pts: Vec::new(),
                scales: Vec::new(),
                angles: Vec::new(),
                descs: Vec::new(),
                table_offsets: Vec::new(),
                table_entries: Vec::new(),
            };
        }

        // 16×16 网格每格截顶 cap=12，防止城市/图标密集区挤占特征预算
        let cols = ((map_w + INDEX_GRID_CELL_PX - 1) / INDEX_GRID_CELL_PX).max(1);
        let rows = ((map_h + INDEX_GRID_CELL_PX - 1) / INDEX_GRID_CELL_PX).max(1);
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); rows * cols];
        for (i, kp) in keypoints.iter().enumerate() {
            let cx = ((kp.x / INDEX_GRID_CELL_PX as f32).floor() as isize)
                .clamp(0, cols as isize - 1) as usize;
            let cy = ((kp.y / INDEX_GRID_CELL_PX as f32).floor() as isize)
                .clamp(0, rows as isize - 1) as usize;
            buckets[cy * cols + cx].push(i);
        }

        let mut kept_indices = Vec::with_capacity(keypoints.len().min(INDEX_MAX_KEYPOINTS));
        for mut list in buckets {
            if list.len() > INDEX_GRID_CAP {
                list.select_nth_unstable_by(INDEX_GRID_CAP, |&a, &b| {
                    keypoints[b].score.total_cmp(&keypoints[a].score)
                });
                list.truncate(INDEX_GRID_CAP);
            }
            kept_indices.extend(list);
        }

        if kept_indices.len() > INDEX_MAX_KEYPOINTS {
            kept_indices.select_nth_unstable_by(INDEX_MAX_KEYPOINTS, |&a, &b| {
                keypoints[b].score.total_cmp(&keypoints[a].score)
            });
            kept_indices.truncate(INDEX_MAX_KEYPOINTS);
        }
        kept_indices.sort_unstable();

        let n = kept_indices.len();
        let mut pts = Vec::with_capacity(n);
        let mut scales = Vec::with_capacity(n);
        let mut angles = Vec::with_capacity(n);
        let mut descs = Vec::with_capacity(n);
        for idx in kept_indices {
            let kp = keypoints[idx];
            pts.push([kp.x, kp.y]);
            scales.push(kp.scale);
            angles.push(kp.angle_u8);
            descs.push(kp.desc);
        }
        keypoints.clear();

        let mut table_offsets = Vec::with_capacity(4);
        let mut table_entries = Vec::with_capacity(4);
        for t in 0..4 {
            let mut counts = vec![0u32; 65536];
            for d in &descs {
                let key = (d[t] & 0xFFFF) as usize;
                counts[key] += 1;
            }
            let mut offsets = vec![0u32; 65537];
            for b in 0..65536 {
                offsets[b + 1] = offsets[b] + counts[b];
            }
            let mut entries = vec![0u32; n];
            let mut cursor = offsets[..65536].to_vec();
            for (i, d) in descs.iter().enumerate() {
                let key = (d[t] & 0xFFFF) as usize;
                entries[cursor[key] as usize] = i as u32;
                cursor[key] += 1;
            }
            table_offsets.push(offsets);
            table_entries.push(entries);
        }

        Self {
            pts,
            scales,
            angles,
            descs,
            table_offsets,
            table_entries,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.pts.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pts.is_empty()
    }

    /// 4×16-bit MIH 1-bit 多探针检索（每表 17 探针，共 68 探针/点）+ 环形方向角预过滤 + Lowe ratio。
    pub fn match_query(
        &self,
        query: &[FastKeypoint],
        angle_tol_u8: u8,
        max_hamming: u32,
        ratio: f32,
        scratch: &mut BinaryMatchScratch,
        out_pairs: &mut Vec<FeatureMatchPair>,
    ) {
        out_pairs.clear();
        let n_train = self.descs.len();
        if n_train == 0 || query.is_empty() || self.table_offsets.len() < 4 {
            return;
        }
        if scratch.visited_stamp.len() != n_train {
            scratch.visited_stamp.resize(n_train, 0);
            scratch.stamp = 0;
        }

        let ratio_num = (ratio.clamp(0.1, 0.99) * 1024.0).round() as u32;

        for (qi, qkp) in query.iter().enumerate() {
            scratch.stamp = scratch.stamp.wrapping_add(1);
            if scratch.stamp == 0 {
                scratch.visited_stamp.fill(0);
                scratch.stamp = 1;
            }
            let stamp = scratch.stamp;

            let mut d0 = u32::MAX;
            let mut d1 = u32::MAX;
            let mut idx0 = 0usize;

            for t in 0..4 {
                let base_key = (qkp.desc[t] & 0xFFFF) as usize;
                let offsets = &self.table_offsets[t];
                let entries = &self.table_entries[t];

                // 17 probes: 原始桶 + 16 个单比特翻转桶
                for probe in 0..17 {
                    let key = if probe == 0 {
                        base_key
                    } else {
                        base_key ^ (1usize << (probe - 1))
                    };
                    let start = offsets[key] as usize;
                    let end = offsets[key + 1] as usize;
                    for &ti_u32 in &entries[start..end] {
                        let ti = ti_u32 as usize;
                        if scratch.visited_stamp[ti] == stamp {
                            continue;
                        }
                        scratch.visited_stamp[ti] = stamp;

                        if angle_tol_u8 < 128
                            && circ_dist_u8(qkp.angle_u8, self.angles[ti]) > angle_tol_u8
                        {
                            continue;
                        }

                        let dist = hamming_256(&qkp.desc, &self.descs[ti]);
                        if dist < d0 {
                            d1 = d0;
                            d0 = dist;
                            idx0 = ti;
                        } else if dist < d1 {
                            d1 = dist;
                        }
                    }
                }
            }

            if d0 <= max_hamming && (d1 == u32::MAX || d0 * 1024 <= d1 * ratio_num) {
                out_pairs.push(FeatureMatchPair {
                    query_idx: qi,
                    train_idx: idx0,
                    hamming_dist: d0,
                });
            }
        }
    }

    /// 正北快筛（`tol=22`）+ 少于 10 对匹配时自动放宽至全角度（`tol=128`）回退。
    pub fn match_query_with_fallback(
        &self,
        query: &[FastKeypoint],
        max_hamming: u32,
        ratio: f32,
        scratch: &mut BinaryMatchScratch,
        out_pairs: &mut Vec<FeatureMatchPair>,
    ) {
        self.match_query(
            query,
            NORTH_UP_ANGLE_TOL_U8,
            max_hamming,
            ratio,
            scratch,
            out_pairs,
        );
        if out_pairs.len() < 10 {
            self.match_query(
                query,
                FULL_ANGLE_TOL_U8,
                max_hamming,
                ratio,
                scratch,
                out_pairs,
            );
        }
    }

    /// 2D 空间 + 尺度/朝向 4D Hough 位姿直方图投票剪枝：在送入 `fit_similarity_ransac` 前剔除大部分错误重复匹配。
    pub fn hough_filter_matches(
        &self,
        query: &[FastKeypoint],
        pairs: &[FeatureMatchPair],
        cell_px: f32,
        out_src: &mut Vec<(f64, f64)>,
        out_dst: &mut Vec<(f64, f64)>,
    ) {
        out_src.clear();
        out_dst.clear();
        if pairs.is_empty() {
            return;
        }
        // 匹配对过少时不做激进 Hough 裁剪，直接交由 RANSAC 检验
        if pairs.len() < 12 {
            for p in pairs {
                let q = query[p.query_idx];
                let t = self.pts[p.train_idx];
                out_src.push((q.x as f64, q.y as f64));
                out_dst.push((t[0] as f64, t[1] as f64));
            }
            return;
        }

        let cell = cell_px.max(16.0);
        // bin key: (angle_bin[0..16), log_scale_bin, tx_bin, ty_bin)
        let mut hist: HashMap<(i32, i32, i32, i32), u32> = HashMap::with_capacity(pairs.len());
        let mut match_bins: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(pairs.len());

        for p in pairs {
            let q = query[p.query_idx];
            let t = self.pts[p.train_idx];
            let t_scale = self.scales[p.train_idx];
            let t_ang = self.angles[p.train_idx];

            let d_ang = t_ang.wrapping_sub(q.angle_u8);
            let ang_bin = ((d_ang as i32 + 8) >> 4) & 15;
            let rel_scale = (q.scale / t_scale.max(0.05)).clamp(0.1, 10.0);
            let scale_bin = (rel_scale.ln() / 0.35).round() as i32;

            let theta = (d_ang as f32) * (TAU / 256.0);
            let (sin_t, cos_t) = theta.sin_cos();
            let pred_tx = t[0] - rel_scale * (cos_t * q.x - sin_t * q.y);
            let pred_ty = t[1] - rel_scale * (sin_t * q.x + cos_t * q.y);
            let tx_bin = (pred_tx / cell).round() as i32;
            let ty_bin = (pred_ty / cell).round() as i32;

            let key = (ang_bin, scale_bin, tx_bin, ty_bin);
            *hist.entry(key).or_insert(0) += 1;
            match_bins.push(key);
        }

        let Some((&best_key, &best_cnt)) = hist.iter().max_by_key(|&(_, &c)| c) else {
            return;
        };
        if best_cnt < 3 {
            for p in pairs {
                let q = query[p.query_idx];
                let t = self.pts[p.train_idx];
                out_src.push((q.x as f64, q.y as f64));
                out_dst.push((t[0] as f64, t[1] as f64));
            }
            return;
        }

        // 保留落入主峰 ±1 邻域桶（环形角度 ±1）的所有候选点
        for (p, &(ab, sb, xb, yb)) in pairs.iter().zip(match_bins.iter()) {
            let da = (ab - best_key.0).rem_euclid(16);
            let ang_ok = da <= 1 || da >= 15;
            let scale_ok = (sb - best_key.1).abs() <= 1;
            let pos_ok = (xb - best_key.2).abs() <= 1 && (yb - best_key.3).abs() <= 1;
            if ang_ok && scale_ok && pos_ok {
                let q = query[p.query_idx];
                let t = self.pts[p.train_idx];
                out_src.push((q.x as f64, q.y as f64));
                out_dst.push((t[0] as f64, t[1] as f64));
            }
        }

        // 保底防护：若滤波后不足 8 对，则回退全部匹配交由 RANSAC 裁决
        if out_src.len() < 8 {
            out_src.clear();
            out_dst.clear();
            for p in pairs {
                let q = query[p.query_idx];
                let t = self.pts[p.train_idx];
                out_src.push((q.x as f64, q.y as f64));
                out_dst.push((t[0] as f64, t[1] as f64));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math_loc::similarity::fit_similarity_ransac;

    #[test]
    fn fast_features_and_binary_index_match_cropped_and_rotated_patch() {
        let (mw, mh) = (360usize, 360usize);
        let mut map = vec![0u8; mw * mh];
        // 构造丰富角点与多尺度棋盘/波纹纹理
        for y in 0..mh {
            for x in 0..mw {
                let fx = x as f32;
                let fy = y as f32;
                let v = 128.0
                    + 55.0 * (fx * 0.17).sin() * (fy * 0.19).cos()
                    + 35.0 * ((fx * 0.08 + fy * 0.11).sin())
                    + 25.0 * (((x / 11) ^ (y / 13)) & 1) as f32;
                map[y * mw + x] = v.clamp(0.0, 255.0) as u8;
            }
        }

        let map_kps = extract_fast_features(&map, mw, mh, mw, None, 15, 5000).unwrap();
        assert!(
            map_kps.len() > 80,
            "expected > 80 map keypoints, got {}",
            map_kps.len()
        );
        let index = BinaryFeatureIndex::build(map_kps, mw, mh);

        // 在地图中心截取 180×180 子区域（正向 + 旋转 20° 两次测试）
        for &deg in &[0.0f32, 20.0f32] {
            let (qw, qh) = (180usize, 180usize);
            let mut query = vec![0u8; qw * qh];
            let rad = deg.to_radians();
            let (sin_t, cos_t) = rad.sin_cos();
            let qcx = (qw as f32 - 1.0) * 0.5;
            let qcy = (qh as f32 - 1.0) * 0.5;
            let gt_cx = 185.0f32;
            let gt_cy = 175.0f32;

            for y in 0..qh {
                for x in 0..qw {
                    let dx = x as f32 - qcx;
                    let dy = y as f32 - qcy;
                    let mx = (gt_cx + cos_t * dx - sin_t * dy).round() as isize;
                    let my = (gt_cy + sin_t * dx + cos_t * dy).round() as isize;
                    if mx >= 0 && my >= 0 && mx < mw as isize && my < mh as isize {
                        query[y * qw + x] = map[my as usize * mw + mx as usize];
                    }
                }
            }

            let q_kps = extract_fast_features(&query, qw, qh, qw, None, 15, 1500).unwrap();
            let mut scratch = BinaryMatchScratch::default();
            let mut pairs = Vec::new();
            index.match_query_with_fallback(&q_kps, 72, 0.85, &mut scratch, &mut pairs);

            let mut src = Vec::new();
            let mut dst = Vec::new();
            index.hough_filter_matches(&q_kps, &pairs, 48.0, &mut src, &mut dst);
            let fit = fit_similarity_ransac(&src, &dst, 4.0, (0.5, 2.0), None)
                .unwrap_or_else(|| panic!("RANSAC failed for deg={deg}, pairs={}", pairs.len()));

            let (est_cx, est_cy) = fit.map_point(qcx as f64, qcy as f64);
            let pos_err = (est_cx - gt_cx as f64).hypot(est_cy - gt_cy as f64);
            assert!(
                fit.inliers >= 8 && pos_err < 3.0,
                "deg={deg}: inliers={}, pos_err={pos_err:.2}",
                fit.inliers
            );
        }
    }

    #[test]
    fn local_patch_rbrief_is_bit_identical_to_full_smooth() {
        let (w, h) = (96usize, 80usize);
        let mut img = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                img[y * w + x] = (((x * 31 + y * 17) ^ (x * y / 5)) & 0xFF) as u8;
            }
        }
        let smoothed = smooth_14641_u8(&img, w, h, w);
        let mut horiz_buf = [0u16; RBRIEF_HORIZ_ROWS * RBRIEF_PATCH_SIDE];
        let mut patch_buf = [0u8; RBRIEF_PATCH_AREA];
        for &(kx, ky) in &[(18usize, 18usize), (47, 39), (w - 19, h - 19), (25, h - 20)] {
            smooth_local_patch_14641_u8(&img, w, h, kx, ky, &mut horiz_buf, &mut patch_buf);
            for ang in (0..=255u8).step_by(17) {
                let d_full = compute_steered_rbrief(&smoothed, w, h, kx, ky, ang);
                let d_patch = compute_steered_rbrief_from_patch(&patch_buf, w, h, kx, ky, ang);
                assert_eq!(d_full, d_patch, "mismatch at ({kx},{ky}) ang={ang}");
            }
        }
    }

    #[test]
    fn steered_rbrief_margin_45deg_and_40x40_edge_do_not_panic() {
        // 40×40 极小图像 + 边缘 (x=18, y=18) 与 45° 旋转（angle_u8=32），验证绝不越界崩溃
        let (w, h) = (40usize, 40usize);
        let mut img = vec![100u8; w * h];
        for y in 0..h {
            for x in 0..w {
                img[y * w + x] = (((x * 17 + y * 29) & 0xFF) as u8).saturating_add(20);
            }
        }
        let smoothed = smooth_14641_u8(&img, w, h, w);
        for &(kx, ky) in &[(18usize, 18usize), (w - 19, h - 19), (16, 16), (w - 17, h - 17)] {
            for &ang in &[32u8, 96, 160, 224] {
                let d = compute_steered_rbrief(&smoothed, w, h, kx, ky, ang);
                assert_ne!(d, [0u64; 4]);
            }
        }
        let kps = extract_fast_features(&img, w, h, w, None, 10, 256).unwrap();
        for kp in &kps {
            assert!(kp.x.is_finite() && kp.y.is_finite());
        }
    }

    #[test]
    fn hough_filter_handles_cross_scale_ratio_correctly() {
        // 真实尺度 s_{q->t} = 2.0 (q.scale=1.0, t.scale=0.5)，注入 20 对一致内点与 20 对误匹配
        let mut train_kps = Vec::new();
        let mut query_kps = Vec::new();
        let mut pairs = Vec::new();
        let true_scale = 2.0f64;
        let true_tx = 300.0f64;
        let true_ty = 150.0f64;

        for i in 0..20 {
            let qx = 20.0 + (i as f32) * 18.0;
            let qy = 30.0 + ((i * 3) as f32) * 11.0;
            let tx = (true_scale as f32) * qx + (true_tx as f32);
            let ty = (true_scale as f32) * qy + (true_ty as f32);
            query_kps.push(FastKeypoint {
                x: qx,
                y: qy,
                scale: 1.0,
                angle_u8: 16,
                score: 100.0,
                desc: [i as u64 + 1, 0, 0, 0],
            });
            train_kps.push(FastKeypoint {
                x: tx,
                y: ty,
                scale: 0.5,
                angle_u8: 16,
                score: 100.0,
                desc: [i as u64 + 1, 0, 0, 0],
            });
            pairs.push(FeatureMatchPair {
                query_idx: i,
                train_idx: i,
                hamming_dist: 0,
            });
        }

        // 加入 20 对分布离散的外点（同样为跨尺度），验证跨尺度 Hough 仅保留一致内点簇
        for j in 0..20 {
            let idx = 20 + j;
            query_kps.push(FastKeypoint {
                x: 50.0 + (j as f32) * 7.0,
                y: 80.0 + (j as f32) * 9.0,
                scale: 1.0,
                angle_u8: 16,
                score: 50.0,
                desc: [idx as u64 + 100, 0, 0, 0],
            });
            train_kps.push(FastKeypoint {
                x: ((j * 173) % 900) as f32 + 20.0,
                y: ((j * 251) % 700) as f32 + 20.0,
                scale: 0.5,
                angle_u8: (j as u8).wrapping_mul(37),
                score: 50.0,
                desc: [idx as u64 + 100, 0, 0, 0],
            });
            pairs.push(FeatureMatchPair {
                query_idx: idx,
                train_idx: idx,
                hamming_dist: 10,
            });
        }

        let index = BinaryFeatureIndex::build(train_kps, 2000, 2000);
        // BinaryFeatureIndex::build 可能按 idx 重排顺序，构造精确 train_idx 映射
        let remapped_pairs: Vec<FeatureMatchPair> = pairs
            .iter()
            .filter_map(|p| {
                let target_desc = if p.train_idx < 20 {
                    [p.train_idx as u64 + 1, 0, 0, 0]
                } else {
                    [p.train_idx as u64 + 100, 0, 0, 0]
                };
                index
                    .descs
                    .iter()
                    .position(|d| *d == target_desc)
                    .map(|ti| FeatureMatchPair {
                        query_idx: p.query_idx,
                        train_idx: ti,
                        hamming_dist: p.hamming_dist,
                    })
            })
            .collect();

        let mut src = Vec::new();
        let mut dst = Vec::new();
        index.hough_filter_matches(&query_kps, &remapped_pairs, 48.0, &mut src, &mut dst);
        assert!(
            src.len() >= 18 && src.len() <= 24,
            "expected cross-scale Hough to retain ~20 inliers and prune outliers, got {}",
            src.len()
        );
        let fit = fit_similarity_ransac(&src, &dst, 3.0, (0.5, 4.0), None).unwrap();
        assert!(fit.inliers >= 18);
        assert!((fit.scale - true_scale).abs() < 0.02, "scale={}", fit.scale);
        assert!((fit.tx - true_tx).abs() < 1.0 && (fit.ty - true_ty).abs() < 1.0);
    }
}
