//! 文件系统与图像读写同步 API。

#[allow(unused_imports)]
use super::super::*;

impl CoreHostKernel {
    pub(super) fn dispatch_file_ops(
        &self,
        method: &str,
        name: &str,
        args: &[HostValue],
    ) -> Result<HostValue, HostError> {
        match name {
            "file.readTextSync" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                Ok(Value::String(text))
            }
            "file.writeTextSync" => {
                write_text(
                    self.resolve_path(&Self::arg_str(args, 0)?)?,
                    Self::arg_str(args, 1)?,
                )?;
                Ok(Value::Bool(true))
            }
            "file.readPathSync" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                if !path.is_dir() {
                    return Ok(Value::Array(Vec::new()));
                }
                let canonical_root = std::fs::canonicalize(&self.project_dir)
                    .unwrap_or_else(|_| self.project_dir.clone());
                let mut files: Vec<String> = Vec::new();
                let mut dirs: Vec<String> = Vec::new();
                for entry in std::fs::read_dir(&path).map_err(|e| HostError::Io(e.to_string()))? {
                    let entry = entry.map_err(|e| HostError::Io(e.to_string()))?;
                    let full = entry.path();
                    let relative = full
                        .strip_prefix(&canonical_root)
                        .or_else(|_| full.strip_prefix(&self.project_dir))
                        .map_err(|_| HostError::Io(format!("目录项越界: {}", full.display())))?;
                    // C# LimitedFile.ReadPathSync 用 Path.GetRelativePath（Windows 下反斜杠分隔）
                    // 且先文件后目录；脚本按反斜杠比较路径、split('\\') 取文件名，保持一致。
                    let text = relative.to_string_lossy().to_string();
                    if full.is_dir() {
                        dirs.push(text);
                    } else {
                        files.push(text);
                    }
                }
                files.sort();
                dirs.sort();
                files.extend(dirs);
                Ok(Value::Array(files.into_iter().map(Value::String).collect()))
            }
            "file.isFolder" | "file.isFile" | "file.isExists" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                let exists = path.exists();
                let matched = match name {
                    "file.isFolder" => exists && path.is_dir(),
                    "file.isFile" => exists && path.is_file(),
                    _ => exists,
                };
                Ok(Value::Bool(matched))
            }
            "file.createDirectory" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                std::fs::create_dir_all(&path).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.deletePathSync" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                }
                .map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.renamePathSync" => {
                let from = self.resolve_path(&Self::arg_str(args, 0)?)?;
                let to = self.resolve_path(&Self::arg_str(args, 1)?)?;
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| HostError::Io(e.to_string()))?;
                }
                std::fs::rename(from, to).map_err(|e| HostError::Io(e.to_string()))?;
                Ok(Value::Bool(true))
            }
            "file.readImageMatSync"
            | "file.readImageMatWithResizeSync"
            | "file.readImageWithResizeSync" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                // cv::imread 在 Windows 上按 ANSI 代码页解释路径，脚本 assets 里的中文
                // 文件名（如 拾取滚轮.png）会被读成乱码而找不到；C# 版用 File.OpenRead
                // 读字节再 Mat.FromStream 绕开，这里同样自己读字节后 imdecode。
                let bytes = std::fs::read(&path)
                    .map_err(|e| HostError::Io(format!("无法读取图片 {}: {e}", path.display())))?;
                let mut mat = imgcodecs::imdecode(
                    &opencv::core::Vector::<u8>::from_slice(&bytes),
                    imgcodecs::IMREAD_COLOR,
                )
                .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?;
                if mat.empty() {
                    return Err(HostError::Io(format!("无法读取图片: {}", path.display())));
                }
                if name != "file.readImageMatSync" {
                    let width = Self::arg_i64(args, 1)?.clamp(1, 16384) as i32;
                    let height = Self::arg_i64(args, 2)?.clamp(1, 16384) as i32;
                    let mut resized = Mat::default();
                    imgproc::resize(
                        &mat,
                        &mut resized,
                        Size::new(width, height),
                        0.0,
                        0.0,
                        imgproc::INTER_AREA,
                    )
                    .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?;
                    mat = resized;
                }
                Ok(self.alloc_mat("Mat", mat))
            }
            "file.writeImageSync" => {
                let path = self.resolve_path(&Self::arg_str(args, 0)?)?;
                let mat = self.clone_mat(Self::arg(args, 1)?)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| HostError::Io(e.to_string()))?;
                }
                // 与 readImageMatSync 对称：imwrite 同样按 ANSI 代码页解释路径，
                // 先编码到内存缓冲，再用 std::fs（走 CreateFileW，支持中文路径）写盘。
                let ext = path
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_else(|| ".png".to_string());
                let mut buf = opencv::core::Vector::<u8>::new();
                if !imgcodecs::imencode_def(&ext, &mat, &mut buf)
                    .map_err(|e| HostError::Runtime("Mat".into(), e.to_string()))?
                {
                    return Err(HostError::Runtime(
                        "Mat".into(),
                        format!("图片编码失败: {}", path.display()),
                    ));
                }
                std::fs::write(&path, buf.as_slice())
                    .map_err(|e| HostError::Io(format!("无法写入图片 {}: {e}", path.display())))?;
                Ok(Value::Bool(true))
            }
            _ => Err(HostError::Unimplemented(method.to_string())),
        }
    }
}
