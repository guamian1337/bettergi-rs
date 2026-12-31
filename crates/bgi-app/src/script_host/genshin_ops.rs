#[allow(unused_imports)]
use super::*;

impl CoreHostKernel {
    pub(super) fn click_client(&self, x: i32, y: i32) -> Result<(), HostError> {
        let runtime = self.runtime()?;
        let metrics = *runtime.metrics.lock().unwrap();
        let (actual_w, actual_h) = bgi_input::window_client_size(runtime.hwnd)
            .ok_or_else(|| HostError::Runtime("input".into(), "无法读取游戏客户区尺寸".into()))?;
        let sx = actual_w as f64 / metrics.width.max(1) as f64;
        let sy = actual_h as f64 / metrics.height.max(1) as f64;
        let actual_x = (x as f64 * sx).round() as i32;
        let actual_y = (y as f64 * sy).round() as i32;
        let _pause = runtime.pauses.pause();
        if bgi_input::mouse_left_click_client_checked(runtime.hwnd, actual_x, actual_y) {
            Ok(())
        } else {
            Err(HostError::Runtime(
                "input".into(),
                "游戏窗口不在前台或点击发送失败".into(),
            ))
        }
    }

    pub(super) fn minimap(&self) -> Result<bgi_pathing::MinimapObservation, HostError> {
        self.minimap_on_map(None, None)
    }

    pub(super) fn minimap_on_map(
        &self,
        map_name: Option<&str>,
        match_method: Option<&str>,
    ) -> Result<bgi_pathing::MinimapObservation, HostError> {
        let runtime = self.runtime()?;
        let frame = runtime.capture_frame(&self.cancel)?;
        let guard = &runtime.cv_ocr;
        if let Some(name) = map_name.map(str::trim).filter(|s| !s.is_empty()) {
            guard.set_active_map(name);
        }
        if let Some(method) = match_method.map(str::trim).filter(|s| !s.is_empty()) {
            guard.set_minimap_match_method(Some(method.to_string()));
        }
        guard
            .locate_minimap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                None,
            )
            .map_err(|e| HostError::Runtime("minimap".into(), e))?
            .ok_or_else(|| HostError::Runtime("minimap".into(), "未能定位小地图坐标".into()))
    }

    pub(super) fn bigmap(&self) -> Result<(bgi_pathing::BigMapProjection, usize), HostError> {
        let runtime = self.runtime()?;
        let frame = runtime.capture_frame(&self.cancel)?;
        runtime
            .cv_ocr
            .locate_bigmap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map_err(|e| HostError::Runtime("bigmap".into(), e))?
            .ok_or_else(|| HostError::Runtime("bigmap".into(), "未能定位大地图坐标".into()))
    }

    pub(super) fn run_pathing(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        task_id: u64,
        name: String,
        task: PathingTaskFile,
    ) -> Result<HostValue, HostError> {
        let _lease = runtime
            .capturer
            .acquire_lease(crate::capture_service::LeaseDemand::pathing_task());
        let mut host = runtime.pathing_host(task_id, cancel);
        let result = PathExecutor::run(&mut host, &name, &task);
        bgi_input::release_all_keys();
        result.map_err(|e| HostError::Runtime("pathingScript".into(), e))?;
        Ok(Value::Null)
    }

    pub(super) fn click_white_confirm(
        runtime: &Arc<ScriptHostRuntime>,
        source: &CvImage,
        left: bool,
    ) -> Result<bool, HostError> {
        let width = source.cols().max(1);
        let height = source.rows().max(1);
        let roi = PixelRect::new(
            (if left { 0 } else { width * 3 / 4 }) as u32,
            (height / 4) as u32,
            (width / 4).max(1) as u32,
            (height - height / 4).max(1) as u32,
        );
        let button = runtime.find_template(
            source,
            "Templates/btn_white_confirm.png",
            Some(roi),
        )?;
        if button.exists {
            click_result(runtime, &button)?;
        }
        Ok(button.exists)
    }

    pub(super) fn switch_party(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        party_name: String,
    ) -> Result<bool, HostError> {
        let pattern = regex::Regex::new(&party_name)
            .map_err(|e| HostError::InvalidArgs("partyName".into(), e.to_string()))?;
        bgi_input::focus_window(runtime.hwnd);
        let mut opened_by_job = false;
        let mut source = runtime.capture_mat(&cancel)?;
        let choose_path = "Templates/party_btn_choose_view.png";
        let delete_path = "Templates/party_btn_delete.png";
        let mut scale = asset_scale(&source);
        let mut choose =
            runtime.find_template(&source, choose_path, Some(party_choose_roi(&source, scale)))?;
        if !choose.exists {
            Self::return_main_ui(runtime.clone(), cancel.clone())?;
            opened_by_job = true;
            for _ in 0..2 {
                bgi_input::key_tap(0x4C, 35); // L：队伍配置
                for _ in 0..7 {
                    job_sleep(&cancel, 600)?;
                    source = runtime.capture_mat(&cancel)?;
                    scale = asset_scale(&source);
                    choose = runtime.find_template(
                        &source,
                        choose_path,
                        Some(party_choose_roi(&source, scale)),
                    )?;
                    if choose.exists {
                        break;
                    }
                }
                if choose.exists {
                    break;
                }
            }
            if !choose.exists {
                return Ok(false);
            }
            job_sleep(&cancel, 500)?;
            source = runtime.capture_mat(&cancel)?;
            choose = runtime.find_template(
                &source,
                choose_path,
                Some(party_choose_roi(&source, scale)),
            )?;
        }

        let current_roi = rect_from_signed(
            (choose.x + choose.width) as i32,
            choose.y as i32,
            (350.0 * scale).max(1.0) as i32,
            choose.height.max(1.0) as i32,
        )?;
        let current = runtime
            .cv_ocr
            .ocr_script_mat(&source, Some(current_roi))
            .map_err(|e| HostError::Runtime("partyOcr".into(), e))?;
        let current_name = current
            .text
            .replace(['"', '\r'], "")
            .split('\n')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if pattern.is_match(&current_name) {
            if opened_by_job {
                bgi_input::key_tap(0x1B, 35);
                job_sleep(&cancel, 500)?;
                Self::return_main_ui(runtime, cancel)?;
            }
            return Ok(true);
        }

        let mut delete = RegionResult::empty();
        for _ in 0..4 {
            click_result(&runtime, &choose)?;
            job_sleep(&cancel, 500)?;
            source = runtime.capture_mat(&cancel)?;
            scale = asset_scale(&source);
            let h = (120.0 * scale).max(1.0) as i32;
            let y = (source.rows() - h).max(0);
            let roi = PixelRect::new(
                (source.cols() / 4).max(0) as u32,
                y as u32,
                (source.cols() / 2).max(1) as u32,
                h.min(source.rows() - y).max(1) as u32,
            );
            delete = runtime.find_template(&source, delete_path, Some(roi))?;
            if delete.exists {
                break;
            }
        }
        if !delete.exists {
            if opened_by_job {
                Self::return_main_ui(runtime, cancel)?;
            }
            return Ok(false);
        }

        click_logical(&runtime, 700.0, 125.0)?;
        job_sleep(&cancel, 50)?;
        bgi_input::mouse_left_down();
        job_sleep(&cancel, 450)?;
        bgi_input::mouse_left_up();
        job_sleep(&cancel, 100)?;

        for page in 0..16 {
            source = runtime.capture_mat(&cancel)?;
            let roi = PixelRect::new(
                0,
                (80.0 * scale).max(0.0) as u32,
                ((delete.x + delete.width) as i32).max(1) as u32,
                (delete.y - 80.0 * scale).max(1.0) as u32,
            );
            let ocr = runtime
                .cv_ocr
                .ocr_script_mat(&source, Some(roi))
                .map_err(|e| HostError::Runtime("partyOcr".into(), e))?;
            if let Some(found) = ocr
                .regions
                .iter()
                .find(|region| pattern.is_match(&region.text))
            {
                click_actual(
                    &runtime,
                    (found.x + found.width + 100.0 * scale as f32) as i32,
                    (found.y + found.height) as i32,
                )?;
                job_sleep(&cancel, 200)?;
                let confirm_source = runtime.capture_mat(&cancel)?;
                Self::click_white_confirm(&runtime, &confirm_source, true)?;
                for _ in 0..10 {
                    job_sleep(&cancel, 1000)?;
                    let current = runtime.capture_mat(&cancel)?;
                    let current_delete = runtime.find_template(&current, delete_path, None)?;
                    if !current_delete.exists {
                        let second = runtime.capture_mat(&cancel)?;
                        Self::click_white_confirm(&runtime, &second, false)?;
                        job_sleep(&cancel, 500)?;
                        runtime.cv_ocr.clear_team_cache();
                        if opened_by_job {
                            Self::return_main_ui(runtime, cancel)?;
                        }
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            let Some(lowest) = ocr
                .regions
                .iter()
                .filter(|region| region.x > 35.0 * scale as f32 && region.x < 100.0 * scale as f32)
                .max_by(|a, b| a.y.total_cmp(&b.y))
            else {
                break;
            };
            if lowest.y < 777.0 * scale as f32 && page > 0 {
                break;
            }
            if page == 0 {
                click_logical(&runtime, 600.0, 200.0)?;
                job_sleep(&cancel, 300)?;
            }
            click_actual(
                &runtime,
                (roi.x + roi.width / 2) as i32,
                (lowest.y + lowest.height) as i32,
            )?;
            job_sleep(&cancel, 400)?;
        }
        Self::return_main_ui(runtime, cancel)?;
        Ok(false)
    }

    pub(super) fn wait_main_ui(
        runtime: &Arc<ScriptHostRuntime>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<bool, HostError> {
        for _ in 0..120 {
            let source = runtime.capture_mat(cancel)?;
            let roi = PixelRect::new(
                0,
                0,
                (source.cols() / 4).max(1) as u32,
                (source.rows() / 4).max(1) as u32,
            );
            let paimon = runtime.find_template(
                &source,
                "Templates/paimon_menu.png",
                Some(roi),
            )?;
            if paimon.exists {
                return Ok(true);
            }
            job_sleep(cancel, 1000)?;
        }
        Ok(false)
    }

    pub(super) fn relogin(runtime: Arc<ScriptHostRuntime>, cancel: Arc<AtomicBool>) -> Result<(), HostError> {
        const MENU: &str = "Templates/menu_bag.png";
        const CONFIRM: &str = "Templates/confirm.png";
        const ENTER: &str = "Templates/exit_welcome.png";
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..10 {
            bgi_input::key_tap(0x1B, 35);
            job_sleep(&cancel, 1200)?;
            let source = runtime.capture_mat(&cancel)?;
            let menu = runtime.find_template(
                &source,
                MENU,
                Some(PixelRect::new(
                    0,
                    0,
                    (source.cols() / 2).max(1) as u32,
                    source.rows().max(1) as u32,
                )),
            )?;
            if menu.exists {
                break;
            }
        }
        for _ in 0..5 {
            click_logical(&runtime, 50.0, 1030.0)?;
            job_sleep(&cancel, 800)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, CONFIRM, None)?.exists {
                break;
            }
        }
        for _ in 0..5 {
            let source = runtime.capture_mat(&cancel)?;
            let confirm = runtime.find_template(&source, CONFIRM, None)?;
            if !confirm.exists {
                break;
            }
            click_result(&runtime, &confirm)?;
            job_sleep(&cancel, 1000)?;
        }
        job_sleep(&cancel, 1000)?;

        let mut entered = false;
        for _ in 0..120 {
            let source = runtime.capture_mat(&cancel)?;
            let enter = runtime.find_template(
                &source,
                ENTER,
                Some(PixelRect::new(
                    0,
                    (source.rows() / 2).max(0) as u32,
                    source.cols().max(1) as u32,
                    (source.rows() / 2).max(1) as u32,
                )),
            )?;
            if enter.exists {
                entered = true;
                break;
            }
            job_sleep(&cancel, 1000)?;
        }
        if !entered {
            return Err(HostError::Runtime(
                "genshin.relogin".into(),
                "未检测到进入游戏界面".into(),
            ));
        }
        let mut closed = false;
        for _ in 0..120 {
            click_logical(&runtime, 955.0, 666.0)?;
            job_sleep(&cancel, 1000)?;
            let source = runtime.capture_mat(&cancel)?;
            if !runtime.find_template(&source, ENTER, None)?.exists {
                closed = true;
                break;
            }
        }
        if !closed {
            return Err(HostError::Runtime(
                "genshin.relogin".into(),
                "进入游戏按钮未消失，可能未点击成功".into(),
            ));
        }
        let _ = Self::wait_main_ui(&runtime, &cancel)?;
        job_sleep(&cancel, 500)
    }

    pub(super) fn click_black_confirm(
        runtime: &Arc<ScriptHostRuntime>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<bool, HostError> {
        for _ in 0..5 {
            let source = runtime.capture_mat(cancel)?;
            let button = runtime.find_template(
                &source,
                "Templates/btn_black_confirm.png",
                None,
            )?;
            if !button.exists {
                return Ok(true);
            }
            click_result(runtime, &button)?;
            job_sleep(cancel, 1000)?;
        }
        Ok(false)
    }

    pub(super) fn wonderland_cycle(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        const CLOSE: &str = "Templates/wonderland_close.png";
        const BACK: &str = "Templates/btn_back_teyvat.png";
        const BLACK: &str = "Templates/btn_black_confirm.png";
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..10 {
            bgi_input::key_tap(0x75, 35); // F6
            job_sleep(&cancel, 1000)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, CLOSE, None)?.exists {
                break;
            }
        }
        for _ in 0..5 {
            click_logical(&runtime, 680.0, 310.0)?;
            job_sleep(&cancel, 800)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, BLACK, None)?.exists {
                break;
            }
        }
        let _ = Self::click_black_confirm(&runtime, &cancel)?;
        job_sleep(&cancel, 1000)?;
        let _ = Self::wait_main_ui(&runtime, &cancel)?;
        job_sleep(&cancel, 500)?;

        for _ in 0..20 {
            bgi_input::key_tap(0x1B, 35);
            job_sleep(&cancel, 800)?;
            let source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&source, BACK, None)?.exists {
                break;
            }
        }
        for _ in 0..5 {
            let source = runtime.capture_mat(&cancel)?;
            let back = runtime.find_template(&source, BACK, None)?;
            if back.exists {
                click_result(&runtime, &back)?;
            }
            job_sleep(&cancel, 800)?;
            let confirm_source = runtime.capture_mat(&cancel)?;
            if runtime.find_template(&confirm_source, BLACK, None)?.exists {
                break;
            }
        }
        let _ = Self::click_black_confirm(&runtime, &cancel)?;
        job_sleep(&cancel, 1000)?;
        let _ = Self::wait_main_ui(&runtime, &cancel)?;
        job_sleep(&cancel, 500)
    }

    pub(crate) fn tp_to_statue(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        let frame = runtime.capture_frame(&cancel)?;
        let position = {
            let guard = &runtime.cv_ocr;
            // tp.json 中的七天神像仅在 Teyvat 坐标系下，显式切回以防上一条子地图路线留在 TheChasm 等。
            guard.set_active_map("Teyvat");
            guard
                .locate_minimap_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                    None,
                )
                .map_err(|e| HostError::Runtime("minimap".into(), e))?
                .ok_or_else(|| HostError::Runtime("minimap".into(), "无法确定当前位置".into()))?
        };
        let path = runtime.resolve_asset("GameTask/AutoTrackPath/Assets/tp.json");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
        let file: TpFile = serde_json::from_str(&text)
            .map_err(|e| HostError::Runtime("tp.json".into(), e.to_string()))?;
        let (x, y) = file
            .data
            .iter()
            .filter(|scene| scene.map_name == "Teyvat")
            .flat_map(|scene| &scene.points)
            .filter(|point| point.point_type == "Goddess")
            .filter_map(TpPoint::xy)
            .min_by(|(ax, ay), (bx, by)| {
                let ad =
                    (ax - position.game_x as f64).powi(2) + (ay - position.game_y as f64).powi(2);
                let bd =
                    (bx - position.game_x as f64).powi(2) + (by - position.game_y as f64).powi(2);
                ad.total_cmp(&bd)
            })
            .ok_or_else(|| HostError::Runtime("tp.json".into(), "未找到七天神像".into()))?;
        let mut host = runtime.pathing_host(0, cancel.clone());
        let result = TpTask::teleport(&mut host, x, y);
        bgi_input::release_all_keys();
        result.map_err(|e| HostError::Runtime("genshin.tpToStatueOfTheSeven".into(), e))?;
        job_sleep(&cancel, 5000)
    }

    pub(super) fn return_main_ui(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        // 对齐 C# ReturnMainUiTask：主界面判定 = 彩色 paimon_menu 模板 @ 左上 1/4（阈值 0.8）。
        // 背包等系统页打开时左上角派蒙按钮消失 → 判非主界面 → 按 ESC 关闭。
        // 旧实现复用 classify_ui_step 的灰度判定会在背包页误命中而不按 ESC，
        // 导致脚本随后 keyPress("B") 反而把背包关掉。
        const PAIMON: &str = "Templates/paimon_menu.png";
        const EXIT_DOOR: &str = "Templates/btn_exit_door.png";
        let paimon_ready = runtime.template(PAIMON).is_ok();
        let door = runtime.template(EXIT_DOOR).ok();
        if paimon_ready {
            let is_in_main_ui = |source: &CvImage| -> Result<bool, HostError> {
                let roi = PixelRect::new(
                    0,
                    0,
                    (source.cols() / 4).max(1) as u32,
                    (source.rows() / 4).max(1) as u32,
                );
                let result = runtime.find_template(source, PAIMON, Some(roi))?;
                Ok(result.exists)
            };

            let frame = runtime.capture_mat(&cancel)?;
            if is_in_main_ui(&frame)? {
                return Ok(());
            }
            for _ in 0..8 {
                if cancel.load(Ordering::Acquire) {
                    return Err(HostError::Cancelled);
                }
                bgi_input::key_tap(0x1B, 35);
                job_sleep(&cancel, 900)?;
                let frame = runtime.capture_mat(&cancel)?;
                if is_in_main_ui(&frame)? {
                    return Ok(());
                }
                // 秘境 ESC 菜单里的红色“退出秘境”门按钮：命中则点击并等传送
                if let Some(door_mat) = &door {
                    let door_result =
                        template_find_one(&frame, door_mat, None, &json!({"threshold": 0.8}))?;
                    if door_result.exists {
                        let _pause = runtime.pauses.pause();
                        bgi_input::mouse_left_click_client(
                            runtime.hwnd,
                            (door_result.x + door_result.width / 2.0) as i32,
                            (door_result.y + door_result.height / 2.0) as i32,
                        );
                        drop(_pause);
                        job_sleep(&cancel, 5000)?;
                        let frame = runtime.capture_mat(&cancel)?;
                        if is_in_main_ui(&frame)? {
                            return Ok(());
                        }
                    }
                }
            }
            // 兜底：RETURN → 500ms → ESC（对齐 C# 未知页面处理，静默结束不抛错）
            bgi_input::key_tap(0x0D, 35);
            job_sleep(&cancel, 500)?;
            bgi_input::key_tap(0x1B, 35);
            return Ok(());
        }
        Self::return_main_ui_legacy(runtime, cancel)
    }

    /// 旧实现：依赖 classify_ui_step 的灰度 UI 分类（C# 模板资产缺失时的兜底）。
    pub(super) fn return_main_ui_legacy(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), HostError> {
        for attempt in 0..8 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let frame = runtime.capture_frame(&cancel)?;
            let category = runtime.cv_ocr.classify_ui_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            );
            if category == UiCategory::Gameplay {
                return Ok(());
            }
            if attempt > 0 {
                bgi_input::key_tap(0x1B, 35);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(HostError::Runtime(
            "genshin.returnMainUi".into(),
            "连续返回后仍未识别到游戏主界面".into(),
        ))
    }

    pub(super) fn read_uid(runtime: Arc<ScriptHostRuntime>, cancel: Arc<AtomicBool>) -> Result<u64, HostError> {
        let frame = runtime.capture_frame(&cancel)?;
        let format = if frame.format.is_bgr24() {
            ImageFormat::Bgr24
        } else {
            ImageFormat::Bgra32
        };
        let view = ImageView::from_tight(frame.data.as_slice(), frame.width, frame.height, format)
            .map_err(|e| HostError::Runtime("genshin.uid".into(), e.to_string()))?;
        let w = frame.width as i32;
        let h = frame.height as i32;
        if w <= 0 || h <= 0 {
            return Err(HostError::Runtime(
                "genshin.uid".into(),
                "捕获帧尺寸为空".into(),
            ));
        }
        let roi_x = ((w as f64) * 0.84).round() as i32;
        let roi_y = ((h as f64) * 0.94).round() as i32;
        let x = roi_x.clamp(0, w - 1) as u32;
        let y = roi_y.clamp(0, h - 1) as u32;
        let roi = PixelRect::new(x, y, (w as u32 - x).max(1), (h as u32 - y).max(1));
        // 先在字节视图上切出右下角 UID 区域，避免为单行 OCR 拷贝或转换整帧。
        let roi_view = view
            .subview(roi)
            .map_err(|e| HostError::Runtime("genshin.uid".into(), e.to_string()))?;
        let roi_raw = CvImage::from_view(roi_view)
            .map_err(|e| HostError::Runtime("genshin.uid".into(), e.to_string()))?;
        let roi_bgr = if frame.format.is_bgr24() {
            roi_raw
        } else {
            roi_raw
                .cvt_color(color_code::BGRA2BGR)
                .map_err(|e| HostError::Runtime("genshin.uid".into(), e.to_string()))?
        };
        let ocr = runtime
            .cv_ocr
            .ocr_script_mat(&roi_bgr, None)
            .map_err(|e| HostError::Runtime("genshin.uid".into(), e))?;
        let mut best_digits = String::new();
        let mut cur = String::new();
        for ch in ocr.text.chars() {
            if ch.is_ascii_digit() {
                cur.push(ch);
            } else {
                if cur.len() > best_digits.len() {
                    best_digits = std::mem::take(&mut cur);
                }
                cur.clear();
            }
        }
        if cur.len() > best_digits.len() {
            best_digits = cur;
        }
        if best_digits.len() >= 8
            && let Ok(uid) = best_digits.parse::<u64>()
        {
            return Ok(uid);
        }
        Ok(0)
    }

    pub(super) fn set_big_map_zoom_level(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        target_level: f64,
    ) -> Result<(), HostError> {
        let target = target_level.clamp(1.0, 6.0);
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..8 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let frame = runtime.capture_frame(&cancel)?;
            let proj = runtime
                .cv_ocr
                .locate_bigmap_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                )
                .map_err(|e| HostError::Runtime("genshin.setBigMapZoomLevel".into(), e))?;
            let Some((projection, _)) = proj else {
                return Err(HostError::Runtime(
                    "genshin.setBigMapZoomLevel".into(),
                    "当前未处于大地图或无法定位大地图".into(),
                ));
            };
            let current = bgi_pathing::planner::estimate_bigmap_zoom_level(&projection) as f64;
            let diff = target - current;
            if diff.abs() <= 0.25 {
                return Ok(());
            }
            // zoomLevel 越大地图越小（滚轮向下 -1 缩小，向上 +1 放大）
            let notch = if diff > 0.0 { -1 } else { 1 };
            let _ = bgi_input::mouse_wheel_notch_checked(
                runtime.hwnd,
                (frame.width / 2) as i32,
                (frame.height / 2) as i32,
                (frame.width, frame.height),
                notch,
            );
            job_sleep(&cancel, 140)?;
        }
        Ok(())
    }

    pub(super) fn click_map_point(
        runtime: Arc<ScriptHostRuntime>,
        cancel: Arc<AtomicBool>,
        target_x: f64,
        target_y: f64,
    ) -> Result<(), HostError> {
        bgi_input::focus_window(runtime.hwnd);
        for _ in 0..12 {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let frame = runtime.capture_frame(&cancel)?;
            let proj = runtime
                .cv_ocr
                .locate_bigmap_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                )
                .map_err(|e| HostError::Runtime("genshin.clickMapPoint".into(), e))?;
            let Some((p, _)) = proj else {
                return Err(HostError::Runtime(
                    "genshin.clickMapPoint".into(),
                    "当前未处于大地图或无法定位大地图".into(),
                ));
            };
            let w = frame.width as f64;
            let h = frame.height as f64;
            let sx = ((p.game_tl_x as f64 - target_x)
                / (p.game_tl_x as f64 - p.game_br_x as f64))
                * w;
            let sy = ((p.game_tl_y as f64 - target_y)
                / (p.game_tl_y as f64 - p.game_br_y as f64))
                * h;
            if sx >= 120.0 && sx <= w - 120.0 && sy >= 80.0 && sy <= h - 80.0 {
                bgi_input::mouse_left_click_client_checked(
                    runtime.hwnd,
                    sx.round() as i32,
                    sy.round() as i32,
                );
                return Ok(());
            }
            let cx = (w * 0.5).round() as i32;
            let cy = (h * 0.5).round() as i32;
            let dx = (w * 0.5 - sx).clamp(-w * 0.35, w * 0.35).round() as i32;
            let dy = (h * 0.5 - sy).clamp(-h * 0.35, h * 0.35).round() as i32;
            bgi_input::mouse_drag_client(runtime.hwnd, cx, cy, cx + dx, cy + dy);
            job_sleep(&cancel, 160)?;
        }
        Err(HostError::Runtime(
            "genshin.clickMapPoint".into(),
            format!("拖拽多次仍未将 ({target_x:.1}, {target_y:.1}) 移入大地图可视区"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn genshin_ops_templates_exist_in_assets_dir() {
        let assets_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let required = [
            "Templates/btn_white_confirm.png",
            "Templates/party_btn_choose_view.png",
            "Templates/party_btn_delete.png",
            "Templates/paimon_menu.png",
            "Templates/menu_bag.png",
            "Templates/confirm.png",
            "Templates/exit_welcome.png",
            "Templates/btn_black_confirm.png",
            "Templates/wonderland_close.png",
            "Templates/btn_back_teyvat.png",
            "Templates/btn_exit_door.png",
        ];
        let missing: Vec<&str> = required
            .iter()
            .copied()
            .filter(|rel| !assets_dir.join(rel).is_file())
            .collect();
        assert!(
            missing.is_empty(),
            "script_host/genshin_ops 缺失模板文件: {missing:?} (assets_dir={})",
            assets_dir.display()
        );
    }
}
