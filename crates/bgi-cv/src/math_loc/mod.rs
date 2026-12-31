//! 纯 Rust 小地图与大地图数学定位核心模块。
//!
//! 包含：
//! - [`fft2d`]: 纯 Rust 1D/2D 复数 FFT、2D 相位相关、对数极坐标 Fourier-Mellin 相似变换与缓存频谱掩膜 ZNCC 加速；
//! - [`similarity`]: 4-DOF 相似变换 RANSAC + Kabsch/Umeyama + Huber-IRLS 与 4-DOF ICIA 逆向组合亚像素精修；
//! - [`fast_features`]: 多尺度 FAST-9 + Harris + 旋转舵向 256-bit rBRIEF + 4×16-bit MIH 索引 + 空间 Hough 投票；
//! - [`zncc_kernel`]: 预打包活跃像素局部窗口直接 AVX2/FMA 掩膜 ZNCC、单遍积分图与 128 维 `u8` 点积核。

pub mod fast_features;
pub mod fft2d;
pub mod similarity;
pub mod zncc_kernel;

/// 统一 4 自由度二维相似变换：`q = scale * R(rotation_rad) * p + (tx, ty)`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Similarity2D {
    pub tx: f64,
    pub ty: f64,
    pub scale: f64,
    pub rotation_rad: f64,
    pub inliers: usize,
}

impl Similarity2D {
    /// 构造无旋转（纯平移+等比缩放）相似变换。
    #[inline]
    pub const fn from_translation_scale(tx: f64, ty: f64, scale: f64, inliers: usize) -> Self {
        Self {
            tx,
            ty,
            scale,
            rotation_rad: 0.0,
            inliers,
        }
    }

    /// 将查询坐标 `(x, y)` 映射至目标地图坐标。
    #[inline]
    pub fn map_point(self, x: f64, y: f64) -> (f64, f64) {
        let (sin_t, cos_t) = self.rotation_rad.sin_cos();
        let rx = cos_t * x - sin_t * y;
        let ry = sin_t * x + cos_t * y;
        (self.scale * rx + self.tx, self.scale * ry + self.ty)
    }

    /// 返回归一化到 `(-180.0, 180.0]` 的旋转角（度）。
    #[inline]
    pub fn rotation_deg(self) -> f32 {
        wrap_angle_deg_signed(self.rotation_rad.to_degrees() as f32)
    }

    /// 检查变换参数是否均为有限实数且缩放为正。
    #[inline]
    pub fn is_valid(self) -> bool {
        self.tx.is_finite()
            && self.ty.is_finite()
            && self.scale.is_finite()
            && self.scale > 0.0
            && self.rotation_rad.is_finite()
    }
}

/// 扩展小地图位姿输出（保留既有 [`crate::teyvat_minimap::MiniMapMatchOutput`] 全部字段，并补充缩放/旋转与浮点角色朝向）。
#[derive(Debug, Clone, Copy)]
pub struct MiniMapPoseOutput {
    pub base: crate::teyvat_minimap::MiniMapMatchOutput,
    pub map_scale: f32,
    pub map_rotation_deg: f32,
    pub character_angle: Option<f32>,
}

/// 大地图定位置信来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BigMapMatchSource {
    Features,
    DenseTracking,
    DenseRescue,
    BaselineSift,
}

/// 扩展大地图位姿输出（保留既有 [`crate::sift_map::BigMapRectMatch`]，并补充归一化缩放、原神缩放等级与地图旋转角）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigMapPoseOutput {
    pub rect: crate::sift_map::BigMapRectMatch,
    pub scale: f32,
    pub zoom: f32,
    pub rotation_deg: f32,
    pub match_source: BigMapMatchSource,
}

/// 将角度归一化至 `(-180.0, 180.0]`。
#[inline]
pub fn wrap_angle_deg_signed(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut wrapped = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped <= -180.0 {
        wrapped += 360.0;
    }
    if wrapped == -0.0 {
        0.0
    } else {
        wrapped
    }
}

/// 将角度归一化至 `[0.0, 360.0)`。
#[inline]
pub fn wrap_angle_deg_360(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let w = deg.rem_euclid(360.0);
    if w >= 360.0 || w == -0.0 { 0.0 } else { w }
}

/// 计算两个角度（度）之间的最短有向环形差 `a - b`，范围 `(-180.0, 180.0]`。
#[inline]
pub fn shortest_angle_diff_deg(a: f32, b: f32) -> f32 {
    wrap_angle_deg_signed(a - b)
}

/// 校准稠密追踪路径（`DenseTracking`，`zncc >= 0.72`）的等价内点数（范围 `[16, 48]`）。
#[inline]
pub fn calibrated_dense_tracking_inliers(zncc: f64) -> usize {
    if !zncc.is_finite() {
        return 16;
    }
    (16 + ((zncc - 0.72) / 0.28 * 32.0).round() as isize).clamp(16, 48) as usize
}

/// 校准全局稠密救援路径（`DenseRescue`，`zncc >= 0.58`）的等价内点数（范围 `[8, 32]`）。
#[inline]
pub fn calibrated_dense_rescue_inliers(zncc: f64) -> usize {
    if !zncc.is_finite() {
        return 8;
    }
    (8 + ((zncc - 0.58) / 0.42 * 24.0).round() as isize).clamp(8, 32) as usize
}

/// 由大地图投影世界四角坐标计算分辨率与资产尺度归一化后的 `(scale, zoom)`。
///
/// 定义：`W_span_y = ||w_bl - w_tl||_2`，`zoom = W_span_y * 2.361 / 1080.0`，`scale = 1080.0 / W_span_y = 2.361 / zoom`。
#[inline]
pub fn compute_bigmap_scale_zoom(
    world_tl: (f32, f32),
    world_bl: (f32, f32),
) -> (f32, f32) {
    let dx = world_bl.0 - world_tl.0;
    let dy = world_bl.1 - world_tl.1;
    let span_y = dx.hypot(dy).max(1e-3);
    let zoom = span_y * 2.361 / 1080.0;
    let scale = 1080.0 / span_y;
    (scale, zoom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_and_angle_helpers_behave_consistently() {
        let s = Similarity2D {
            tx: 10.0,
            ty: -5.0,
            scale: 2.0,
            rotation_rad: std::f64::consts::FRAC_PI_2,
            inliers: 12,
        };
        let (x, y) = s.map_point(3.0, 4.0);
        assert!((x - (10.0 - 8.0)).abs() < 1e-9);
        assert!((y - (-5.0 + 6.0)).abs() < 1e-9);
        assert!((s.rotation_deg() - 90.0).abs() < 1e-4);

        assert_eq!(wrap_angle_deg_signed(-180.0), 180.0);
        assert_eq!(wrap_angle_deg_signed(540.0), 180.0);
        assert_eq!(wrap_angle_deg_signed(-45.0), -45.0);
        assert_eq!(wrap_angle_deg_360(-90.0), 270.0);
        assert!((shortest_angle_diff_deg(179.0, -179.0) + 2.0).abs() < 1e-5);

        assert_eq!(calibrated_dense_tracking_inliers(0.72), 16);
        assert_eq!(calibrated_dense_tracking_inliers(1.0), 48);
        assert_eq!(calibrated_dense_rescue_inliers(0.58), 8);
        assert_eq!(calibrated_dense_rescue_inliers(1.0), 32);

        let (scale, zoom) = compute_bigmap_scale_zoom((0.0, 0.0), (0.0, 1080.0));
        assert!((scale - 1.0).abs() < 1e-5);
        assert!((zoom - 2.361).abs() < 1e-5);
    }
}
