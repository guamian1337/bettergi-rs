//! 周围拾取的圆周运动计算（移植 C# `PickAroundHandler.CircularMotionCalculator`）。
//!
//! 纯数学：给定移速与圈序号，输出该圈的行走时长、半径与结束角，
//! 供适配器驱动"按住左键中键回正 + A 键绕圈"的拾取动作。

/// `CircularMotionCalculator` 常量。
const START: f64 = 600.0;
const INTERVAL: f64 = 400.0;
const CIRCLE_T: f64 = 33000.0;
const RADIUS_T: f64 = CIRCLE_T / (2.0 * std::f64::consts::PI);

/// 单圈运动信息（秒）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CircleInfo {
    /// 本圈绕行时长（毫秒/移速）
    pub edge_t: f64,
    /// 本圈半径对应的行走时长（毫秒/移速）
    pub radius_t: f64,
    /// 本圈结束角（弧度）
    pub end_angle: f64,
}

#[derive(Debug, Clone)]
pub struct CircularMotionCalculator {
    speed: f64,
    view_reset_t: f64,
    mix_angle: f64,
    mix_x: f64,
    mix_y: f64,
}

impl CircularMotionCalculator {
    /// `speed`：无加成幼年 1.0 / 少年 1.1 / 成年 1.2（C# 默认 1.1）。
    pub fn new(speed: f64) -> Self {
        let mut calc = Self {
            speed,
            view_reset_t: 0.0,
            mix_angle: 0.0,
            mix_x: 0.0,
            mix_y: 0.0,
        };
        calc.update_speed(speed);
        calc
    }

    fn update_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.view_reset_t = 350.0 * speed;
        self.mix_angle = (self.view_reset_t / CIRCLE_T + 1.0 / 4.0) * 2.0 * std::f64::consts::PI;
        let (x, y) = Self::arc_point(self.view_reset_t / self.mix_angle, self.mix_angle);
        self.mix_x = x;
        self.mix_y = y;
    }

    fn arc_point(radius: f64, angle: f64) -> (f64, f64) {
        (radius * (1.0 - angle.cos()), radius * angle.sin())
    }

    /// `GetCircleInfo(index)`：第 index 圈（0 起）的运动信息。
    pub fn get_circle_info(&self, index: i32) -> CircleInfo {
        let edge_t = START + index as f64 * INTERVAL;
        let angle = (edge_t / CIRCLE_T + 1.0 / 4.0) * std::f64::consts::PI;
        let (rest_x, rest_y) = Self::arc_point(RADIUS_T, 2.0 * angle - self.mix_angle);
        let x = self.mix_x - rest_x;
        let y = self.mix_y + rest_y;
        let small_radius_t = (x.powi(2) + y.powi(2)).sqrt() / (2.0 * angle.sin());
        let end_angle = angle - self.mix_angle + x.atan2(y) + std::f64::consts::FRAC_PI_2;
        CircleInfo {
            edge_t: edge_t / self.speed,
            radius_t: small_radius_t / self.speed,
            end_angle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circle_info_finite_and_positive() {
        let calc = CircularMotionCalculator::new(1.1);
        for i in 0..3 {
            let info = calc.get_circle_info(i);
            assert!(info.edge_t > 0.0, "edge_t {i}");
            assert!(
                info.radius_t.is_finite() && info.radius_t >= 0.0,
                "radius_t {i}"
            );
            assert!(info.end_angle.is_finite(), "end_angle {i}");
        }
    }

    #[test]
    fn edge_time_grows_by_interval() {
        let calc = CircularMotionCalculator::new(1.0);
        let first = calc.get_circle_info(0);
        let second = calc.get_circle_info(1);
        assert!((second.edge_t - first.edge_t - INTERVAL).abs() < 1e-6);
    }
}
