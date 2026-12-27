//! 截屏、Mat 与图像处理同步 API。

#[allow(unused_imports)]
use super::super::*;

impl CoreHostKernel {
    pub(super) fn dispatch_cv_ops(
        &self,
        method: &str,
        name: &str,
        args: &[HostValue],
    ) -> Result<HostValue, HostError> {
        match name {
            "captureGameRegion" => {
                let mat = self.runtime()?.capture_mat(&self.cancel)?;
                Ok(self.alloc_mat("ImageRegion", mat))
            }
            "imageRegion.new" => {
                let mat = self.clone_mat(Self::arg(args, 0)?)?;
                let x = args.get(1).and_then(value_f64).unwrap_or(0.0).round() as i32;
                let y = args.get(2).and_then(value_f64).unwrap_or(0.0).round() as i32;
                Ok(self.alloc_mat_at("ImageRegion", mat, x, y))
            }
            "mat.new" => {
                if args.is_empty() {
                    return Ok(self.alloc_mat("Mat", CvImage::empty()));
                }
                let parent_id = Self::handle_id(Self::arg(args, 0)?)?;
                let rect = parse_roi(args, 1)?.ok_or_else(|| {
                    HostError::InvalidArgs("Mat.new".into(), "缺少有效 ROI 矩形".into())
                })?;
                let id = self.alloc_resource("Mat", ResourceValue::MatRoi { parent_id, rect });
                Ok(json!({
                    "$handle": id,
                    "$kind": "Mat",
                    "x": rect.x,
                    "y": rect.y,
                    "width": rect.width,
                    "height": rect.height,
                    "cols": rect.width,
                    "rows": rect.height,
                }))
            }
            "mat.setTo" => {
                let target_id = Self::handle_id(Self::arg(args, 0)?)?;
                let scalar = parse_scalar(Self::arg(args, 1)?);
                let mut guard = self.handles.lock().unwrap();
                let roi_info = match guard.get(&target_id).map(|e| &e.value) {
                    Some(ResourceValue::MatRoi { parent_id, rect }) => Some((*parent_id, *rect)),
                    Some(ResourceValue::Mat(_)) => None,
                    _ => {
                        return Err(HostError::Runtime(
                            "mat.setTo".into(),
                            "目标句柄不是有效的 Mat".into(),
                        ));
                    }
                };
                if let Some((parent_id, rect)) = roi_info {
                    let Some(ResourceEntry {
                        value: ResourceValue::Mat(parent_mat),
                        ..
                    }) = guard.get_mut(&parent_id)
                    else {
                        return Err(HostError::Runtime(
                            "mat.setTo".into(),
                            "父 Mat 句柄已释放".into(),
                        ));
                    };
                    parent_mat.fill_roi(rect, scalar).map_err(cv_runtime)?;
                } else if let Some(ResourceEntry {
                    value: ResourceValue::Mat(mat),
                    ..
                }) = guard.get_mut(&target_id)
                {
                    mat.set_to(scalar).map_err(cv_runtime)?;
                }
                Ok(Value::Null)
            }
            "mat.get" => {
                let target_id = Self::handle_id(Self::arg(args, 0)?)?;
                let row = Self::arg_i64(args, 1)? as i32;
                let col = Self::arg_i64(args, 2)? as i32;
                let guard = self.handles.lock().unwrap();
                let (mat, row, col) = match guard.get(&target_id).map(|e| &e.value) {
                    Some(ResourceValue::MatRoi { parent_id, rect }) => {
                        if row < 0 || col < 0 || row >= rect.height as i32 || col >= rect.width as i32 {
                            return Err(HostError::InvalidArgs(
                                "mat.get".into(),
                                format!(
                                    "像素坐标越界: row={row}, col={col}, size={}x{}",
                                    rect.width, rect.height
                                ),
                            ));
                        }
                        let Some(ResourceEntry {
                            value: ResourceValue::Mat(parent_mat),
                            ..
                        }) = guard.get(parent_id)
                        else {
                            return Err(HostError::Runtime(
                                "mat.get".into(),
                                "父 Mat 句柄已释放".into(),
                            ));
                        };
                        (parent_mat, rect.y as i32 + row, rect.x as i32 + col)
                    }
                    Some(ResourceValue::Mat(mat)) => (mat, row, col),
                    _ => {
                        return Err(HostError::Runtime(
                            "mat.get".into(),
                            "目标句柄不是有效的 Mat".into(),
                        ));
                    }
                };
                if row < 0 || col < 0 || row >= mat.rows() || col >= mat.cols() {
                    return Err(HostError::InvalidArgs(
                        "mat.get".into(),
                        format!(
                            "像素坐标越界: row={row}, col={col}, size={}x{}",
                            mat.cols(),
                            mat.rows()
                        ),
                    ));
                }
                let pixel = match mat.channels() {
                    1 => {
                        let v = mat.at_u8(row, col).map_err(cv_runtime)?;
                        json!({ "Item0": v, "Item1": v, "Item2": v })
                    }
                    4 => {
                        let v = mat.at_bgra(row, col).map_err(cv_runtime)?;
                        json!({ "Item0": v[0], "Item1": v[1], "Item2": v[2], "Item3": v[3] })
                    }
                    _ => {
                        let v = mat.at_bgr(row, col).map_err(cv_runtime)?;
                        json!({ "Item0": v[0], "Item1": v[1], "Item2": v[2] })
                    }
                };
                Ok(pixel)
            }
            "cv2.cvtColor" => {
                let src_arg = Self::arg(args, 0)?;
                let dst_id = Self::handle_id(Self::arg(args, 1)?)?;
                let code = Self::arg_i64(args, 2)? as i32;
                let mut guard = self.handles.lock().unwrap();
                let dst = Self::with_mat_or_roi_locked(&guard, src_arg, |src| {
                    src.cvt_color(code).map_err(cv_runtime)
                })?;
                let (cols, rows) = (dst.cols(), dst.rows());
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.inRange" => {
                let src_arg = Self::arg(args, 0)?;
                let lower = parse_scalar(Self::arg(args, 1)?);
                let upper = parse_scalar(Self::arg(args, 2)?);
                let dst_id = Self::handle_id(Self::arg(args, 3)?)?;
                let mut guard = self.handles.lock().unwrap();
                let dst = Self::with_mat_or_roi_locked(&guard, src_arg, |src| {
                    src.in_range(lower, upper).map_err(cv_runtime)
                })?;
                let (cols, rows) = (dst.cols(), dst.rows());
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.getStructuringElement" => {
                let shape = Self::arg_i64(args, 0)? as i32;
                let size_val = Self::arg(args, 1)?;
                let w = size_val
                    .get("width")
                    .or_else(|| size_val.get("Width"))
                    .and_then(value_f64)
                    .unwrap_or(3.0)
                    .round() as i32;
                let h = size_val
                    .get("height")
                    .or_else(|| size_val.get("Height"))
                    .and_then(value_f64)
                    .unwrap_or(3.0)
                    .round() as i32;
                let kernel = CvImage::get_structuring_element(shape, w.max(1), h.max(1))
                    .map_err(cv_runtime)?;
                Ok(self.alloc_mat("Mat", kernel))
            }
            "cv2.morphologyEx" => {
                let src_arg = Self::arg(args, 0)?;
                let dst_id = Self::handle_id(Self::arg(args, 1)?)?;
                let op = Self::arg_i64(args, 2)? as i32;
                let kernel_arg = Self::arg(args, 3)?;
                let mut guard = self.handles.lock().unwrap();
                let dst = Self::with_mat_or_roi_locked(&guard, src_arg, |src| {
                    Self::with_mat_or_roi_locked(&guard, kernel_arg, |kernel| {
                        src.morphology_ex_with_kernel(op, kernel)
                            .map_err(cv_runtime)
                    })
                })?;
                let (cols, rows) = (dst.cols(), dst.rows());
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.findContours" => {
                let src_arg = Self::arg(args, 0)?;
                // 默认值对齐 OpenCV RetrievalModes::RETR_EXTERNAL (0) 与 ContourApproximationModes::CHAIN_APPROX_SIMPLE (2)。
                let mode = args.get(1).and_then(Value::as_i64).unwrap_or(0) as i32;
                let method = args.get(2).and_then(Value::as_i64).unwrap_or(2) as i32;
                let guard = self.handles.lock().unwrap();
                let (contours, hierarchy) = Self::with_mat_or_roi_locked(&guard, src_arg, |src| {
                    src.find_contours_with_hierarchy(mode, method)
                        .map_err(cv_runtime)
                })?;
                Ok(json!({
                    "contours": contours,
                    "hierarchy": hierarchy,
                }))
            }
            "recognitionObject.templateMatch"
            | "recognitionObject.ocr"
            | "recognitionObject.ocrMatch" => self.create_recognition(name, args),
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }
}
