use std::path::Path;
use std::sync::{Arc, Mutex};

use bgi_task::{AutoPickPrompt, AutoPickTextRoi};
use opencv::core::{
    self, BORDER_CONSTANT, BORDER_DEFAULT, CV_8UC3, CV_8UC4, CV_32F, CV_32S, Mat, MatTraitConst,
    MatTraitConstManual, Point, REDUCE_SUM, Rect, Scalar, Size, Vector,
};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imdecode};
use opencv::imgproc::{
    self, COLOR_BGR2GRAY, COLOR_BGRA2BGR, COLOR_BGRA2GRAY, INTER_AREA, INTER_CUBIC, MORPH_RECT,
    THRESH_BINARY, TM_CCOEFF_NORMED,
};

use crate::CvError;

const PICK_PNG: &[u8] = include_bytes!("../assets/ui/auto_pick_F.png");
const L_PNG: &[u8] = include_bytes!("../assets/ui/auto_pick_L.png");
const SETTINGS_PNG: &[u8] = include_bytes!("../assets/ui/auto_pick_settings.png");
const CHAT_PNG: &[u8] = include_bytes!("../assets/ui/auto_pick_chat.png");
const BASE_WIDTH: i32 = 1920;
const BASE_HEIGHT: i32 = 1080;
const MATCH_THRESHOLD: f64 = 0.80;
const MAX_ASPECT_ERROR: f64 = 0.01;
const PICK_ROI: (i32, i32, i32, i32) = (1090, 330, 60, 420);
const MAX_SCALED_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemplateKind {
    Pick,
    L,
    Settings,
    Chat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScaledTemplateKey {
    kind: TemplateKind,
    width: i32,
    height: i32,
    downscale: bool,
}

/// 按 `(模板类型, 目标尺寸, 降采样/升采样方向)` 缓存缩放后的模板，避免非 1080p 分辨率下每帧重复 `imgproc::resize`。
#[derive(Debug, Default)]
struct ScaledTemplateCache {
    entries: Vec<(ScaledTemplateKey, Arc<Mat>)>,
    #[cfg(test)]
    resize_count: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AutoPickObservation {
    pub prompt: Option<AutoPickPrompt>,
    pub blocked: bool,
    pub width: u32,
    pub height: u32,
}

/// 已裁剪的拾取文字紧凑图像，供 `PaddleOcrEngine::recognize_cropped_bgr_mat`（rec-only）使用。
#[derive(Debug, Clone)]
pub struct AutoPickFastOcrCrop {
    pub(crate) rec_only_bgr: Option<Mat>,
    pub center_x: i32,
    pub center_y: i32,
}

impl AutoPickFastOcrCrop {
    /// 以零拷贝方式借出 `rec_only_bgr` 的只读 [`crate::ImageView`]。
    pub fn rec_only_image_view(&self) -> Result<Option<crate::ImageView<'_>>, CvError> {
        self.rec_only_bgr
            .as_ref()
            .map(crate::image::mat_as_image_view)
            .transpose()
    }
}

#[derive(Debug, Clone)]
pub struct AutoPickPromptMatcher {
    pick: Arc<Mat>,
    l: Arc<Mat>,
    settings: Arc<Mat>,
    chat: Arc<Mat>,
    scaled_cache: Arc<Mutex<ScaledTemplateCache>>,
}

impl AutoPickPromptMatcher {
    pub fn new() -> Result<Self, CvError> {
        Ok(Self {
            pick: Arc::new(decode_png(PICK_PNG)?),
            l: Arc::new(decode_png(L_PNG)?),
            settings: Arc::new(decode_png(SETTINGS_PNG)?),
            chat: Arc::new(decode_png(CHAT_PNG)?),
            scaled_cache: Arc::new(Mutex::new(ScaledTemplateCache::default())),
        })
    }

    pub fn from_assets(
        pick: impl AsRef<Path>,
        l: impl AsRef<Path>,
        settings: impl AsRef<Path>,
        chat: impl AsRef<Path>,
    ) -> Result<Self, CvError> {
        Ok(Self {
            pick: Arc::new(decode_file(pick.as_ref())?),
            l: Arc::new(decode_file(l.as_ref())?),
            settings: Arc::new(decode_file(settings.as_ref())?),
            chat: Arc::new(decode_file(chat.as_ref())?),
            scaled_cache: Arc::new(Mutex::new(ScaledTemplateCache::default())),
        })
    }

    /// 获取指定缩放比例下的模板（与 `imgproc::resize` 逐像素位等价）。
    /// - `(scale - 1.0).abs() <= 0.02` 时零锁返回原始模板引用；
    /// - 其它比例命中实例内有界 LRU 缓存时零拷贝返回 `Arc<Mat>`，消除每帧重复缩放。
    fn scaled_template(
        &self,
        kind: TemplateKind,
        base: &Arc<Mat>,
        scale: f64,
    ) -> Result<Arc<Mat>, CvError> {
        if (scale - 1.0).abs() <= 0.02 {
            return Ok(Arc::clone(base));
        }
        let width = (f64::from(base.cols()) * scale).round().max(4.0) as i32;
        let height = (f64::from(base.rows()) * scale).round().max(4.0) as i32;
        let downscale = scale < 1.0;
        let key = ScaledTemplateKey {
            kind,
            width,
            height,
            downscale,
        };
        {
            let mut cache = self
                .scaled_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(pos) = cache.entries.iter().position(|(k, _)| *k == key) {
                let last = cache.entries.len() - 1;
                if pos != last {
                    let item = cache.entries.remove(pos);
                    let hit = Arc::clone(&item.1);
                    cache.entries.push(item);
                    return Ok(hit);
                }
                return Ok(Arc::clone(&cache.entries[pos].1));
            }
        }
        let interpolation = if downscale { INTER_AREA } else { INTER_CUBIC };
        let mut resized = Mat::default();
        imgproc::resize(
            &**base,
            &mut resized,
            Size::new(width, height),
            0.0,
            0.0,
            interpolation,
        )?;
        let arc = Arc::new(resized);
        let mut cache = self
            .scaled_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = cache.entries.iter().find(|(k, _)| *k == key) {
            return Ok(Arc::clone(&existing.1));
        }
        #[cfg(test)]
        {
            cache.resize_count += 1;
        }
        if cache.entries.len() >= MAX_SCALED_CACHE_ENTRIES {
            cache.entries.remove(0);
        }
        cache.entries.push((key, Arc::clone(&arc)));
        Ok(arc)
    }

    pub(crate) fn observe(&self, full_bgr: &Mat) -> Result<AutoPickObservation, CvError> {
        let (observation, _) = self.observe_mat(full_bgr, true, false)?;
        Ok(observation)
    }

    /// 零拷贝视图入口：检测自动拾取提示。
    pub fn observe_view(
        &self,
        full: crate::ImageView<'_>,
    ) -> Result<AutoPickObservation, CvError> {
        crate::with_mat_view(full, |m| self.observe(m))
    }

    /// Directly observes packed `BGR24` or `BGRA` frame bytes without cloning the full frame or
    /// converting pixels outside the prompt / safety / text ROIs to grayscale.
    pub fn observe_frame(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<AutoPickObservation, CvError> {
        let (observation, _) = self.observe_frame_internal(bytes, width, height, is_bgr24, false)?;
        Ok(observation)
    }

    /// 仅检测原始 `[F]` 交互键图标（对齐 C# `AutoPickAssets.PickRo`，不套用自动拾取的
    /// `chat` / `settings` 齿轮屏蔽过滤），用于秘境钥匙、石化古树、秘境入口、地脉花等交互。
    pub fn has_raw_f_key(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<bool, CvError> {
        let channels = if is_bgr24 { 3 } else { 4 };
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(channels))
            .ok_or_else(|| CvError::InvalidImage("图像尺寸溢出".into()))?;
        if width < 320 || height < 240 || bytes.len() < expected {
            return Ok(false);
        }
        let mat_type = if is_bgr24 { CV_8UC3 } else { CV_8UC4 };
        let view = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                height as i32,
                width as i32,
                mat_type,
                bytes.as_ptr() as *mut std::ffi::c_void,
                (width as usize) * channels,
            )
        }?;
        let w = view.cols();
        let h = view.rows();
        let aspect = f64::from(w) / f64::from(h);
        if (aspect - f64::from(BASE_WIDTH) / f64::from(BASE_HEIGHT)).abs() > MAX_ASPECT_ERROR {
            return Ok(false);
        }
        let scale = (f64::from(w) / f64::from(BASE_WIDTH))
            .min(f64::from(h) / f64::from(BASE_HEIGHT));
        let Some(pick_roi) = scaled_roi(PICK_ROI, scale, w, h) else {
            return Ok(false);
        };
        let pick_tpl = self.scaled_template(TemplateKind::Pick, &self.pick, scale)?;
        AUTO_PICK_SCRATCH.with(|cell| {
            let scratch = &mut *cell.borrow_mut();
            roi_to_gray_into(&view, pick_roi, is_bgr24, &mut scratch.pick_gray)?;
            Ok(match_template_into(
                &scratch.pick_gray,
                &pick_tpl,
                pick_roi,
                MATCH_THRESHOLD,
                &mut scratch.pick_match_res,
            )?
            .is_some())
        })
    }

    /// Observes packed frame bytes and, when a pickup prompt is active (not fading out), extracts
    /// a tight white-text BGR crop for `rec-only` OCR matching C# `TextRectExtractor`.
    pub fn observe_frame_with_ocr_crop(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(AutoPickObservation, Option<AutoPickFastOcrCrop>), CvError> {
        self.observe_frame_internal(bytes, width, height, is_bgr24, true)
    }

    /// Observes a sub-rectangle `(roi_x, roi_y, roi_w, roi_h)` (with explicit `row_stride`) in
    /// full-frame `(full_w, full_h)` coordinates without copying the full frame.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_roi(
        &self,
        slice: &[u8],
        roi_x: u32,
        roi_y: u32,
        roi_w: u32,
        roi_h: u32,
        row_stride: usize,
        full_w: u32,
        full_h: u32,
        is_bgr24: bool,
    ) -> Result<AutoPickObservation, CvError> {
        let (observation, _) = self.observe_roi_internal(
            slice, roi_x, roi_y, roi_w, roi_h, row_stride, full_w, full_h, is_bgr24, false,
        )?;
        Ok(observation)
    }

    /// Observes a sub-rectangle `(roi_x, roi_y, roi_w, roi_h)` (with explicit `row_stride`) and,
    /// when a pickup prompt is active (not fading out), extracts a tight white-text BGR crop for
    /// `rec-only` OCR. Returned coordinates are in full-frame `(full_w, full_h)` space.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_roi_with_ocr_crop(
        &self,
        slice: &[u8],
        roi_x: u32,
        roi_y: u32,
        roi_w: u32,
        roi_h: u32,
        row_stride: usize,
        full_w: u32,
        full_h: u32,
        is_bgr24: bool,
    ) -> Result<(AutoPickObservation, Option<AutoPickFastOcrCrop>), CvError> {
        self.observe_roi_internal(
            slice, roi_x, roi_y, roi_w, roi_h, row_stride, full_w, full_h, is_bgr24, true,
        )
    }

    fn observe_frame_internal(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        extract_ocr_crop: bool,
    ) -> Result<(AutoPickObservation, Option<AutoPickFastOcrCrop>), CvError> {
        let channels = if is_bgr24 { 3 } else { 4 };
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(channels))
            .ok_or_else(|| CvError::InvalidImage("图像尺寸溢出".into()))?;
        if width == 0 || height == 0 || bytes.len() < expected {
            return Err(CvError::InvalidImage(format!(
                "期望至少 {expected} 字节 ({width}x{height}x{channels})，实际 {}",
                bytes.len()
            )));
        }
        let mat_type = if is_bgr24 { CV_8UC3 } else { CV_8UC4 };
        let view = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                height as i32,
                width as i32,
                mat_type,
                bytes.as_ptr() as *mut std::ffi::c_void,
                (width as usize) * channels,
            )
        }?;
        self.observe_mat(&view, is_bgr24, extract_ocr_crop)
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_roi_internal(
        &self,
        slice: &[u8],
        roi_x: u32,
        roi_y: u32,
        roi_w: u32,
        roi_h: u32,
        row_stride: usize,
        full_w: u32,
        full_h: u32,
        is_bgr24: bool,
        extract_ocr_crop: bool,
    ) -> Result<(AutoPickObservation, Option<AutoPickFastOcrCrop>), CvError> {
        let channels = if is_bgr24 { 3 } else { 4 };
        let min_row_bytes = (roi_w as usize)
            .checked_mul(channels)
            .ok_or_else(|| CvError::InvalidImage("ROI 行宽溢出".into()))?;
        if roi_w == 0 || roi_h == 0 || full_w == 0 || full_h == 0 {
            return Ok((
                AutoPickObservation {
                    width: full_w,
                    height: full_h,
                    ..AutoPickObservation::default()
                },
                None,
            ));
        }
        if row_stride < min_row_bytes {
            return Err(CvError::InvalidImage(format!(
                "ROI 行跨度 {row_stride} 小于最小行宽 {min_row_bytes} ({roi_w}x{channels})"
            )));
        }
        let required = ((roi_h - 1) as usize)
            .checked_mul(row_stride)
            .and_then(|v| v.checked_add(min_row_bytes))
            .ok_or_else(|| CvError::InvalidImage("ROI 字节数溢出".into()))?;
        if slice.len() < required {
            return Err(CvError::InvalidImage(format!(
                "期望至少 {required} 字节 (ROI {roi_w}x{roi_h} stride={row_stride})，实际 {}",
                slice.len()
            )));
        }
        let mat_type = if is_bgr24 { CV_8UC3 } else { CV_8UC4 };
        let view = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                roi_h as i32,
                roi_w as i32,
                mat_type,
                slice.as_ptr() as *mut std::ffi::c_void,
                row_stride,
            )
        }?;
        self.observe_mat_in_roi(
            &view,
            roi_x as i32,
            roi_y as i32,
            full_w as i32,
            full_h as i32,
            is_bgr24,
            extract_ocr_crop,
        )
    }

    fn observe_mat(
        &self,
        frame: &Mat,
        is_bgr24: bool,
        extract_ocr_crop: bool,
    ) -> Result<(AutoPickObservation, Option<AutoPickFastOcrCrop>), CvError> {
        if frame.empty() {
            return Ok((AutoPickObservation::default(), None));
        }
        self.observe_mat_in_roi(
            frame,
            0,
            0,
            frame.cols(),
            frame.rows(),
            is_bgr24,
            extract_ocr_crop,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_mat_in_roi(
        &self,
        frame: &Mat,
        origin_x: i32,
        origin_y: i32,
        width: i32,
        height: i32,
        is_bgr24: bool,
        extract_ocr_crop: bool,
    ) -> Result<(AutoPickObservation, Option<AutoPickFastOcrCrop>), CvError> {
        if frame.empty() {
            return Ok((AutoPickObservation::default(), None));
        }
        let view_w = frame.cols();
        let view_h = frame.rows();
        let mut observation = AutoPickObservation {
            width: width as u32,
            height: height as u32,
            ..AutoPickObservation::default()
        };
        if width < 320 || height < 240 {
            return Ok((observation, None));
        }
        let aspect = f64::from(width) / f64::from(height);
        if (aspect - f64::from(BASE_WIDTH) / f64::from(BASE_HEIGHT)).abs() > MAX_ASPECT_ERROR {
            return Ok((observation, None));
        }
        let scale = (f64::from(width) / f64::from(BASE_WIDTH))
            .min(f64::from(height) / f64::from(BASE_HEIGHT));
        let Some(pick_roi) = scaled_roi(PICK_ROI, scale, width, height) else {
            return Ok((observation, None));
        };
        let Some(pick_local) = full_to_local(pick_roi, origin_x, origin_y, view_w, view_h) else {
            return Ok((observation, None));
        };
        let pick_tpl = self.scaled_template(TemplateKind::Pick, &self.pick, scale)?;
        AUTO_PICK_SCRATCH.with(|cell| {
            let scratch = &mut *cell.borrow_mut();
            roi_to_gray_into(frame, pick_local, is_bgr24, &mut scratch.pick_gray)?;
            let Some(pick) = match_template_tiled_into(
                &scratch.pick_gray,
                &pick_tpl,
                pick_roi,
                MATCH_THRESHOLD,
                64,
                160,
                &mut scratch.pick_match_res,
                &mut scratch.pick_match_res_edge,
            )?
            else {
                return Ok((observation, None));
            };

            let l_roi = scaled_roi((BASE_WIDTH - 110, 550, 70, 100), scale, width, height);
            if let Some(roi) = l_roi
                && let Some(l_local) = full_to_local(roi, origin_x, origin_y, view_w, view_h)
            {
                let l_tpl = self.scaled_template(TemplateKind::L, &self.l, scale)?;
                roi_to_gray_into(frame, l_local, is_bgr24, &mut scratch.l_gray)?;
                if match_template_into(
                    &scratch.l_gray,
                    &l_tpl,
                    roi,
                    MATCH_THRESHOLD,
                    &mut scratch.l_match_res,
                )?
                .is_some()
                {
                    observation.blocked = true;
                    return Ok((observation, None));
                }
            }

            let icon_roi = relative_roi(
                pick.rect,
                (60, 0),
                (55, self.pick.rows()),
                scale,
                (width, height),
            );
            let Some(icon_roi) = icon_roi else {
                observation.blocked = true;
                return Ok((observation, None));
            };
            let Some(icon_local) = full_to_local(icon_roi, origin_x, origin_y, view_w, view_h)
            else {
                observation.blocked = true;
                return Ok((observation, None));
            };
            roi_to_gray_into(frame, icon_local, is_bgr24, &mut scratch.icon_gray)?;
            for (kind, base) in [
                (TemplateKind::Chat, &self.chat),
                (TemplateKind::Settings, &self.settings),
            ] {
                let tpl = self.scaled_template(kind, base, scale)?;
                if match_template_into(
                    &scratch.icon_gray,
                    &tpl,
                    icon_roi,
                    MATCH_THRESHOLD,
                    &mut scratch.icon_match_res,
                )?
                .is_some()
                {
                    observation.blocked = true;
                    return Ok((observation, None));
                }
            }

            let Some(text_rect) = relative_roi(
                pick.rect,
                (115, 0),
                (285, self.pick.rows()),
                scale,
                (width, height),
            ) else {
                observation.blocked = true;
                return Ok((observation, None));
            };
            let Some(text_local) = full_to_local(text_rect, origin_x, origin_y, view_w, view_h)
            else {
                observation.blocked = true;
                return Ok((observation, None));
            };
            roi_to_gray_into(frame, text_local, is_bgr24, &mut scratch.text_gray)?;
            if is_picking_fade(&scratch.text_gray, &mut scratch.sobel)? {
                observation.blocked = true;
                return Ok((observation, None));
            }

            let fast_crop = if extract_ocr_crop {
                Some(extract_text_crop_bgr(
                    frame,
                    origin_x,
                    origin_y,
                    text_rect,
                    is_bgr24,
                    scratch,
                )?)
            } else {
                None
            };
            observation.prompt = Some(AutoPickPrompt {
                identity: prompt_identity(width, height, text_rect, &scratch.text_gray),
                text_roi: AutoPickTextRoi {
                    x0: normalized_lower(text_rect.x, width),
                    y0: normalized_lower(text_rect.y, height),
                    x1: normalized_upper(text_rect.x + text_rect.width, width),
                    y1: normalized_upper(text_rect.y + text_rect.height, height),
                },
            });
            Ok((observation, fast_crop))
        })
    }
}

/// Returns `(x, y, width, height)` in full-frame pixel coordinates covering the F-key search
/// region (`PICK_ROI`), the adjacent chat/settings icon filter region, and the entire pickup-item
/// text OCR region (`text_roi` / `rec_only_bgr`).
pub fn auto_pick_capture_roi(full_w: u32, full_h: u32) -> (u32, u32, u32, u32) {
    if full_w < 320 || full_h < 240 {
        return (0, 0, full_w, full_h);
    }
    let scale = (f64::from(full_w) / f64::from(BASE_WIDTH))
        .min(f64::from(full_h) / f64::from(BASE_HEIGHT));
    // Covers PICK_ROI (1090, 330, 60, 420), icon_roi (+60, +55), and text_rect (+115, +285):
    // x ∈ [1090, 1550], y ∈ [330, 750] at 1920x1080.
    match scaled_roi(
        (PICK_ROI.0, PICK_ROI.1, 460, PICK_ROI.3),
        scale,
        full_w as i32,
        full_h as i32,
    ) {
        Some(r) => (r.x as u32, r.y as u32, r.width as u32, r.height as u32),
        None => (0, 0, full_w, full_h),
    }
}

fn full_to_local(
    full_rect: Rect,
    origin_x: i32,
    origin_y: i32,
    view_w: i32,
    view_h: i32,
) -> Option<Rect> {
    let lx = full_rect.x - origin_x;
    let ly = full_rect.y - origin_y;
    if lx < 0 || ly < 0 || lx + full_rect.width > view_w || ly + full_rect.height > view_h {
        return None;
    }
    Some(Rect::new(lx, ly, full_rect.width, full_rect.height))
}

#[derive(Debug, Clone, Copy)]
struct TemplateMatch {
    rect: Rect,
}

fn scaled_roi(roi: (i32, i32, i32, i32), scale: f64, width: i32, height: i32) -> Option<Rect> {
    let (x, y, w, h) = roi;
    let right = (f64::from(x + w) * scale).round() as i32;
    let bottom = (f64::from(y + h) * scale).round() as i32;
    let x = (f64::from(x) * scale).round() as i32;
    let y = (f64::from(y) * scale).round() as i32;
    rect(
        x,
        y,
        right.saturating_sub(x),
        bottom.saturating_sub(y),
        width,
        height,
    )
}

fn relative_roi(
    prompt: Rect,
    offset: (i32, i32),
    size: (i32, i32),
    scale: f64,
    frame_size: (i32, i32),
) -> Option<Rect> {
    let x = prompt.x + (f64::from(offset.0) * scale).round() as i32;
    let y = prompt.y + (f64::from(offset.1) * scale).round() as i32;
    let width = (f64::from(size.0) * scale).round().max(1.0) as i32;
    let height = (f64::from(size.1) * scale).round().max(1.0) as i32;
    rect(x, y, width, height, frame_size.0, frame_size.1)
}

fn rect(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    frame_width: i32,
    frame_height: i32,
) -> Option<Rect> {
    if width <= 0 || height <= 0 || x >= frame_width || y >= frame_height {
        return None;
    }
    let x = x.max(0);
    let y = y.max(0);
    let width = width.min(frame_width - x);
    let height = height.min(frame_height - y);
    (width > 0 && height > 0).then_some(Rect::new(x, y, width, height))
}

/// 每线程复用的自动拾取临时矩阵与形态学结构元缓存，避免高频调用反复申请/释放 OpenCV `Mat`。
struct AutoPickScratch {
    pick_gray: Mat,
    l_gray: Mat,
    icon_gray: Mat,
    text_gray: Mat,
    pick_match_res: Mat,
    pick_match_res_edge: Mat,
    l_match_res: Mat,
    icon_match_res: Mat,
    sobel: Mat,
    bin: Mat,
    eroded: Mat,
    dilated: Mat,
    projection: Mat,
    erode_kernel: Option<Mat>,
    dilate_kernel: Option<Mat>,
    v_kernel: Option<Mat>,
}

impl Default for AutoPickScratch {
    fn default() -> Self {
        Self {
            pick_gray: Mat::default(),
            l_gray: Mat::default(),
            icon_gray: Mat::default(),
            text_gray: Mat::default(),
            pick_match_res: Mat::default(),
            pick_match_res_edge: Mat::default(),
            l_match_res: Mat::default(),
            icon_match_res: Mat::default(),
            sobel: Mat::default(),
            bin: Mat::default(),
            eroded: Mat::default(),
            dilated: Mat::default(),
            projection: Mat::default(),
            erode_kernel: None,
            dilate_kernel: None,
            v_kernel: None,
        }
    }
}

thread_local! {
    static AUTO_PICK_SCRATCH: std::cell::RefCell<AutoPickScratch> =
        std::cell::RefCell::new(AutoPickScratch::default());
}

fn match_template_into(
    image: &impl core::ToInputArray,
    template: &Mat,
    roi: Rect,
    threshold: f64,
    result: &mut Mat,
) -> Result<Option<TemplateMatch>, CvError> {
    if template.cols() > roi.width || template.rows() > roi.height {
        return Ok(None);
    }
    imgproc::match_template(
        image,
        template,
        result,
        TM_CCOEFF_NORMED,
        &core::no_array(),
    )?;
    let mut score = 0.0;
    let mut location = Point::default();
    core::min_max_loc(
        result,
        None,
        Some(&mut score),
        None,
        Some(&mut location),
        &core::no_array(),
    )?;
    Ok(
        (score.is_finite() && score >= threshold).then_some(TemplateMatch {
            rect: Rect::new(
                roi.x + location.x,
                roi.y + location.y,
                template.cols(),
                template.rows(),
            ),
        }),
    )
}

/// Tiled variant of `match_template_into` keeping each OpenCV `matchTemplate` call inside
/// `max_tile_w x max_tile_h` so internal work buffers stay well below Windows Heap's 512 KB
/// `VirtualAlloc` threshold while finding the exact global peak above `threshold`.
#[allow(clippy::too_many_arguments)]
fn match_template_tiled_into(
    image: &Mat,
    template: &Mat,
    roi: Rect,
    threshold: f64,
    max_tile_w: i32,
    max_tile_h: i32,
    main_res: &mut Mat,
    edge_res: &mut Mat,
) -> Result<Option<TemplateMatch>, CvError> {
    let tw = template.cols();
    let th = template.rows();
    if tw <= 0 || th <= 0 || tw > roi.width || th > roi.height {
        return Ok(None);
    }

    let tile_w = max_tile_w.max(tw);
    let tile_h = max_tile_h.max(th);
    let step_x = (tile_w - tw + 1).max(1);
    let step_y = (tile_h - th + 1).max(1);

    let mut best: Option<(f64, Rect)> = None;
    let mut ty = 0;
    loop {
        let cur_h = (roi.height - ty).min(tile_h);
        let mut tx = 0;
        loop {
            let cur_w = (roi.width - tx).min(tile_w);
            let sub = Mat::roi(image, Rect::new(tx, ty, cur_w, cur_h))?;
            // 主分块与边缘余量分块分槽复用结果矩阵，避免每次遍历末块时触发 Mat::create 重分配。
            let result = if cur_w == tile_w && cur_h == tile_h {
                &mut *main_res
            } else {
                &mut *edge_res
            };
            imgproc::match_template(
                &sub,
                template,
                result,
                TM_CCOEFF_NORMED,
                &core::no_array(),
            )?;
            let mut score = 0.0;
            let mut location = Point::default();
            core::min_max_loc(
                result,
                None,
                Some(&mut score),
                None,
                Some(&mut location),
                &core::no_array(),
            )?;
            if score.is_finite()
                && score >= threshold
                && best.is_none_or(|(prev, _)| score > prev)
            {
                best = Some((
                    score,
                    Rect::new(
                        roi.x + tx + location.x,
                        roi.y + ty + location.y,
                        tw,
                        th,
                    ),
                ));
            }
            if tx + cur_w >= roi.width {
                break;
            }
            tx += step_x;
        }
        if ty + cur_h >= roi.height {
            break;
        }
        ty += step_y;
    }
    Ok(best.map(|(_, r)| TemplateMatch { rect: r }))
}

fn normalized_lower(value: i32, size: i32) -> f32 {
    let mut normalized = value as f32 / size as f32;
    for _ in 0..2 {
        if (normalized * size as f32).floor() >= value as f32 {
            break;
        }
        normalized = normalized.next_up();
    }
    normalized
}

fn normalized_upper(value: i32, size: i32) -> f32 {
    let mut normalized = value as f32 / size as f32;
    for _ in 0..2 {
        if (normalized * size as f32).ceil() <= value as f32 {
            break;
        }
        normalized = normalized.next_down();
    }
    normalized
}

fn roi_to_gray_into(
    frame: &Mat,
    roi: Rect,
    is_bgr24: bool,
    dst: &mut Mat,
) -> Result<(), CvError> {
    let sub = Mat::roi(frame, roi)?;
    let code = if is_bgr24 {
        COLOR_BGR2GRAY
    } else {
        COLOR_BGRA2GRAY
    };
    imgproc::cvt_color(
        &sub,
        dst,
        code,
        0,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )?;
    Ok(())
}

/// 匹配 C# `AutoPickTrigger` 的“已在拾取中”渐变检测：文字区顶部 3 行水平 Sobel 均值 < -3 时跳过。
fn is_picking_fade(text_gray: &Mat, sobel: &mut Mat) -> Result<bool, CvError> {
    if text_gray.cols() < 3 || text_gray.rows() <= 0 {
        return Ok(false);
    }
    let band = Mat::roi(
        text_gray,
        Rect::new(0, 0, text_gray.cols(), text_gray.rows().min(3)),
    )?;
    imgproc::sobel(
        &band,
        sobel,
        CV_32F,
        1,
        0,
        3,
        1.0,
        0.0,
        BORDER_DEFAULT,
    )?;
    let avg_grad = core::mean(sobel, &core::no_array())?[0];
    Ok(avg_grad.is_finite() && avg_grad < -3.0)
}

    /// 对齐 C# `TextRectExtractor.GetTextBoundingRect` 提取纯白文字紧凑区域供 `rec-only` OCR。
    /// 先以温和去噪提取高亮主体；若淡入初期亮度偏低（120..155）导致前景为空，回退无腐蚀列投影，
    /// 避免 3x3 腐蚀抹掉细笔画而退回慢速 det+rec 并连续多帧返回 0 条。
fn extract_text_crop_bgr(
    frame: &Mat,
    origin_x: i32,
    origin_y: i32,
    text_rect: Rect,
    is_bgr24: bool,
    scratch: &mut AutoPickScratch,
) -> Result<AutoPickFastOcrCrop, CvError> {
    let find_last_non_empty = |mask: &Mat, projection: &mut Mat| -> Result<i32, CvError> {
        core::reduce(mask, projection, 0, REDUCE_SUM, CV_32S)?;
        let col_sums = projection.at_row::<i32>(0)?;
        let mut gap_count = 0usize;
        let mut last = -1i32;
        for (x, &sum) in col_sums.iter().enumerate() {
            if sum > 0 {
                last = x as i32;
                gap_count = 0;
            } else {
                gap_count += 1;
                if gap_count > 30 {
                    break;
                }
            }
        }
        Ok(last)
    };

    if scratch.erode_kernel.is_none() {
        scratch.erode_kernel = Some(imgproc::get_structuring_element(
            MORPH_RECT,
            Size::new(2, 2),
            Point::new(-1, -1),
        )?);
    }
    if scratch.dilate_kernel.is_none() {
        scratch.dilate_kernel = Some(imgproc::get_structuring_element(
            MORPH_RECT,
            Size::new(3, 3),
            Point::new(-1, -1),
        )?);
    }
    let erode_kernel = scratch.erode_kernel.as_ref().unwrap();
    let dilate_kernel = scratch.dilate_kernel.as_ref().unwrap();

    imgproc::threshold(
        &scratch.text_gray,
        &mut scratch.bin,
        150.0,
        255.0,
        THRESH_BINARY,
    )?;
    imgproc::erode(
        &scratch.bin,
        &mut scratch.eroded,
        erode_kernel,
        Point::new(-1, -1),
        1,
        BORDER_CONSTANT,
        Scalar::default(),
    )?;
    imgproc::dilate(
        &scratch.eroded,
        &mut scratch.dilated,
        dilate_kernel,
        Point::new(-1, -1),
        2,
        BORDER_CONSTANT,
        Scalar::default(),
    )?;

    let mut last_non_empty = find_last_non_empty(&scratch.dilated, &mut scratch.projection)?;
    if last_non_empty <= 5 {
        // 淡入首帧或细笔画白字：跳过腐蚀，改用 125 阈值 + 垂直 2px 连通要求过滤孤立噪点。
        if scratch.v_kernel.is_none() {
            scratch.v_kernel = Some(imgproc::get_structuring_element(
                MORPH_RECT,
                Size::new(1, 2),
                Point::new(-1, -1),
            )?);
        }
        let v_kernel = scratch.v_kernel.as_ref().unwrap();
        let dilate_kernel = scratch.dilate_kernel.as_ref().unwrap();
        imgproc::threshold(
            &scratch.text_gray,
            &mut scratch.bin,
            125.0,
            255.0,
            THRESH_BINARY,
        )?;
        imgproc::erode(
            &scratch.bin,
            &mut scratch.eroded,
            v_kernel,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        imgproc::dilate(
            &scratch.eroded,
            &mut scratch.dilated,
            dilate_kernel,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        last_non_empty = find_last_non_empty(&scratch.dilated, &mut scratch.projection)?;
    }

    let center_y = text_rect.y + text_rect.height / 2;
    if last_non_empty > 5 && text_rect.height > 5 {
        let crop_w = (last_non_empty + 6).min(text_rect.width);
        let crop_rect = Rect::new(
            text_rect.x - origin_x,
            text_rect.y - origin_y,
            crop_w,
            text_rect.height,
        );
        let sub = Mat::roi(frame, crop_rect)?;
        let bgr = if is_bgr24 {
            sub.try_clone()?
        } else {
            let mut converted = Mat::default();
            imgproc::cvt_color(
                &sub,
                &mut converted,
                COLOR_BGRA2BGR,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            converted
        };
        Ok(AutoPickFastOcrCrop {
            rec_only_bgr: Some(bgr),
            center_x: text_rect.x + crop_w / 2,
            center_y,
        })
    } else {
        Ok(AutoPickFastOcrCrop {
            rec_only_bgr: None,
            center_x: text_rect.x + text_rect.width / 2,
            center_y,
        })
    }
}

fn prompt_identity(width: i32, height: i32, text_rect: Rect, text_gray: &Mat) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for value in [
        width as u64,
        height as u64,
        text_rect.x as u64,
        text_rect.y as u64,
        text_rect.width as u64,
        text_rect.height as u64,
    ] {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    // 将文本 ROI 内 16x4 采样亮度粗量化后混入哈希，使同一屏幕槽位出现不同物品时立即产生新 identity。
    if text_rect.width >= 4 && text_rect.height >= 4 {
        for gy in 0..4 {
            let py = (((gy * 2 + 1) * text_rect.height) / 8)
                .clamp(0, text_gray.rows().saturating_sub(1));
            for gx in 0..16 {
                let px = (((gx * 2 + 1) * text_rect.width) / 32)
                    .clamp(0, text_gray.cols().saturating_sub(1));
                let luma = match text_gray.at_2d::<u8>(py, px) {
                    Ok(v) => *v >> 5,
                    Err(e) => {
                        tracing::debug!(
                            target: "bgi::vision",
                            px,
                            py,
                            error = %e,
                            "prompt_identity failed to sample pixel; defaulting to 0"
                        );
                        0
                    }
                };
                hash ^= u64::from(luma);
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
    }
    hash
}

fn decode_png(bytes: &[u8]) -> Result<Mat, CvError> {
    let decoded = imdecode(&Vector::<u8>::from_slice(bytes), IMREAD_GRAYSCALE)?;
    if decoded.empty() {
        return Err(CvError::InvalidImage("自动拾取模板解码失败".into()));
    }
    Ok(decoded)
}

fn decode_file(path: &Path) -> Result<Mat, CvError> {
    decode_png(&std::fs::read(path)?)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use opencv::core::CV_8UC3;
    use opencv::prelude::{MatExprTraitConst, MatTrait};

    use super::*;

    fn paste_scaled(mut image: Mat, template: &Mat, x: i32, y: i32, scale: f64) -> Mat {
        let mut resized = Mat::default();
        imgproc::resize(
            template,
            &mut resized,
            Size::new(
                (f64::from(template.cols()) * scale).round() as i32,
                (f64::from(template.rows()) * scale).round() as i32,
            ),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut bgr = Mat::default();
        imgproc::cvt_color(
            &resized,
            &mut bgr,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut target = Mat::roi_mut(&mut image, Rect::new(x, y, bgr.cols(), bgr.rows())).unwrap();
        bgr.copy_to(&mut target).unwrap();
        image
    }

    fn screen(scale: f64, prompt: bool, l: bool, unsafe_icon: Option<&[u8]>) -> Mat {
        let mut image = Mat::zeros(
            (f64::from(BASE_HEIGHT) * scale).round() as i32,
            (f64::from(BASE_WIDTH) * scale).round() as i32,
            CV_8UC3,
        )
        .unwrap()
        .to_mat()
        .unwrap();
        if prompt {
            image = paste_scaled(
                image,
                &decode_png(PICK_PNG).unwrap(),
                (1110.0 * scale).round() as i32,
                (500.0 * scale).round() as i32,
                scale,
            );
        }
        if l {
            image = paste_scaled(
                image,
                &decode_png(L_PNG).unwrap(),
                (1820.0 * scale).round() as i32,
                (560.0 * scale).round() as i32,
                scale,
            );
        }
        if let Some(icon) = unsafe_icon {
            image = paste_scaled(
                image,
                &decode_png(icon).unwrap(),
                (1170.0 * scale).round() as i32,
                (500.0 * scale).round() as i32,
                scale,
            );
        }
        image
    }

    #[test]
    fn detects_prompt_and_anchors_text_roi_at_reference_and_reduced_resolution() {
        let matcher = AutoPickPromptMatcher::new().unwrap();
        for scale in [1.0_f64, 2.0 / 3.0] {
            let observation = matcher.observe(&screen(scale, true, false, None)).unwrap();
            let prompt = observation
                .prompt
                .unwrap_or_else(|| panic!("scale={scale}: {observation:?}"));
            assert!(!observation.blocked, "scale={scale}: {observation:?}");
            let width = (f64::from(BASE_WIDTH) * scale).round() as i32;
            let height = (f64::from(BASE_HEIGHT) * scale).round() as i32;
            assert_eq!(
                (prompt.text_roi.x0 * width as f32).floor() as i32,
                (1225.0 * scale).round() as i32
            );
            assert_eq!(
                (prompt.text_roi.x1 * width as f32).ceil() as i32,
                (1510.0 * scale).round() as i32
            );
            assert_eq!(
                (prompt.text_roi.y0 * height as f32).floor() as i32,
                (500.0 * scale).round() as i32
            );
            assert_eq!(
                (prompt.text_roi.y1 * height as f32).ceil() as i32,
                (500.0 * scale).round() as i32 + (32.0 * scale).round() as i32,
                "scale={scale}: {prompt:?}"
            );
        }
    }

    #[test]
    fn missing_prompt_or_prompt_outside_roi_never_produces_candidate() {
        let matcher = AutoPickPromptMatcher::new().unwrap();
        assert!(
            matcher
                .observe(&screen(1.0, false, false, None))
                .unwrap()
                .prompt
                .is_none()
        );
        let mut outside = screen(1.0, false, false, None);
        outside = paste_scaled(outside, &decode_png(PICK_PNG).unwrap(), 1300, 500, 1.0);
        assert!(matcher.observe(&outside).unwrap().prompt.is_none());
    }

    #[test]
    fn non_widescreen_frames_fail_closed_before_roi_matching() {
        let matcher = AutoPickPromptMatcher::new().unwrap();
        let mut image = Mat::zeros(1200, 1600, CV_8UC3).unwrap().to_mat().unwrap();
        image = paste_scaled(image, &decode_png(PICK_PNG).unwrap(), 925, 566, 5.0 / 6.0);
        image = paste_scaled(image, &decode_png(L_PNG).unwrap(), 1517, 617, 5.0 / 6.0);
        let observation = matcher.observe(&image).unwrap();
        assert_eq!((observation.width, observation.height), (1600, 1200));
        assert!(observation.prompt.is_none());
    }

    #[test]
    fn l_key_chat_and_settings_icons_block_pickup() {
        let matcher = AutoPickPromptMatcher::new().unwrap();
        for (l, icon) in [
            (true, None),
            (false, Some(CHAT_PNG)),
            (false, Some(SETTINGS_PNG)),
        ] {
            let observation = matcher.observe(&screen(1.0, true, l, icon)).unwrap();
            assert!(observation.blocked);
            assert!(observation.prompt.is_none());
        }
    }

    #[test]
    fn empty_and_non_bgr_frames_fail_closed() {
        let matcher = AutoPickPromptMatcher::new().unwrap();
        assert_eq!(
            matcher.observe(&Mat::default()).unwrap(),
            AutoPickObservation::default()
        );
        let mut gray = Mat::zeros(1080, 1920, CV_8UC3).unwrap().to_mat().unwrap();
        let mut single = Mat::default();
        imgproc::cvt_color(
            &gray,
            &mut single,
            COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        assert!(matcher.observe(&single).is_err());
        gray.set_to(&core::Scalar::all(0.0), &core::no_array())
            .unwrap();
        assert!(matcher.observe(&gray).unwrap().prompt.is_none());
    }

    #[test]
    fn external_assets_use_the_same_prompt_templates() -> Result<(), CvError> {
        let templates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/Templates");
        let assets =
            crate::assets::AssetCatalog::load(templates.parent().unwrap(), "zh-CN").unwrap();
        let matcher = AutoPickPromptMatcher::from_assets(
            assets
                .template("ui.auto_pick.pick")
                .map_err(|e| CvError::InvalidImage(e.to_string()))?,
            assets
                .template("ui.auto_pick.l")
                .map_err(|e| CvError::InvalidImage(e.to_string()))?,
            assets
                .template("ui.auto_pick.settings")
                .map_err(|e| CvError::InvalidImage(e.to_string()))?,
            assets
                .template("ui.auto_pick.chat")
                .map_err(|e| CvError::InvalidImage(e.to_string()))?,
        )
        .unwrap();
        assert!(
            matcher
                .observe(&screen(1.0, true, false, None))?
                .prompt
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn observe_frame_matches_observe_for_bgr_and_bgra() -> Result<(), CvError> {
        let matcher = AutoPickPromptMatcher::new()?;
        let mat = screen(1.0, true, false, None);
        let expected = matcher.observe(&mat)?;
        let bgr_bytes = mat.data_bytes()?;
        assert_eq!(
            matcher.observe_frame(bgr_bytes, BASE_WIDTH as u32, BASE_HEIGHT as u32, true)?,
            expected
        );

        let mut bgra = Mat::default();
        imgproc::cvt_color(
            &mat,
            &mut bgra,
            imgproc::COLOR_BGR2BGRA,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        let bgra_bytes = bgra.data_bytes()?;
        assert_eq!(
            matcher.observe_frame(bgra_bytes, BASE_WIDTH as u32, BASE_HEIGHT as u32, false)?,
            expected
        );
        Ok(())
    }

    #[test]
    fn sobel_picking_fade_blocks_fading_prompt() -> Result<(), CvError> {
        let matcher = AutoPickPromptMatcher::new()?;
        let mut mat = screen(1.0, true, false, None);
        // 在文字区顶部 3px 画从左亮(240)到右暗(0)的渐变条，触发水平 Sobel 负梯度 (< -3)。
        for y in 500..503 {
            for x in 1225..1510 {
                let v = if x < 1265 { 240u8 } else { 0u8 };
                *mat.at_2d_mut::<opencv::core::Vec3b>(y, x)? = opencv::core::Vec3b::from([v, v, v]);
            }
        }
        let obs = matcher.observe(&mat)?;
        assert!(obs.blocked);
        assert!(obs.prompt.is_none());
        Ok(())
    }

    #[test]
    fn observe_frame_with_ocr_crop_extracts_tight_white_text_box() -> Result<(), CvError> {
        let matcher = AutoPickPromptMatcher::new()?;
        let mut mat = screen(1.0, true, false, None);
        // 在文字区左侧写入高亮度白字色块，验证紧凑裁剪宽度小于整条 285px。
        for y in 508..524 {
            for x in 1225..1290 {
                *mat.at_2d_mut::<opencv::core::Vec3b>(y, x)? =
                    opencv::core::Vec3b::from([255, 255, 255]);
            }
        }
        let bgr_bytes = mat.data_bytes()?;
        let (obs, fast_crop) = matcher.observe_frame_with_ocr_crop(
            bgr_bytes,
            BASE_WIDTH as u32,
            BASE_HEIGHT as u32,
            true,
        )?;
        assert!(obs.prompt.is_some());
        let crop = fast_crop.expect("ocr crop returned");
        let rec_bgr = crop.rec_only_bgr.expect("tight white text box extracted");
        assert!(rec_bgr.cols() > 5 && rec_bgr.cols() < 120);
        assert_eq!(rec_bgr.rows(), 32);
        Ok(())
    }

    #[test]
    fn scaled_templates_are_cached_across_frames_and_clones() -> Result<(), CvError> {
        let matcher = AutoPickPromptMatcher::new()?;

        // 1. 1080p (scale = 1.0) 零缩放
        let frame_1080 = screen(1.0, true, false, None);
        assert!(matcher.observe(&frame_1080)?.prompt.is_some());
        assert_eq!(matcher.scaled_cache.lock().unwrap().resize_count, 0);

        // 2. 720p (scale = 2/3) 首次匹配缩放 pick + l + chat + settings 共 4 次，后续帧与克隆实例全部命中缓存
        let frame_720 = screen(2.0 / 3.0, true, false, None);
        let first_obs = matcher.observe(&frame_720)?;
        assert!(first_obs.prompt.is_some());
        let after_first = matcher.scaled_cache.lock().unwrap().resize_count;
        assert_eq!(after_first, 4, "expected 4 template resizes on first 720p prompt match");

        for _ in 0..8 {
            let obs = matcher.observe(&frame_720)?;
            assert_eq!(obs, first_obs);
        }
        let cloned = matcher.clone();
        assert_eq!(cloned.observe(&frame_720)?, first_obs);
        assert!(cloned.has_raw_f_key(
            frame_720.data_bytes()?,
            frame_720.cols() as u32,
            frame_720.rows() as u32,
            true,
        )?);
        assert_eq!(
            matcher.scaled_cache.lock().unwrap().resize_count,
            after_first,
            "subsequent 720p calls and clones must hit cache with 0 extra resizes"
        );

        // 3. 1440p (scale = 4/3, INTER_CUBIC 上采样路径) 独立键缓存，且结果与全新未预热实例一致
        let frame_1440 = screen(4.0 / 3.0, true, false, None);
        let obs_1440 = matcher.observe(&frame_1440)?;
        assert!(obs_1440.prompt.is_some());
        let after_1440 = matcher.scaled_cache.lock().unwrap().resize_count;
        assert_eq!(after_1440, 8);
        assert_eq!(matcher.observe(&frame_1440)?, obs_1440);
        assert_eq!(matcher.scaled_cache.lock().unwrap().resize_count, after_1440);

        let fresh = AutoPickPromptMatcher::new()?;
        assert_eq!(fresh.observe(&frame_1440)?, obs_1440);

        // 4. 超过缓存上限 MAX_SCALED_CACHE_ENTRIES 时正确淘汰旧项、保持有界
        for i in 0..24 {
            let s = 0.50 + (i as f64) * 0.06;
            let _ = matcher.scaled_template(TemplateKind::Pick, &matcher.pick, s)?;
        }
        assert!(matcher.scaled_cache.lock().unwrap().entries.len() <= MAX_SCALED_CACHE_ENTRIES);
        Ok(())
    }

    #[test]
    fn scratch_reuse_preserves_consistency_across_mixed_resolutions_and_crops() -> Result<(), CvError> {
        let matcher = AutoPickPromptMatcher::new()?;
        for scale in [2.0 / 3.0, 1.0, 4.0 / 3.0, 1.0, 2.0 / 3.0] {
            let mut mat = screen(scale, true, false, None);
            let x0 = (1225.0 * scale).round() as i32;
            let x1 = (1290.0 * scale).round() as i32;
            let y0 = (508.0 * scale).round() as i32;
            let y1 = (524.0 * scale).round() as i32;
            for y in y0..y1 {
                for x in x0..x1 {
                    *mat.at_2d_mut::<opencv::core::Vec3b>(y, x)? =
                        opencv::core::Vec3b::from([255, 255, 255]);
                }
            }
            let bytes = mat.data_bytes()?;
            let (obs, crop) = matcher.observe_frame_with_ocr_crop(
                bytes,
                mat.cols() as u32,
                mat.rows() as u32,
                true,
            )?;
            assert!(obs.prompt.is_some(), "scale={scale}");
            let rec_bgr = crop
                .expect("ocr crop")
                .rec_only_bgr
                .expect("rec_only_bgr present");
            assert!(rec_bgr.cols() > 5 && rec_bgr.rows() > 5, "scale={scale}");
        }
        Ok(())
    }
}
