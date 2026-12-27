use opencv::core::{self, Mat, MatTraitConst, Rect, Scalar, Vec3b};
use opencv::imgproc::{self, cvt_color};

use crate::CvError;

use super::matcher::{clipped_roi, to_gray};
use super::{asset_scale, right_anchored_rect, valid_scale};

/// 冷却数字 OCR 预处理（HSV 白字阈值，`H=0..180, S=0..35, V=230..255`），返回三通道 BGR 二值图。
pub fn cooldown_hsv_white_mask_bgr(
    crop: crate::ImageView<'_>,
) -> Result<crate::CvImage, CvError> {
    crate::with_mat_view(crop, |m| {
        let mut hsv = Mat::default();
        cvt_color(
            m,
            &mut hsv,
            imgproc::COLOR_BGR2HSV,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        let mut mask = Mat::default();
        core::in_range(
            &hsv,
            &Scalar::new(0.0, 0.0, 230.0, 0.0),
            &Scalar::new(180.0, 35.0, 255.0, 0.0),
            &mut mask,
        )?;
        let mut mask_bgr = Mat::default();
        cvt_color(
            &mask,
            &mut mask_bgr,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        Ok(crate::CvImage::from_mat(mask_bgr))
    })
}

/// 冷却数字 OCR 回退预处理（BGR 白字阈值 `225..255`），返回三通道 BGR 二值图。
pub fn cooldown_bgr_white_mask_bgr(
    crop: crate::ImageView<'_>,
) -> Result<crate::CvImage, CvError> {
    crate::with_mat_view(crop, |m| {
        let mut mask = Mat::default();
        core::in_range(m, &Scalar::all(225.0), &Scalar::all(255.0), &mut mask)?;
        let mut mask_bgr = Mat::default();
        cvt_color(
            &mask,
            &mut mask_bgr,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        Ok(crate::CvImage::from_mat(mask_bgr))
    })
}

/// 零拷贝视图入口：后台角色 Q 爆发就绪检测（`slot` 为 1..=4）。
pub fn is_background_burst_ready_by_hough_view(
    bgr: crate::ImageView<'_>,
    slot: usize,
) -> Result<bool, CvError> {
    crate::with_mat_view(bgr, |m| is_background_burst_ready_by_hough(m, slot))
}

/// 零拷贝视图入口：技能图标白色冷却数字连通域检测。
pub fn is_skill_icon_on_cd_by_white_pixels_view(
    bgr: crate::ImageView<'_>,
    is_burst: bool,
) -> Result<bool, CvError> {
    crate::with_mat_view(bgr, |m| is_skill_icon_on_cd_by_white_pixels(m, is_burst))
}

/// 零拷贝视图入口：桑多涅（木偶）红温状态特征评分。
pub fn is_sandrone_overheated_view(bgr: crate::ImageView<'_>) -> Result<bool, CvError> {
    crate::with_mat_view(bgr, |m| Ok(is_sandrone_overheated(m)))
}

/// 后台角色 Q 爆发就绪检测（`AutoFightSeek.cs:519-542`：`AvatarQRectListMap` + Canny + HoughCircles）。
/// `slot` 为 1..=4。
pub(crate) fn is_background_burst_ready_by_hough(bgr: &Mat, slot: usize) -> Result<bool, CvError> {
    if !(1..=4).contains(&slot) || bgr.empty() {
        return Ok(false);
    }
    let cw = bgr.cols();
    let ch = bgr.rows();
    let scale = asset_scale(cw, ch);
    valid_scale(scale)?;
    let y_base = 216.0 + ((slot - 1) as f64) * 100.0;
    let skill_area = right_anchored_rect(cw, 336.0, y_base, 64.0, 84.0, scale)?;
    let Some(roi) = clipped_roi(bgr, skill_area) else {
        return Ok(false);
    };
    let crop = Mat::roi(bgr, roi)?.try_clone()?;
    let gray = to_gray(&crop)?;
    let mean = core::mean(&gray, &core::no_array())?;
    let avg = mean[0];
    let mut edges = Mat::default();
    imgproc::canny(&gray, &mut edges, avg * 0.9, avg * 2.0, 3, false)?;
    let mut circles = core::Vector::<core::Vec3f>::new();
    imgproc::hough_circles(
        &edges,
        &mut circles,
        imgproc::HOUGH_GRADIENT,
        1.2,
        20.0,
        70.0,
        30.0,
        25,
        34,
    )?;
    Ok(!circles.is_empty())
}

/// 技能图标白色冷却数字连通域检测（`AutoFightSeek.cs:592-647` `AvatarSkillAsync`）。
/// `is_burst = false` 检测 E 技能，`true` 检测 Q 技能；连通域数量 `> 2` 表示冷却中。
pub(crate) fn is_skill_icon_on_cd_by_white_pixels(bgr: &Mat, is_burst: bool) -> Result<bool, CvError> {
    if bgr.empty() {
        return Ok(false);
    }
    let cw = bgr.cols();
    let ch = bgr.rows();
    let rect = if !is_burst {
        Rect::new(
            cw * 1688 / 1920,
            ch * 988 / 1080,
            (cw * 22 / 1920).max(1),
            (ch * 12 / 1080).max(1),
        )
    } else {
        Rect::new(
            cw * 1809 / 1920,
            ch * 968 / 1080,
            (cw * 30 / 1920).max(1),
            (ch * 15 / 1080).max(1),
        )
    };
    let Some(roi) = clipped_roi(bgr, rect) else {
        return Ok(false);
    };
    let crop = Mat::roi(bgr, roi)?;
    let mut rgb = Mat::default();
    cvt_color(
        &crop,
        &mut rgb,
        imgproc::COLOR_BGR2RGB,
        0,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )?;
    let mut mask = Mat::default();
    core::in_range(
        &rgb,
        &Scalar::new(255.0, 255.0, 255.0, 0.0),
        &Scalar::new(255.0, 255.0, 255.0, 0.0),
        &mut mask,
    )?;
    let mut labels = Mat::default();
    let mut stats = Mat::default();
    let mut centroids = Mat::default();
    let num_labels = imgproc::connected_components_with_stats(
        &mask,
        &mut labels,
        &mut stats,
        &mut centroids,
        4,
        core::CV_32S,
    )?;
    Ok(num_labels > 2)
}

/// 桑多涅（木偶）红温状态特征评分（忠实移植 C# `ImageFeatureScorer.cs` + `AvatarSpecialActions._overheatModel`）。
/// 评分 ≥ 0.5 返回 true；异常或图像不足时返回 false。
pub(crate) fn is_sandrone_overheated(bgr: &Mat) -> bool {
    if bgr.empty() || bgr.channels() != 3 {
        return false;
    }
    struct Feature {
        is_f1: bool,
        channel: i32, // 0=H, 1=S, 2=V
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        is_circular: bool,
        range: f64,
        ref_val: f64,
        ref_hist: Option<[f64; 8]>,
        weight: f64,
        prob_table: [f64; 21],
    }
    const FEATURES: &[Feature] = &[
        Feature {
            is_f1: true, channel: 0, x: 1095, y: 519, w: 1, h: 1,
            is_circular: true, range: 360.0, ref_val: 301.808, ref_hist: None, weight: 0.7914,
            prob_table: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0001, 0.0003, 0.0007, 0.0019, 0.0051, 0.0138, 0.0366, 0.0937, 0.2193, 0.433, 0.6749, 0.8494, 0.9388, 0.9766, 0.9913, 0.9968],
        },
        Feature {
            is_f1: true, channel: 0, x: 1095, y: 518, w: 1, h: 1,
            is_circular: true, range: 360.0, ref_val: 300.5802, ref_hist: None, weight: 0.789,
            prob_table: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0001, 0.0003, 0.0008, 0.0023, 0.0062, 0.0166, 0.0439, 0.1109, 0.2532, 0.4796, 0.7147, 0.872, 0.9487, 0.9805, 0.9927, 0.9973],
        },
        Feature {
            is_f1: true, channel: 0, x: 1095, y: 517, w: 1, h: 1,
            is_circular: true, range: 360.0, ref_val: 297.9216, ref_hist: None, weight: 0.7738,
            prob_table: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0001, 0.0001, 0.0004, 0.0011, 0.0029, 0.0079, 0.0213, 0.0558, 0.1384, 0.3038, 0.5426, 0.7633, 0.8976, 0.9597, 0.9848, 0.9944],
        },
        Feature {
            is_f1: false, channel: 2, x: 1096, y: 513, w: 1, h: 4,
            is_circular: false, range: 1.0, ref_val: 0.0,
            ref_hist: Some([0.0705, 0.0023, 0.0, 0.0, 0.0, 0.0018, 0.0739, 0.8516]), weight: 0.5461,
            prob_table: [0.0, 0.0, 0.0001, 0.0002, 0.0005, 0.0015, 0.004, 0.0108, 0.0289, 0.0747, 0.18, 0.3737, 0.6186, 0.8151, 0.923, 0.9702, 0.9888, 0.9959, 0.9985, 0.9994, 0.9998],
        },
        Feature {
            is_f1: false, channel: 2, x: 1097, y: 516, w: 1, h: 4,
            is_circular: false, range: 1.0, ref_val: 0.0,
            ref_hist: Some([0.1062, 0.0046, 0.0, 0.0, 0.0, 0.0, 0.0201, 0.8691]), weight: 0.5088,
            prob_table: [0.0, 0.0, 0.0001, 0.0004, 0.001, 0.0026, 0.0071, 0.0192, 0.0504, 0.1262, 0.2819, 0.5162, 0.7436, 0.8874, 0.9554, 0.9831, 0.9937, 0.9977, 0.9991, 0.9997, 0.9999],
        },
        Feature {
            is_f1: false, channel: 0, x: 1090, y: 552, w: 4, h: 1,
            is_circular: false, range: 1.0, ref_val: 0.0,
            ref_hist: Some([0.0, 0.0, 0.0191, 0.9213, 0.0576, 0.002, 0.0, 0.0]), weight: 0.4793,
            prob_table: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0001, 0.0003, 0.0008, 0.0021, 0.0058, 0.0156, 0.0414, 0.1051, 0.2419, 0.4645, 0.7022, 0.865, 0.9457, 0.9793, 0.9923, 0.9972],
        },
        Feature {
            is_f1: true, channel: 0, x: 1105, y: 564, w: 2, h: 3,
            is_circular: true, range: 360.0, ref_val: 349.1209, ref_hist: None, weight: 0.7477,
            prob_table: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0001, 0.0002, 0.0007, 0.0018, 0.0049, 0.0133, 0.0353, 0.0905, 0.2129, 0.4237, 0.6665, 0.8446, 0.9366, 0.9757],
        },
        Feature {
            is_f1: false, channel: 2, x: 1095, y: 572, w: 1, h: 4,
            is_circular: false, range: 1.0, ref_val: 0.0,
            ref_hist: Some([0.9278, 0.0164, 0.0, 0.0, 0.0052, 0.0, 0.0121, 0.0384]), weight: 0.5165,
            prob_table: [0.0, 0.0001, 0.0002, 0.0004, 0.0011, 0.003, 0.0082, 0.0221, 0.0578, 0.143, 0.3121, 0.5522, 0.7702, 0.9011, 0.9612, 0.9854, 0.9946, 0.998, 0.9993, 0.9997, 0.9999],
        },
        Feature {
            is_f1: true, channel: 0, x: 1105, y: 572, w: 5, h: 4,
            is_circular: true, range: 360.0, ref_val: 351.1534, ref_hist: None, weight: 0.7542,
            prob_table: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0001, 0.0001, 0.0004, 0.0011, 0.0029, 0.0079, 0.0212, 0.0556, 0.138, 0.3032, 0.5419, 0.7628, 0.8973, 0.9596, 0.9848],
        },
    ];

    let lookup_prob = |m: f64, table: &[f64; 21]| -> f64 {
        let idx = (m / 0.05).clamp(0.0, 20.0);
        let lo = idx as usize;
        let hi = (lo + 1).min(20);
        let frac = idx - lo as f64;
        table[lo] * (1.0 - frac) + table[hi] * frac
    };

    let mut weighted_sum = 0.0;
    let mut total_weight = 0.0;
    let cw = bgr.cols();
    let ch = bgr.rows();
    for f in FEATURES {
        let fx = f.x.clamp(0, cw - 1);
        let fy = f.y.clamp(0, ch - 1);
        let fw = f.w.min(cw - fx);
        let fh = f.h.min(ch - fy);
        if fw <= 0 || fh <= 0 {
            continue;
        }
        let prob = if f.is_f1 {
            let Ok(patch) = Mat::roi(bgr, Rect::new(fx, fy, fw, fh)) else {
                return false;
            };
            let mut hsv = Mat::default();
            if cvt_color(
                &patch,
                &mut hsv,
                imgproc::COLOR_BGR2HSV,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )
            .is_err()
            {
                return false;
            }
            let mut sum_sin = 0.0;
            let mut sum_cos = 0.0;
            let mut sum_sv = 0.0;
            let mut n = 0usize;
            for py in 0..hsv.rows() {
                for px in 0..hsv.cols() {
                    let Ok(p) = hsv.at_2d::<Vec3b>(py, px) else {
                        continue;
                    };
                    if f.channel == 0 {
                        let rad = (f64::from(p[0]) * 2.0).to_radians();
                        sum_sin += rad.sin();
                        sum_cos += rad.cos();
                    } else {
                        sum_sv += f64::from(p[f.channel as usize]) / 255.0;
                    }
                    n += 1;
                }
            }
            if n == 0 {
                0.5
            } else {
                let val = if f.channel == 0 {
                    (sum_sin / n as f64)
                        .atan2(sum_cos / n as f64)
                        .to_degrees()
                        .rem_euclid(360.0)
                } else {
                    sum_sv / n as f64
                };
                let similarity = if f.is_circular {
                    let mut diff = (val - f.ref_val).rem_euclid(360.0);
                    if diff > 180.0 {
                        diff = 360.0 - diff;
                    }
                    (diff.to_radians().cos() + 1.0) / 2.0
                } else {
                    (1.0 - (val - f.ref_val).abs() / f.range).max(0.0)
                };
                lookup_prob(similarity, &f.prob_table)
            }
        } else {
            let Some(ref_hist) = f.ref_hist else {
                continue;
            };
            let crop_x = (fx - 1).max(0);
            let crop_y = (fy - 1).max(0);
            let crop_w = (fw + 2).min(cw - crop_x);
            let crop_h = (fh + 2).min(ch - crop_y);
            let inner_x = fx - crop_x;
            let inner_y = fy - crop_y;
            let Ok(crop) = Mat::roi(bgr, Rect::new(crop_x, crop_y, crop_w, crop_h)) else {
                return false;
            };
            let mut hsv = Mat::default();
            if cvt_color(
                &crop,
                &mut hsv,
                imgproc::COLOR_BGR2HSV,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )
            .is_err()
            {
                return false;
            }
            let mut single = Mat::default();
            if core::extract_channel(&hsv, &mut single, f.channel).is_err() {
                return false;
            }
            let mut gx = Mat::default();
            let mut gy = Mat::default();
            if imgproc::sobel(&single, &mut gx, core::CV_32F, 1, 0, 3, 1.0, 0.0, core::BORDER_DEFAULT).is_err()
                || imgproc::sobel(&single, &mut gy, core::CV_32F, 0, 1, 3, 1.0, 0.0, core::BORDER_DEFAULT).is_err()
            {
                return false;
            }
            let mut mag = Mat::default();
            let mut ang = Mat::default();
            if core::cart_to_polar(&gx, &gy, &mut mag, &mut ang, true).is_err() {
                return false;
            }
            let mut hist = [0.0f64; 8];
            let mut valid_count = 0usize;
            for py in inner_y..(inner_y + fh) {
                for px in inner_x..(inner_x + fw) {
                    let (Ok(&a), Ok(&m)) = (ang.at_2d::<f32>(py, px), mag.at_2d::<f32>(py, px))
                    else {
                        continue;
                    };
                    if a.is_finite() && m.is_finite() {
                        let dir = f64::from(a).rem_euclid(180.0);
                        let bin = ((dir / 22.5) as usize).min(7);
                        hist[bin] += f64::from(m);
                        valid_count += 1;
                    }
                }
            }
            if valid_count < 4 {
                0.5
            } else {
                let sum: f64 = hist.iter().sum();
                if sum > 0.0 {
                    for h in &mut hist {
                        *h /= sum;
                    }
                }
                let mut dot = 0.0;
                let mut na = 0.0;
                let mut nb = 0.0;
                for i in 0..8 {
                    dot += hist[i] * ref_hist[i];
                    na += hist[i] * hist[i];
                    nb += ref_hist[i] * ref_hist[i];
                }
                let denom = na.sqrt() * nb.sqrt();
                let cos_sim = if denom > 1e-10 {
                    (dot / denom).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                lookup_prob(cos_sim, &f.prob_table)
            }
        };
        weighted_sum += prob * f.weight;
        total_weight += f.weight;
    }
    total_weight > 0.0 && (weighted_sum / total_weight).clamp(0.0, 1.0) >= 0.5
}
