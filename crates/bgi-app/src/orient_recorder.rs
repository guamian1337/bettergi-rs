//! 角度识别调试视频流录制器：通过本机 `ffmpeg` 管道输出帧间压缩 AV1（`.av1.mkv`）、
//! 严格无损 FFV1（`.ffv1.mkv`）/ `libx264rgb`（`.x264rgb.mkv`）或紧凑 `libx264 yuv444p`（`.x264.mkv`），
//! 并写入逐帧对齐的 `.jsonl` 元数据索引。

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OrientVideoSpec {
    pub(crate) av1: bool,
    pub(crate) ffv1: bool,
    pub(crate) x264_rgb: bool,
    pub(crate) x264_y444: bool,
}

impl OrientVideoSpec {
    pub(crate) const BOTH_AV1_FFV1: Self = Self {
        av1: true,
        ffv1: true,
        x264_rgb: false,
        x264_y444: false,
    };
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OrientFrameMeta<'a> {
    pub(crate) source: &'a str,
    pub(crate) cam_angle: f32,
    pub(crate) cam_conf: f32,
    pub(crate) char_angle: Option<f32>,
}

impl OrientFrameMeta<'_> {
    pub(crate) fn image_tag(&self) -> String {
        match self.char_angle {
            Some(a) => format!(
                "{}_cam{:.1}_conf{:.2}_char{a:.1}",
                self.source, self.cam_angle, self.cam_conf
            ),
            None => format!(
                "{}_cam{:.1}_conf{:.2}_charnone",
                self.source, self.cam_angle, self.cam_conf
            ),
        }
    }
}

struct FfmpegPipe {
    child: Child,
    stdin: Option<ChildStdin>,
    path: PathBuf,
}

impl FfmpegPipe {
    fn spawn(
        width: u32,
        height: u32,
        output_path: PathBuf,
        codec_args: &[&str],
    ) -> Result<Self, String> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            "bgr24",
            "-video_size",
            &format!("{width}x{height}"),
            "-framerate",
            "30",
            "-i",
            "pipe:0",
        ]);
        cmd.args(codec_args);
        cmd.arg("-f").arg("matroska").arg(&output_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 ffmpeg 失败（请确认 PATH 中可用）: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法获取 ffmpeg stdin 管道".to_string())?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            path: output_path,
        })
    }

    fn write_frame(&mut self, bgr24: &[u8]) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| format!("ffmpeg 管道已关闭: {}", self.path.display()))?;
        stdin
            .write_all(bgr24)
            .map_err(|e| format!("写入 ffmpeg 失败 ({}): {e}", self.path.display()))
    }

    fn finish(&mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

impl Drop for FfmpegPipe {
    fn drop(&mut self) {
        self.finish();
    }
}

pub(crate) struct OrientVideoRecorder {
    dir: PathBuf,
    base_name: String,
    spec: OrientVideoSpec,
    av1_encoder: String,
    x264_preset: String,
    segment_seq: u32,
    frame_size: Option<(u32, u32)>,
    frame_idx: u64,
    av1: Option<FfmpegPipe>,
    ffv1: Option<FfmpegPipe>,
    x264_rgb: Option<FfmpegPipe>,
    x264_y444: Option<FfmpegPipe>,
    index_file: Option<File>,
    index_path: Option<PathBuf>,
}

impl OrientVideoRecorder {
    pub(crate) fn new(dir: PathBuf, base_name: String, spec: OrientVideoSpec) -> Self {
        let av1_encoder = std::env::var("BGI_SAVE_ORIENT_AV1_ENCODER")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "libsvtav1".to_string());
        let x264_preset = std::env::var("BGI_SAVE_ORIENT_X264_PRESET")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "fast".to_string());
        Self {
            dir,
            base_name,
            spec,
            av1_encoder,
            x264_preset,
            segment_seq: 0,
            frame_size: None,
            frame_idx: 0,
            av1: None,
            ffv1: None,
            x264_rgb: None,
            x264_y444: None,
            index_file: None,
            index_path: None,
        }
    }

    fn close_current(&mut self) {
        if let Some(mut p) = self.av1.take() {
            p.finish();
        }
        if let Some(mut p) = self.ffv1.take() {
            p.finish();
        }
        if let Some(mut p) = self.x264_rgb.take() {
            p.finish();
        }
        if let Some(mut p) = self.x264_y444.take() {
            p.finish();
        }
        if let Some(mut f) = self.index_file.take() {
            let _ = f.flush();
        }
        self.index_path = None;
        self.frame_size = None;
        self.frame_idx = 0;
    }

    fn ensure_started(&mut self, width: u32, height: u32) -> Result<PathBuf, String> {
        if self.frame_size == Some((width, height))
            && let Some(path) = self.index_path.as_ref()
        {
            return Ok(path.clone());
        }
        self.close_current();
        fs::create_dir_all(&self.dir)
            .map_err(|e| format!("创建角度调试目录失败 ({}): {e}", self.dir.display()))?;

        let stem = if self.segment_seq == 0 {
            self.base_name.clone()
        } else {
            format!("{}_s{}", self.base_name, self.segment_seq)
        };
        self.segment_seq += 1;

        if self.spec.av1 {
            let av1_path = self.dir.join(format!("{stem}.av1.mkv"));
            let pipe = if self.av1_encoder == "libsvtav1" {
                FfmpegPipe::spawn(
                    width,
                    height,
                    av1_path,
                    &[
                        "-c:v",
                        "libsvtav1",
                        "-preset",
                        "8",
                        "-crf",
                        "30",
                        "-g",
                        "60",
                        "-pix_fmt",
                        "yuv420p",
                    ],
                )?
            } else {
                FfmpegPipe::spawn(
                    width,
                    height,
                    av1_path,
                    &["-c:v", &self.av1_encoder, "-pix_fmt", "yuv420p"],
                )?
            };
            self.av1 = Some(pipe);
        }

        if self.spec.ffv1 {
            let ffv1_path = self.dir.join(format!("{stem}.ffv1.mkv"));
            let pipe = FfmpegPipe::spawn(
                width,
                height,
                ffv1_path,
                &["-c:v", "ffv1", "-level", "3", "-pix_fmt", "bgr0"],
            )?;
            self.ffv1 = Some(pipe);
        }

        if self.spec.x264_rgb {
            let path = self.dir.join(format!("{stem}.x264rgb.mkv"));
            let pipe = FfmpegPipe::spawn(
                width,
                height,
                path,
                &[
                    "-c:v",
                    "libx264rgb",
                    "-crf",
                    "0",
                    "-preset",
                    &self.x264_preset,
                    "-g",
                    "250",
                ],
            )?;
            self.x264_rgb = Some(pipe);
        }

        if self.spec.x264_y444 {
            let path = self.dir.join(format!("{stem}.x264.mkv"));
            let pipe = FfmpegPipe::spawn(
                width,
                height,
                path,
                &[
                    "-c:v",
                    "libx264",
                    "-crf",
                    "0",
                    "-preset",
                    &self.x264_preset,
                    "-g",
                    "250",
                    "-pix_fmt",
                    "yuv444p",
                ],
            )?;
            self.x264_y444 = Some(pipe);
        }

        let index_path = self.dir.join(format!("{stem}.jsonl"));
        let index_file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&index_path)
            .map_err(|e| format!("创建角度索引文件失败 ({}): {e}", index_path.display()))?;

        self.index_file = Some(index_file);
        self.index_path = Some(index_path.clone());
        self.frame_size = Some((width, height));
        self.frame_idx = 0;
        Ok(index_path)
    }

    pub(crate) fn record_frame(
        &mut self,
        view: bgi_cv::ImageView<'_>,
        meta: OrientFrameMeta<'_>,
    ) -> Result<PathBuf, String> {
        if view.is_empty() || view.format != bgi_cv::ImageFormat::Bgr24 {
            return Err(format!(
                "角度录制帧必须是有效的 Bgr24 ImageView，实际为 {}x{}、格式 {:?}",
                view.width, view.height, view.format
            ));
        }
        // yuv420p 要求宽高为偶数；小地图固定 212x212，这里做兜底拦截。
        if !view.width.is_multiple_of(2) || !view.height.is_multiple_of(2) {
            return Err(format!(
                "角度视频录制要求宽高为偶数，实际为 {}x{}",
                view.width, view.height
            ));
        }

        let expected = (view.width as usize)
            .checked_mul(view.height as usize)
            .and_then(|px| px.checked_mul(3))
            .ok_or_else(|| "角度录制帧尺寸计算溢出".to_string())?;
        let owned;
        let bgr = if view.is_tight() {
            view.data
                .get(..expected)
                .ok_or_else(|| "角度录制帧缓冲区不足".to_string())?
        } else {
            owned = view.to_owned_image();
            owned.data()
        };

        let index_path = self.ensure_started(view.width, view.height)?;
        if let Some(av1) = self.av1.as_mut() {
            av1.write_frame(bgr)?;
        }
        if let Some(ffv1) = self.ffv1.as_mut() {
            ffv1.write_frame(bgr)?;
        }
        if let Some(x264_rgb) = self.x264_rgb.as_mut() {
            x264_rgb.write_frame(bgr)?;
        }
        if let Some(x264_y444) = self.x264_y444.as_mut() {
            x264_y444.write_frame(bgr)?;
        }

        let idx = self.frame_idx;
        self.frame_idx += 1;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let char_json = match meta.char_angle {
            Some(a) => format!("{a:.2}"),
            None => "null".to_string(),
        };
        if let Some(f) = self.index_file.as_mut() {
            let line = format!(
                "{{\"idx\":{idx},\"ts_ms\":{ts_ms},\"src\":\"{}\",\"cam\":{:.2},\"conf\":{:.3},\"char\":{char_json},\"w\":{},\"h\":{}}}\n",
                meta.source, meta.cam_angle, meta.cam_conf, view.width, view.height
            );
            f.write_all(line.as_bytes())
                .and_then(|()| f.flush())
                .map_err(|e| format!("写入角度索引失败 ({}): {e}", index_path.display()))?;
        }
        Ok(index_path)
    }
}

impl Drop for OrientVideoRecorder {
    fn drop(&mut self) {
        self.close_current();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffmpeg_available() -> bool {
        Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn orient_video_recorder_writes_dual_av1_and_ffv1_with_jsonl_index() {
        if !ffmpeg_available() {
            eprintln!("skipping: ffmpeg not found in PATH");
            return;
        }
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("bettergi-orient-vid-{unique}"));
        let _ = fs::remove_dir_all(&dir);

        let w = 212u32;
        let h = 212u32;
        {
            let mut rec = OrientVideoRecorder::new(
                dir.clone(),
                "orient-test".to_string(),
                OrientVideoSpec {
                    av1: true,
                    ffv1: true,
                    x264_rgb: true,
                    x264_y444: true,
                },
            );
            for i in 0..5u8 {
                let mut buf = vec![0u8; (w * h * 3) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let o = ((y * w + x) * 3) as usize;
                        buf[o] = x as u8;
                        buf[o + 1] = y as u8;
                        buf[o + 2] = i.wrapping_mul(40);
                    }
                }
                let view = bgi_cv::ImageView::try_new(
                    &buf,
                    w,
                    h,
                    (w * 3) as usize,
                    bgi_cv::ImageFormat::Bgr24,
                )
                .unwrap();
                rec.record_frame(
                    view,
                    OrientFrameMeta {
                        source: "minimap",
                        cam_angle: 45.0 + i as f32,
                        cam_conf: 0.91,
                        char_angle: Some(90.0),
                    },
                )
                .unwrap();
            }
        }

        let av1 = dir.join("orient-test.av1.mkv");
        let ffv1 = dir.join("orient-test.ffv1.mkv");
        let x264_rgb = dir.join("orient-test.x264rgb.mkv");
        let x264_y444 = dir.join("orient-test.x264.mkv");
        let idx = dir.join("orient-test.jsonl");
        assert!(av1.exists() && fs::metadata(&av1).unwrap().len() > 0);
        assert!(ffv1.exists() && fs::metadata(&ffv1).unwrap().len() > 0);
        assert!(x264_rgb.exists() && fs::metadata(&x264_rgb).unwrap().len() > 0);
        assert!(x264_y444.exists() && fs::metadata(&x264_y444).unwrap().len() > 0);
        let lines: Vec<String> = fs::read_to_string(&idx)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].contains("\"idx\":0") && lines[4].contains("\"idx\":4"));

        let _ = fs::remove_dir_all(&dir);
    }
}
