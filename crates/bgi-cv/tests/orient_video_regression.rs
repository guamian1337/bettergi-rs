//! 完整 2,790 帧真实小地图角度回归测试（`libx264 -crf 0 -preset veryslow -pix_fmt yuv444p`）。
//! 覆盖至冬雪地矩形平台高发段（`idx 2040..2170`）及 5+ 分钟日常跑图场景，确保零 `180°` 假翻转且高置信帧无回归。

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use bgi_cv::ImageFormat;
use bgi_cv::ImageView;
use bgi_cv::orientation::MiniMapPreprocessor;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("orient_full")
}

fn parse_jsonl_field(line: &str, key: &str) -> Option<f64> {
    let tail = line.split(key).nth(1)?;
    let end = tail.find([',', '}']).unwrap_or(tail.len());
    tail[..end].trim().parse().ok()
}

fn circ_diff_deg(a: f32, b: f32) -> f32 {
    ((b - a + 540.0).rem_euclid(360.0) - 180.0).abs()
}

#[test]
fn full_orient_video_has_zero_180_flips_and_preserves_high_conf_frames() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not found in PATH");
        return;
    }
    let dir = fixture_dir();
    let mkv = dir.join("orient_20270103_p27244.mkv");
    let jsonl = dir.join("orient_20270103_p27244.jsonl");
    if !mkv.exists() || !jsonl.exists() {
        eprintln!("skipping: fixture not found at {}", dir.display());
        return;
    }

    let meta: Vec<(f32, f32, u64, u32, u32)> = std::fs::read_to_string(&jsonl)
        .expect("read jsonl")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            (
                parse_jsonl_field(l, "\"cam\":").unwrap() as f32,
                parse_jsonl_field(l, "\"conf\":").unwrap() as f32,
                parse_jsonl_field(l, "\"ts_ms\":").unwrap() as u64,
                parse_jsonl_field(l, "\"w\":").unwrap() as u32,
                parse_jsonl_field(l, "\"h\":").unwrap() as u32,
            )
        })
        .collect();
    assert_eq!(meta.len(), 2790, "expected full 2790-frame index");

    let w = meta[0].3;
    let h = meta[0].4;
    let stride = (w * 3) as usize;
    let frame_bytes = stride * h as usize;

    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&mkv)
        .args(["-pix_fmt", "bgr24", "-f", "rawvideo", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ffmpeg");
    let mut stdout = child.stdout.take().expect("ffmpeg stdout");

    let mut pre = MiniMapPreprocessor::new().expect("init MiniMapPreprocessor");
    let mut buf = vec![0u8; frame_bytes];
    let mut prev_angle: Option<f32> = None;
    let mut jumps45 = 0usize;
    let mut flips120: Vec<(usize, f32, f32, u64)> = Vec::new();
    let mut snow_bad: Vec<(usize, f32, f32)> = Vec::new();
    let mut high_conf_diffs: Vec<f32> = Vec::new();
    let snow_flip_indices = [2044usize, 2045, 2054, 2064, 2065, 2079, 2081, 2088, 2095, 2121, 2132];

    let mut n = 0usize;
    while n < meta.len() && stdout.read_exact(&mut buf).is_ok() {
        let view = ImageView::try_new(&buf, w, h, stride, ImageFormat::Bgr24).unwrap();
        let (ang, _conf) = pre.compute_camera_orientation_view(view).unwrap();
        let (orig_ang, orig_conf, ts_ms, _, _) = meta[n];

        if orig_conf >= 0.55 {
            high_conf_diffs.push(circ_diff_deg(orig_ang, ang));
        }
        if snow_flip_indices.contains(&n) && (30.0..=75.0).contains(&ang) {
            snow_bad.push((n, orig_ang, ang));
        }
        if let Some(pa) = prev_angle {
            let dt = ts_ms.saturating_sub(meta[n - 1].2);
            if dt <= 500 {
                let d = circ_diff_deg(pa, ang);
                if d >= 45.0 {
                    jumps45 += 1;
                }
                if d >= 120.0 {
                    flips120.push((n, pa, ang, dt));
                }
            }
        }
        prev_angle = Some(ang);
        n += 1;
    }
    let status = child.wait().expect("wait ffmpeg");
    assert!(status.success(), "ffmpeg decode failed: {status}");
    assert_eq!(n, meta.len(), "decoded frame count mismatch");

    high_conf_diffs.sort_by(|a, b| a.total_cmp(b));
    let med = high_conf_diffs[high_conf_diffs.len() / 2];
    let p99 = high_conf_diffs[high_conf_diffs.len() * 99 / 100];
    let max_d = *high_conf_diffs.last().unwrap();
    eprintln!(
        "[orient_video_regression] frames={n} jumps>=45={jumps45} flips>=120={} snow_bad={} high_conf(n={}): med={med:.3}° p99={p99:.3}° max={max_d:.3}°",
        flips120.len(),
        snow_bad.len(),
        high_conf_diffs.len()
    );

    assert!(
        flips120.is_empty(),
        "unexpected >=120° flips: {flips120:?}"
    );
    assert!(
        snow_bad.is_empty(),
        "snow frames flipped back to wall normal (30..75°): {snow_bad:?}"
    );
    assert!(
        p99 < 2.0 && max_d < 5.0,
        "high-confidence frame regression: med={med:.3}° p99={p99:.3}° max={max_d:.3}°"
    );
}
