use std::time::Instant;

/// 小地图观测状态缓存与视角先验滤波器（零锁、零堆分配、全 `Copy` 标量）：
/// - 记录最新已知坐标 `last_pos` 供下次局部搜索作提示；
/// - 融合已知水平鼠标增量 `dx` 与 `raw_angle`，仅在满足因果生效窗口时消费 `dx`，
///   并以带遗忘因子的 Huber-RLS 估计 $\Delta\theta = k \cdot dx$。
/// 注意：不对坐标位移做运动学门控拒收，避免四叶印/技能位移/传送等非 WASD 位移被误杀。
#[derive(Debug, Clone, Copy)]
pub struct MinimapStateFilter {
    last_pos: Option<(f32, f32)>,
    /// 仅由高置信度**真实视觉观测**刷新时间戳，绝不用预测先验续命。
    last_angle: Option<(f32, Instant)>,
    /// Huber-RLS 充分统计量：num = Σ λ^t w·dx·Δθ，den = Σ λ^t w·dx²。
    rls_num: f32,
    rls_den: f32,
    calib_samples: u32,
    deg_per_px: f32,
    pending_dx: i32,
    pending_dx_at: Option<Instant>,
}

impl Default for MinimapStateFilter {
    fn default() -> Self {
        Self {
            last_pos: None,
            last_angle: None,
            rls_num: 0.0,
            rls_den: 0.0,
            calib_samples: 0,
            deg_per_px: 0.035,
            pending_dx: 0,
            pending_dx_at: None,
        }
    }
}

impl MinimapStateFilter {
    /// 标定灵敏度所需的最小帧间隔（秒），避开输入尚未渲染上屏的 1~2 帧管线延迟。
    const MIN_CALIBRATE_DT_SECS: f32 = 0.03;
    /// 标定最小像素位移：避免小 dx 时比率方差暴增（dx=40 方差是 dx=1000 的 625 倍）。
    const MIN_CALIBRATE_DX: f32 = 150.0;
    /// 等待延迟渲染帧反映大转角的最长保留时长（秒）。
    const PENDING_DX_HOLD_SECS: f32 = 0.25;
    /// 预测单帧转角上限（度），避免跨过 ±180° 产生 wrap-around 混叠毒化 RLS。
    const MAX_CALIBRATE_PRED_DEG: f32 = 120.0;
    /// Huber 鲁棒核阈值（度）与遗忘因子（约覆盖最近 9~10 次有效大转头，降低帧渲染抖动对灵敏度的影响）。
    const HUBER_DELTA_DEG: f32 = 5.0;
    const RLS_FORGET: f32 = 0.90;
    /// 启用校准灵敏度转头所需的最小确认样本数。
    const MIN_CALIB_SAMPLES: u32 = 2;
    /// 灵敏度有效范围（度/像素，实测 dpi=1.5 约 0.031~0.045；收紧下界防极小 k 引发 ±3200 震荡）。
    const MIN_DEG_PER_PX: f32 = 0.012;
    const MAX_DEG_PER_PX: f32 = 0.15;

    #[inline]
    pub fn last_pos(&self) -> Option<(f32, f32)> {
        self.last_pos
    }

    #[inline]
    pub fn set_pos(&mut self, pos: (f32, f32)) {
        self.last_pos = Some(pos);
    }

    #[inline]
    pub fn reset(&mut self) {
        self.last_pos = None;
        self.last_angle = None;
        self.pending_dx = 0;
        self.pending_dx_at = None;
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

    /// 处理单帧小地图观测：
    /// - `obs_at` 必须是**帧真实采集时间戳**（`FrameView::captured_at`），而非后处理完的 `Instant::now()`；
    /// - `dx_ready` 为 `false` 表示该帧早于最近一次鼠标移动生效窗口，保留 `pending_dx` 不消费不标定；
    /// - `allow_pos_update` 为 `true` 时直接更新 `last_pos`，不做运动学位移拒收；
    /// - 返回修正后的视角输出角。
    #[inline]
    pub fn filter_observation(
        &mut self,
        game_x: f32,
        game_y: f32,
        raw_angle: f32,
        camera_confidence: f32,
        allow_pos_update: bool,
        dx_ready: bool,
        obs_at: Instant,
    ) -> f32 {
        let angle = self.filter_angle(raw_angle, camera_confidence, dx_ready, obs_at);
        if allow_pos_update {
            self.last_pos = Some((game_x, game_y));
        }
        angle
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
    fn large_displacement_updates_pos_without_kinematic_rejection() {
        let mut f = MinimapStateFilter::default();
        let t0 = Instant::now();
        f.set_pos((4390.7, -1875.5));
        let _ = f.filter_observation(
            4302.6,
            -1889.2,
            12.0,
            0.90,
            true,
            true,
            t0 + Duration::from_millis(600),
        );
        assert_eq!(f.last_pos(), Some((4302.6, -1889.2)));
    }

    #[test]
    fn huber_rls_calibrates_after_two_large_turns_and_ignores_stale_frames() {
        let mut f = MinimapStateFilter::default();
        let t0 = Instant::now();
        f.set_pos((1000.0, 1000.0));
        let _ = f.filter_observation(1000.0, 1000.0, 100.0, 0.90, true, true, t0);

        // 帧早于生效窗口：dx_ready=false 时不得吞掉 pending_dx
        f.record_camera_dx(500, t0 + Duration::from_millis(10));
        let _ = f.filter_observation(
            1001.0,
            1000.0,
            100.0,
            0.90,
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
            120.0,
            0.85,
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
            129.0,
            0.90,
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
        let _ = f.filter_observation(0.0, 0.0, 120.0, 0.90, true, true, t0);

        // 0.5s 后低置信度异常 0°：返回先验 120° 但不续命时间戳
        let ang1 = f.filter_observation(
            0.0,
            0.0,
            0.0,
            0.10,
            true,
            true,
            t0 + Duration::from_millis(500),
        );
        assert!((ang1 - 120.0).abs() < 1e-3);

        // 1.3s 后距上次真实观测已超过 1.2s，先验必须过期不再锁死
        let ang2 = f.filter_observation(
            0.0,
            0.0,
            0.0,
            0.10,
            true,
            true,
            t0 + Duration::from_millis(1300),
        );
        assert!((ang2 - 0.0).abs() < 1e-3);
    }
}
