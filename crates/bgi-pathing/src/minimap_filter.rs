use std::time::Instant;

/// 纯运动学小地图观测滤波器（零锁、零堆分配、全 `Copy` 标量）：
/// - 前端先验：融合已知水平鼠标增量 `dx` 与 `raw_angle`，仅在满足因果生效窗口时消费 `dx`，
///   并以带遗忘因子的 Huber-RLS 估计 $\Delta\theta = k \cdot dx$；
/// - 后端门控：按真实帧采集时间戳 `obs_at` 与移动/惯性时间窗口校验位移合理性，
///   防止原地转头错配毒化状态，同时保留连续拒收自愈重置，避免首帧毒化死锁。
#[derive(Debug, Clone, Copy)]
pub struct MinimapStateFilter {
    last_pos: Option<(f32, f32)>,
    last_pos_at: Option<Instant>,
    /// 仅由高置信度**真实视觉观测**刷新时间戳，绝不用预测先验续命。
    last_angle: Option<(f32, Instant)>,
    last_moving_at: Option<Instant>,
    /// Huber-RLS 充分统计量：num = Σ λ^t w·dx·Δθ，den = Σ λ^t w·dx²。
    rls_num: f32,
    rls_den: f32,
    calib_samples: u32,
    deg_per_px: f32,
    pending_dx: i32,
    pending_dx_at: Option<Instant>,
    consecutive_pos_rejects: u8,
}

impl Default for MinimapStateFilter {
    fn default() -> Self {
        Self {
            last_pos: None,
            last_pos_at: None,
            last_angle: None,
            last_moving_at: None,
            rls_num: 0.0,
            rls_den: 0.0,
            calib_samples: 0,
            deg_per_px: 0.035,
            pending_dx: 0,
            pending_dx_at: None,
            consecutive_pos_rejects: 0,
        }
    }
}

impl MinimapStateFilter {
    /// 静止/纯转头时允许的单帧最大微漂移（世界单位）。
    pub const STATIONARY_MAX_DRIFT: f32 = 35.0;
    /// 跑图/冲刺/滑翔时的保守极速上限（世界单位/秒）。
    pub const MOVING_MAX_SPEED: f32 = 45.0;
    /// 松开移动键后的惯性/滑翔宽限时间（秒）。
    const INERTIA_GRACE_SECS: f32 = 0.8;
    /// 标定灵敏度所需的最小帧间隔（秒），避开输入尚未渲染上屏的 1~2 帧管线延迟。
    const MIN_CALIBRATE_DT_SECS: f32 = 0.03;
    /// 标定最小像素位移：避免小 dx 时比率方差暴增（dx=40 方差是 dx=1000 的 625 倍）。
    const MIN_CALIBRATE_DX: f32 = 150.0;
    /// 等待延迟渲染帧反映大转角的最长保留时长（秒）。
    const PENDING_DX_HOLD_SECS: f32 = 0.25;
    /// 预测单帧转角上限（度），避免跨过 ±180° 产生 wrap-around 混叠毒化 RLS。
    const MAX_CALIBRATE_PRED_DEG: f32 = 120.0;
    /// Huber 鲁棒核阈值（度）与遗忘因子（约覆盖最近 6~7 次有效大转头）。
    const HUBER_DELTA_DEG: f32 = 5.0;
    const RLS_FORGET: f32 = 0.85;
    /// 启用校准灵敏度转头所需的最小确认样本数。
    const MIN_CALIB_SAMPLES: u32 = 2;
    /// 连续拒收多少帧后允许重置 `last_pos` 重新锚定，低于 `locate_minimap_retry(..., 5)` 保证留有自愈余量。
    const MAX_CONSECUTIVE_REJECTS: u8 = 3;
    /// 灵敏度有效范围（度/像素，实测 dpi=1.5 约 0.031~0.045；收紧下界防极小 k 引发 ±3200 震荡）。
    const MIN_DEG_PER_PX: f32 = 0.012;
    const MAX_DEG_PER_PX: f32 = 0.15;

    #[inline]
    pub fn last_pos(&self) -> Option<(f32, f32)> {
        self.last_pos
    }

    #[inline]
    pub fn set_pos(&mut self, pos: (f32, f32), now: Instant) {
        self.last_pos = Some(pos);
        self.last_pos_at = Some(now);
        self.consecutive_pos_rejects = 0;
    }

    #[inline]
    pub fn reset(&mut self) {
        self.last_pos = None;
        self.last_pos_at = None;
        self.last_angle = None;
        self.last_moving_at = None;
        self.pending_dx = 0;
        self.pending_dx_at = None;
        self.consecutive_pos_rejects = 0;
    }

    /// 累加已成功发送的水平鼠标移动增量（热路径无锁、无分配）。
    #[inline]
    pub fn record_camera_dx(&mut self, dx: i32, sent_at: Instant) {
        self.pending_dx = self.pending_dx.saturating_add(dx);
        self.pending_dx_at = Some(sent_at);
    }

    /// 无副作用预测当前帧视角先验（供 `process2` 反混合前融合，不清空 `pending_dx`）。
    /// 真实物理模型与 `p23928.log` / `turn_mouse_dx` 一致：$\theta_{k+1} = \theta_k + k \cdot dx$（$k > 0$）。
    #[inline]
    pub fn peek_predicted_angle(&self, obs_at: Instant) -> Option<f32> {
        let (prev_deg, prev_at) = self.last_angle?;
        if obs_at.saturating_duration_since(prev_at).as_secs_f32() >= 1.2 {
            return None;
        }
        Some((prev_deg + (self.pending_dx as f32) * self.deg_per_px).rem_euclid(360.0))
    }

    /// 返回在线 Huber-RLS 标定后的视角灵敏度（度/像素）；确认样本不足时返回 `None`。
    #[inline]
    pub fn calibrated_deg_per_px(&self) -> Option<f32> {
        (self.calib_samples >= Self::MIN_CALIB_SAMPLES).then_some(self.deg_per_px)
    }

    /// 过滤单帧小地图观测：
    /// - `obs_at` 必须是**帧真实采集时间戳**（`FrameView::captured_at`），而非后处理完的 `Instant::now()`；
    /// - `dx_ready` 为 `false` 表示该帧早于最近一次鼠标移动生效窗口，保留 `pending_dx` 不消费不标定；
    /// - 返回 `(修正后的输出角, 是否接受更新 last_pos)`。
    #[inline]
    pub fn filter_observation(
        &mut self,
        game_x: f32,
        game_y: f32,
        confidence: f64,
        raw_angle: f32,
        camera_confidence: f32,
        is_moving: bool,
        allow_pos_update: bool,
        dx_ready: bool,
        obs_at: Instant,
    ) -> (f32, bool) {
        let angle = self.filter_angle(raw_angle, camera_confidence, dx_ready, obs_at);
        let accept_pos = if !allow_pos_update {
            false
        } else if self.should_accept_pos(game_x, game_y, confidence, is_moving, obs_at) {
            self.last_pos = Some((game_x, game_y));
            self.last_pos_at = Some(obs_at);
            self.consecutive_pos_rejects = 0;
            true
        } else {
            self.consecutive_pos_rejects = self.consecutive_pos_rejects.saturating_add(1);
            if self.consecutive_pos_rejects >= Self::MAX_CONSECUTIVE_REJECTS {
                // 连续多帧拒收通常是首帧被毒化或发生未上报的位移，清空锚点允许下帧重定位。
                self.last_pos = None;
                self.last_pos_at = None;
                self.consecutive_pos_rejects = 0;
            }
            false
        };
        if is_moving {
            self.last_moving_at = Some(obs_at);
        }
        (angle, accept_pos)
    }

    #[inline]
    fn filter_angle(
        &mut self,
        raw_angle: f32,
        camera_confidence: f32,
        dx_ready: bool,
        obs_at: Instant,
    ) -> f32 {
        // 清理过期未消费的 dx，避免跨传送/停顿累积污染。
        if self
            .pending_dx_at
            .is_some_and(|ts| obs_at.saturating_duration_since(ts).as_secs_f32() >= 1.2)
        {
            self.pending_dx = 0;
            self.pending_dx_at = None;
        }
        let (pending_dx, prev_dx_at) = if dx_ready {
            let dx = self.pending_dx as f32;
            let ts = self.pending_dx_at.take();
            self.pending_dx = 0;
            (dx, ts)
        } else {
            (0.0, None)
        };
        let mut out_angle = raw_angle;
        let mut refreshed_by_obs = false;
        let mut hold_pending_dx = false;

        if let Some((prev_deg, prev_at)) = self.last_angle {
            let dt = obs_at.saturating_duration_since(prev_at).as_secs_f32();
            if dt < 1.2 {
                // 正相关：鼠标右移 (dx > 0) 使小地图视角角顺时针增大 (d_theta > 0)。
                let d_theta = signed_delta_from_to_deg(prev_deg, raw_angle);
                // 若刚发了大额转头但画面角仍几乎没动（游戏渲染滞后/传送刚结束未解锁），
                // 保留 pending_dx 与基准时间戳等待下一帧真正反映位移，避免吞输入或误标定偏低 k。
                if dx_ready
                    && pending_dx.abs() >= Self::MIN_CALIBRATE_DX
                    && d_theta.abs() < 0.8
                    && dt < Self::PENDING_DX_HOLD_SECS
                    && camera_confidence >= 0.25
                {
                    hold_pending_dx = true;
                }
                let pred_delta = pending_dx * self.deg_per_px;
                let pred_deg = (prev_deg + pred_delta).rem_euclid(360.0);
                let err = signed_delta_from_to_deg(pred_deg, raw_angle);

                if !hold_pending_dx
                    && dx_ready
                    && dt >= Self::MIN_CALIBRATE_DT_SECS
                    && pending_dx.abs() >= Self::MIN_CALIBRATE_DX
                    && pred_delta.abs() < Self::MAX_CALIBRATE_PRED_DEG
                    && camera_confidence >= 0.45
                {
                    let sens = d_theta / pending_dx;
                    if (Self::MIN_DEG_PER_PX..=Self::MAX_DEG_PER_PX).contains(&sens) {
                        let resid = d_theta - pending_dx * self.deg_per_px;
                        let weight = if self.calib_samples >= Self::MIN_CALIB_SAMPLES
                            && resid.abs() > Self::HUBER_DELTA_DEG
                        {
                            Self::HUBER_DELTA_DEG / resid.abs()
                        } else {
                            1.0
                        };
                        self.rls_num =
                            self.rls_num * Self::RLS_FORGET + weight * pending_dx * d_theta;
                        self.rls_den =
                            self.rls_den * Self::RLS_FORGET + weight * pending_dx * pending_dx;
                        if self.rls_den > 1.0 {
                            self.deg_per_px = (self.rls_num / self.rls_den)
                                .clamp(Self::MIN_DEG_PER_PX, Self::MAX_DEG_PER_PX);
                            self.calib_samples = self.calib_samples.saturating_add(1);
                        }
                    }
                }

                if camera_confidence < 0.25 && err.abs() > 35.0 {
                    // 输出先验角供本帧使用，但不刷新 last_angle 时间戳，避免预测值无限续命。
                    out_angle = pred_deg;
                } else if camera_confidence >= 0.25 && !hold_pending_dx {
                    refreshed_by_obs = true;
                }
            } else if camera_confidence >= 0.25 {
                refreshed_by_obs = true;
            }
        } else if camera_confidence >= 0.25 {
            refreshed_by_obs = true;
        }

        if hold_pending_dx {
            self.pending_dx = pending_dx.round() as i32;
            self.pending_dx_at = prev_dx_at;
        }
        if refreshed_by_obs {
            self.last_angle = Some((raw_angle, obs_at));
        }
        out_angle
    }

    #[inline]
    fn should_accept_pos(
        &self,
        game_x: f32,
        game_y: f32,
        confidence: f64,
        is_moving: bool,
        obs_at: Instant,
    ) -> bool {
        let (Some((px, py)), Some(prev_at)) = (self.last_pos, self.last_pos_at) else {
            return true;
        };
        let dt = obs_at.saturating_duration_since(prev_at).as_secs_f32().clamp(0.0, 10.0);
        let jump = (game_x - px).hypot(game_y - py);
        // 单独计算移动+惯性覆盖时长，避免“停下 0.7s 但距上帧已 5s”按全速 5s 放宽。
        let moving_dt = if is_moving {
            dt
        } else if let Some(last_mov) = self.last_moving_at {
            let grace_end = last_mov + std::time::Duration::from_secs_f32(Self::INERTIA_GRACE_SECS);
            if grace_end > prev_at {
                grace_end
                    .min(obs_at)
                    .saturating_duration_since(prev_at)
                    .as_secs_f32()
                    .clamp(0.0, dt)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let max_allowed = Self::STATIONARY_MAX_DRIFT + Self::MOVING_MAX_SPEED * moving_dt;
        jump <= max_allowed || (confidence >= 0.992 && dt >= 1.5)
    }
}

/// 返回 `from_deg -> to_deg` 的最短有向角差（`to - from`，范围 `[-180, 180)`）。
/// 注意：与 `planner::signed_angle_diff_deg(cur, target) = cur - target` 符号相反。
#[inline]
fn signed_delta_from_to_deg(from_deg: f32, to_deg: f32) -> f32 {
    (to_deg - from_deg + 540.0).rem_euclid(360.0) - 180.0
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn stationary_turn_rejects_poisoning_jump_and_self_heals_after_limit() {
        let mut f = MinimapStateFilter::default();
        let t0 = Instant::now();
        f.set_pos((5540.6, -2052.7), t0);
        f.record_camera_dx(-1000, t0);
        let (_, accepted) = f.filter_observation(
            5686.7,
            -1694.5,
            0.944,
            4.0,
            0.10,
            false,
            true,
            true,
            t0 + Duration::from_millis(600),
        );
        assert!(!accepted);
        assert_eq!(f.last_pos(), Some((5540.6, -2052.7)));

        // 连续拒收达到上限后清空锚点，防止首帧毒化导致永久死锁
        for i in 2..=MinimapStateFilter::MAX_CONSECUTIVE_REJECTS {
            let (_, ok) = f.filter_observation(
                5686.7,
                -1694.5,
                0.944,
                4.0,
                0.10,
                false,
                true,
                true,
                t0 + Duration::from_millis(600 + u64::from(i) * 100),
            );
            assert!(!ok);
        }
        assert_eq!(f.last_pos(), None);
    }

    #[test]
    fn huber_rls_calibrates_after_two_large_turns_and_ignores_stale_frames() {
        let mut f = MinimapStateFilter::default();
        let t0 = Instant::now();
        f.set_pos((1000.0, 1000.0), t0);
        let _ = f.filter_observation(1000.0, 1000.0, 0.99, 100.0, 0.90, false, true, true, t0);

        // 帧早于生效窗口：dx_ready=false 时不得吞掉 pending_dx
        f.record_camera_dx(500, t0 + Duration::from_millis(10));
        let _ = f.filter_observation(
            1001.0,
            1000.0,
            0.98,
            100.0,
            0.90,
            false,
            true,
            false,
            t0 + Duration::from_millis(20),
        );
        assert!(
            (f.peek_predicted_angle(t0 + Duration::from_millis(100)).unwrap() - 117.5).abs() < 1e-3
        );

        // 第 1 次有效大转头 (+500px -> +20°)：单样本尚不启用 calibrated_deg_per_px
        let _ = f.filter_observation(
            1040.0,
            1000.0,
            0.98,
            120.0,
            0.85,
            true,
            true,
            true,
            t0 + Duration::from_secs(1),
        );
        assert_eq!(f.calibrated_deg_per_px(), None);

        // 第 2 次有效大转头 (p23928 实测 +266px -> +9.0°)
        f.record_camera_dx(266, t0 + Duration::from_millis(1010));
        let _ = f.filter_observation(
            1045.0,
            1000.0,
            0.98,
            129.0,
            0.90,
            true,
            true,
            true,
            t0 + Duration::from_millis(1200),
        );
        let k = f.calibrated_deg_per_px().expect("should calibrate after 2 samples");
        assert!((k - 0.0385).abs() < 0.002, "got k={k}");
    }

    #[test]
    fn low_conf_prior_does_not_refresh_ttl_and_expires() {
        let mut f = MinimapStateFilter::default();
        let t0 = Instant::now();
        let _ = f.filter_observation(0.0, 0.0, 0.99, 120.0, 0.90, false, true, true, t0);

        // 0.5s 后低置信度异常 0°：返回先验 120° 但不续命时间戳
        let (ang1, _) = f.filter_observation(
            0.0,
            0.0,
            0.99,
            0.0,
            0.10,
            false,
            true,
            true,
            t0 + Duration::from_millis(500),
        );
        assert!((ang1 - 120.0).abs() < 1e-3);

        // 1.3s 后距上次真实观测已超过 1.2s，先验必须过期不再锁死
        let (ang2, _) = f.filter_observation(
            0.0,
            0.0,
            0.99,
            0.0,
            0.10,
            false,
            true,
            true,
            t0 + Duration::from_millis(1300),
        );
        assert!((ang2 - 0.0).abs() < 1e-3);
    }

    #[test]
    fn inertia_window_caps_moving_dt_instead_of_using_full_gap() {
        let mut f = MinimapStateFilter::default();
        let t0 = Instant::now();
        let _ = f.filter_observation(0.0, 0.0, 0.99, 0.0, 0.90, true, true, true, t0);
        // 停下后间隔 0.9s，但仅前 0.8s 处于惯性宽限 -> max_allowed = 35 + 45*0.8 = 71
        let (_, ok_small) = f.filter_observation(
            68.0,
            0.0,
            0.98,
            0.0,
            0.90,
            false,
            true,
            true,
            t0 + Duration::from_millis(900),
        );
        assert!(ok_small);

        // 又过 2s（完全静止），大跳变 50 应被拒收
        let (_, ok_jump) = f.filter_observation(
            118.0,
            0.0,
            0.98,
            0.0,
            0.90,
            false,
            true,
            true,
            t0 + Duration::from_millis(2900),
        );
        assert!(!ok_jump);
    }
}
