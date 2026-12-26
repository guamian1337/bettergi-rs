//! 截屏、Mat 与 OpenCV 图像处理同步 API。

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
                    return Ok(self.alloc_mat("Mat", Mat::default()));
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
                    let mut sub = Mat::roi_mut(parent_mat, rect).map_err(cv_runtime)?;
                    sub.set_to(&scalar, &no_array()).map_err(cv_runtime)?;
                } else if let Some(ResourceEntry {
                    value: ResourceValue::Mat(mat),
                    ..
                }) = guard.get_mut(&target_id)
                {
                    mat.set_to(&scalar, &no_array()).map_err(cv_runtime)?;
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
                        if row < 0 || col < 0 || row >= rect.height || col >= rect.width {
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
                        (parent_mat, rect.y + row, rect.x + col)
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
                        let v = *mat.at_2d::<u8>(row, col).map_err(cv_runtime)?;
                        json!({ "Item0": v, "Item1": v, "Item2": v })
                    }
                    4 => {
                        let v = *mat
                            .at_2d::<opencv::core::Vec4b>(row, col)
                            .map_err(cv_runtime)?;
                        json!({ "Item0": v[0], "Item1": v[1], "Item2": v[2], "Item3": v[3] })
                    }
                    _ => {
                        let v = *mat
                            .at_2d::<opencv::core::Vec3b>(row, col)
                            .map_err(cv_runtime)?;
                        json!({ "Item0": v[0], "Item1": v[1], "Item2": v[2] })
                    }
                };
                Ok(pixel)
            }
            "cv2.cvtColor" => {
                let src = self.clone_mat(Self::arg(args, 0)?)?;
                let dst_id = Self::handle_id(Self::arg(args, 1)?)?;
                let code = Self::arg_i64(args, 2)? as i32;
                let mut dst = Mat::default();
                imgproc::cvt_color(&src, &mut dst, code, 0, opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT)
                    .map_err(cv_runtime)?;
                let (cols, rows) = (dst.cols(), dst.rows());
                let mut guard = self.handles.lock().unwrap();
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.inRange" => {
                let src = self.clone_mat(Self::arg(args, 0)?)?;
                let lower = parse_scalar(Self::arg(args, 1)?);
                let upper = parse_scalar(Self::arg(args, 2)?);
                let dst_id = Self::handle_id(Self::arg(args, 3)?)?;
                let mut dst = Mat::default();
                opencv::core::in_range(&src, &lower, &upper, &mut dst).map_err(cv_runtime)?;
                let (cols, rows) = (dst.cols(), dst.rows());
                let mut guard = self.handles.lock().unwrap();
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
                let kernel = imgproc::get_structuring_element(
                    shape,
                    Size::new(w.max(1), h.max(1)),
                    Point::new(-1, -1),
                )
                .map_err(cv_runtime)?;
                Ok(self.alloc_mat("Mat", kernel))
            }
            "cv2.morphologyEx" => {
                let src = self.clone_mat(Self::arg(args, 0)?)?;
                let dst_id = Self::handle_id(Self::arg(args, 1)?)?;
                let op = Self::arg_i64(args, 2)? as i32;
                let kernel = self.clone_mat(Self::arg(args, 3)?)?;
                let mut dst = Mat::default();
                imgproc::morphology_ex(
                    &src,
                    &mut dst,
                    op,
                    &kernel,
                    Point::new(-1, -1),
                    1,
                    BORDER_CONSTANT,
                    imgproc::morphology_default_border_value().map_err(cv_runtime)?,
                )
                .map_err(cv_runtime)?;
                let (cols, rows) = (dst.cols(), dst.rows());
                let mut guard = self.handles.lock().unwrap();
                if let Some(entry) = guard.get_mut(&dst_id) {
                    entry.value = ResourceValue::Mat(dst);
                }
                Ok(json!({ "cols": cols, "rows": rows }))
            }
            "cv2.findContours" => {
                let src = self.clone_mat(Self::arg(args, 0)?)?;
                let mode = args.get(1).and_then(Value::as_i64).unwrap_or(0) as i32;
                let method = args.get(2).and_then(Value::as_i64).unwrap_or(2) as i32;
                let mut contours = Vector::<Vector<Point>>::new();
                let mut hierarchy = Vector::<Vec4i>::new();
                imgproc::find_contours_with_hierarchy(
                    &src,
                    &mut contours,
                    &mut hierarchy,
                    mode,
                    method,
                    Point::new(0, 0),
                )
                .map_err(cv_runtime)?;
                let contours_json: Vec<Vec<[i32; 2]>> = contours
                    .iter()
                    .map(|c| c.iter().map(|p| [p.x, p.y]).collect())
                    .collect();
                let hierarchy_json: Vec<[i32; 4]> =
                    hierarchy.iter().map(|h| [h[0], h[1], h[2], h[3]]).collect();
                Ok(json!({
                    "contours": contours_json,
                    "hierarchy": hierarchy_json,
                }))
            }
            "recognitionObject.templateMatch"
            | "recognitionObject.ocr"
            | "recognitionObject.ocrMatch" => self.create_recognition(name, args),
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }
}
