use std::path::Path;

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
    pick: Mat,
    l: Mat,
    settings: Mat,
    chat: Mat,
}

impl AutoPickPromptMatcher {
    pub fn new() -> Result<Self, CvError> {
        Ok(Self {
            pick: decode_png(PICK_PNG)?,
            l: decode_png(L_PNG)?,
            settings: decode_png(SETTINGS_PNG)?,
            chat: decode_png(CHAT_PNG)?,
        })
    }

    pub fn from_assets(
        pick: impl AsRef<Path>,
        l: impl AsRef<Path>,
        settings: impl AsRef<Path>,
        chat: impl AsRef<Path>,
    ) -> Result<Self, CvError> {
        Ok(Self {
            pick: decode_file(pick.as_ref())?,
            l: decode_file(l.as_ref())?,
            settings: decode_file(settings.as_ref())?,
            chat: decode_file(chat.as_ref())?,
        })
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
        let pick_gray = roi_to_gray(&view, pick_roi, is_bgr24)?;
        Ok(match_scaled_template(&pick_gray, &self.pick, scale, pick_roi, MATCH_THRESHOLD)?.is_some())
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
        let pick_gray = roi_to_gray(frame, pick_local, is_bgr24)?;
        let Some(pick) = match_scaled_template_tiled(
            &pick_gray,
            &self.pick,
            scale,
            pick_roi,
            MATCH_THRESHOLD,
            64,
            160,
        )?
        else {
            return Ok((observation, None));
        };

        let l_roi = scaled_roi((BASE_WIDTH - 110, 550, 70, 100), scale, width, height);
        if let Some(roi) = l_roi
            && let Some(l_local) = full_to_local(roi, origin_x, origin_y, view_w, view_h)
        {
            let l_gray = roi_to_gray(frame, l_local, is_bgr24)?;
            if match_scaled_template(&l_gray, &self.l, scale, roi, MATCH_THRESHOLD)?.is_some() {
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
        let Some(icon_local) = full_to_local(icon_roi, origin_x, origin_y, view_w, view_h) else {
            observation.blocked = true;
            return Ok((observation, None));
        };
        let icon_gray = roi_to_gray(frame, icon_local, is_bgr24)?;
        for template in [&self.chat, &self.settings] {
            if match_scaled_template(&icon_gray, template, scale, icon_roi, MATCH_THRESHOLD)?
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
        let Some(text_local) = full_to_local(text_rect, origin_x, origin_y, view_w, view_h) else {
            observation.blocked = true;
            return Ok((observation, None));
        };
        let text_gray = roi_to_gray(frame, text_local, is_bgr24)?;
        if is_picking_fade(&text_gray)? {
            observation.blocked = true;
            return Ok((observation, None));
        }

        let fast_crop = if extract_ocr_crop {
            Some(extract_text_crop_bgr(
                frame, origin_x, origin_y, text_rect, &text_gray, is_bgr24,
            )?)
        } else {
            None
        };
        observation.prompt = Some(AutoPickPrompt {
            identity: prompt_identity(width, height, text_rect, &text_gray),
            text_roi: AutoPickTextRoi {
                x0: normalized_lower(text_rect.x, width),
                y0: normalized_lower(text_rect.y, height),
                x1: normalized_upper(text_rect.x + text_rect.width, width),
                y1: normalized_upper(text_rect.y + text_rect.height, height),
            },
        });
        Ok((observation, fast_crop))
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

thread_local! {
    static AUTO_PICK_MATCH_RES: std::cell::RefCell<Mat> = std::cell::RefCell::new(Mat::default());
}

fn match_scaled_template(
    image: &impl core::ToInputArray,
    template: &Mat,
    scale: f64,
    roi: Rect,
    threshold: f64,
) -> Result<Option<TemplateMatch>, CvError> {
    let scaled_storage: Mat;
    let template = if (scale - 1.0).abs() > 0.02 {
        let size = Size::new(
            (f64::from(template.cols()) * scale).round().max(4.0) as i32,
            (f64::from(template.rows()) * scale).round().max(4.0) as i32,
        );
        let interpolation = if scale < 1.0 { INTER_AREA } else { INTER_CUBIC };
        let mut resized = Mat::default();
        imgproc::resize(template, &mut resized, size, 0.0, 0.0, interpolation)?;
        scaled_storage = resized;
        &scaled_storage
    } else {
        template
    };
    if template.cols() > roi.width || template.rows() > roi.height {
        return Ok(None);
    }
    let (score, location) = AUTO_PICK_MATCH_RES.with(|cell| -> Result<(f64, Point), CvError> {
        let mut result = cell.borrow_mut();
        imgproc::match_template(
            image,
            template,
            &mut *result,
            TM_CCOEFF_NORMED,
            &core::no_array(),
        )?;
        let mut score = 0.0;
        let mut location = Point::default();
        core::min_max_loc(
            &*result,
            None,
            Some(&mut score),
            None,
            Some(&mut location),
            &core::no_array(),
        )?;
        Ok((score, location))
    })?;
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

/// Tiled variant of `match_scaled_template` keeping each OpenCV `matchTemplate` call inside
/// `max_tile_w x max_tile_h` so internal work buffers stay well below Windows Heap's 512 KB
/// `VirtualAlloc` threshold while finding the exact global peak above `threshold`.
#[allow(clippy::too_many_arguments)]
fn match_scaled_template_tiled(
    image: &Mat,
    template: &Mat,
    scale: f64,
    roi: Rect,
    threshold: f64,
    max_tile_w: i32,
    max_tile_h: i32,
) -> Result<Option<TemplateMatch>, CvError> {
    let scaled_storage: Mat;
    let template = if (scale - 1.0).abs() > 0.02 {
        let size = Size::new(
            (f64::from(template.cols()) * scale).round().max(4.0) as i32,
            (f64::from(template.rows()) * scale).round().max(4.0) as i32,
        );
        let interpolation = if scale < 1.0 { INTER_AREA } else { INTER_CUBIC };
        let mut resized = Mat::default();
        imgproc::resize(template, &mut resized, size, 0.0, 0.0, interpolation)?;
        scaled_storage = resized;
        &scaled_storage
    } else {
        template
    };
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
    AUTO_PICK_MATCH_RES.with(|cell| -> Result<(), CvError> {
        let mut result = cell.borrow_mut();
        let mut ty = 0;
        loop {
            let cur_h = (roi.height - ty).min(tile_h);
            let mut tx = 0;
            loop {
                let cur_w = (roi.width - tx).min(tile_w);
                let sub = Mat::roi(image, Rect::new(tx, ty, cur_w, cur_h))?;
                imgproc::match_template(
                    &sub,
                    template,
                    &mut *result,
                    TM_CCOEFF_NORMED,
                    &core::no_array(),
                )?;
                let mut score = 0.0;
                let mut location = Point::default();
                core::min_max_loc(
                    &*result,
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
        Ok(())
    })?;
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

fn roi_to_gray(frame: &Mat, roi: Rect, is_bgr24: bool) -> Result<Mat, CvError> {
    let sub = Mat::roi(frame, roi)?;
    let mut gray = Mat::default();
    let code = if is_bgr24 {
        COLOR_BGR2GRAY
    } else {
        COLOR_BGRA2GRAY
    };
    imgproc::cvt_color(
        &sub,
        &mut gray,
        code,
        0,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )?;
    Ok(gray)
}

/// 匹配 C# `AutoPickTrigger` 的“已在拾取中”渐变检测：文字区顶部 3 行水平 Sobel 均值 < -3 时跳过。
fn is_picking_fade(text_gray: &Mat) -> Result<bool, CvError> {
    if text_gray.cols() < 3 || text_gray.rows() <= 0 {
        return Ok(false);
    }
    let band = Mat::roi(
        text_gray,
        Rect::new(0, 0, text_gray.cols(), text_gray.rows().min(3)),
    )?;
    let mut sobel = Mat::default();
    imgproc::sobel(
        &band,
        &mut sobel,
        CV_32F,
        1,
        0,
        3,
        1.0,
        0.0,
        BORDER_DEFAULT,
    )?;
    let avg_grad = core::mean(&sobel, &core::no_array())?[0];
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
    text_gray: &Mat,
    is_bgr24: bool,
) -> Result<AutoPickFastOcrCrop, CvError> {
    let find_last_non_empty = |mask: &Mat| -> Result<i32, CvError> {
        let mut projection = Mat::default();
        core::reduce(mask, &mut projection, 0, REDUCE_SUM, CV_32S)?;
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

    let mut bin = Mat::default();
    imgproc::threshold(text_gray, &mut bin, 150.0, 255.0, THRESH_BINARY)?;
    let erode_kernel =
        imgproc::get_structuring_element(MORPH_RECT, Size::new(2, 2), Point::new(-1, -1))?;
    let dilate_kernel =
        imgproc::get_structuring_element(MORPH_RECT, Size::new(3, 3), Point::new(-1, -1))?;
    let mut eroded = Mat::default();
    imgproc::erode(
        &bin,
        &mut eroded,
        &erode_kernel,
        Point::new(-1, -1),
        1,
        BORDER_CONSTANT,
        Scalar::default(),
    )?;
    let mut dilated = Mat::default();
    imgproc::dilate(
        &eroded,
        &mut dilated,
        &dilate_kernel,
        Point::new(-1, -1),
        2,
        BORDER_CONSTANT,
        Scalar::default(),
    )?;

    let mut last_non_empty = find_last_non_empty(&dilated)?;
    if last_non_empty <= 5 {
        // 淡入首帧或细笔画白字：跳过腐蚀，改用 125 阈值 + 垂直 2px 连通要求过滤孤立噪点。
        let mut soft_bin = Mat::default();
        imgproc::threshold(text_gray, &mut soft_bin, 125.0, 255.0, THRESH_BINARY)?;
        let v_kernel =
            imgproc::get_structuring_element(MORPH_RECT, Size::new(1, 2), Point::new(-1, -1))?;
        let mut v_eroded = Mat::default();
        imgproc::erode(
            &soft_bin,
            &mut v_eroded,
            &v_kernel,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        let mut v_dilated = Mat::default();
        imgproc::dilate(
            &v_eroded,
            &mut v_dilated,
            &dilate_kernel,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        last_non_empty = find_last_non_empty(&v_dilated)?;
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
}
