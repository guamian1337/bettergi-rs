#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Copy)]
struct QueuedEntry {
    group_idx: usize,
    project_idx: usize,
}

#[derive(Debug)]
pub struct GroupRunner {
    store: GroupStore,
    groups: Vec<ScriptGroup>,
    /// 当前组名。
    group_name: String,
    /// 展开后的待执行队列（支持父子嵌套）。
    queue: Vec<QueuedEntry>,
    /// queue 游标。
    cursor: usize,
    /// 当前项目已完成的轮次（RunNum）。
    current_run: i32,
    /// 当前项目路径（用于写执行记录）。
    current_folder: String,
    current_project_name: String,
    current_type: String,
    /// 核心注入的路径根目录（`CoreConfig.pathing_dir`）。
    pathing_root: Option<String>,
}

impl GroupRunner {
    pub fn new(user_dir: &Path) -> Self {
        let store = GroupStore::new(user_dir);
        let groups = store.load_all().unwrap_or_default();
        Self {
            store,
            groups,
            group_name: String::new(),
            queue: Vec::new(),
            cursor: 0,
            current_run: 0,
            current_folder: String::new(),
            current_project_name: String::new(),
            current_type: String::new(),
            pathing_root: None,
        }
    }

    pub fn summaries(&self) -> Vec<bgi_control::ScriptGroupSummary> {
        group_summaries(&self.groups)
    }

    pub fn is_running(&self) -> bool {
        !self.queue.is_empty() && self.cursor < self.queue.len()
    }

    pub fn current_group_name(&self) -> &str {
        &self.group_name
    }

    pub fn reload(&mut self) -> Result<(), String> {
        self.groups = self.store.load_all()?;
        Ok(())
    }

    /// 新建空组。若同名组已存在则拒绝。
    pub fn create_group(&mut self, name: &str) -> Result<(), String> {
        self.create_group_with_template(name, "")
    }

    /// 按预设模板新建组（"" = 空白清单，"one_dragon" = 每日一条龙默认日常步骤）。
    pub fn create_group_with_template(&mut self, name: &str, template: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("组名不能为空".into());
        }
        validate_group_name(name)?;
        if self.groups.iter().any(|g| g.name == name) {
            return Err(format!("配置组「{name}」已存在"));
        }
        let next_index = self.groups.iter().map(|g| g.index).max().unwrap_or(0) + 1;
        let group = if template.eq_ignore_ascii_case("one_dragon") {
            let mut cfg = bgi_control::OneDragonConfig::default();
            cfg.profile_name = name.to_string();
            one_dragon_to_script_group(&cfg, next_index)
        } else {
            ScriptGroup {
                index: next_index,
                name: name.to_string(),
                ..Default::default()
            }
        };
        self.store.save(&group)?;
        self.groups.push(group);
        self.groups.sort_by_key(|g| g.index);
        Ok(())
    }

    /// 删除组及其 JSON 文件。正在运行的组不能删除。
    pub fn delete_group(&mut self, name: &str) -> Result<(), String> {
        if self.is_running() && self.group_name == name {
            return Err("无法删除正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == name)
            .ok_or_else(|| format!("找不到配置组「{name}」"))?;
        self.store.remove_group(name)?;
        self.groups.remove(pos);
        Ok(())
    }

    /// 统一校验并归一化项目字段（供 `add_project` 与 `batch_add_projects` 复用）。
    fn validate_and_normalize_project(
        &self,
        group_name: &str,
        project_type_raw: &str,
        folder_name_raw: &str,
        name_raw: &str,
    ) -> Result<(ProjectType, String, String), String> {
        let name = name_raw.trim();
        if name.is_empty() {
            return Err("项目名不能为空".into());
        }
        let project_type = parse_project_type(project_type_raw)?;
        let folder_name = match &project_type {
            ProjectType::ScriptGroup => {
                if name == group_name {
                    return Err("配置组不能将自身添加为子配置组".into());
                }
                if !self.groups.iter().any(|g| g.name == name) {
                    return Err(format!("找不到要引用的子配置组「{name}」"));
                }
                folder_name_raw.trim().to_string()
            }
            ProjectType::Javascript => {
                let folder = folder_name_raw.trim();
                if folder.is_empty()
                    || folder == "."
                    || folder.contains(['/', '\\', ':', '\0'])
                    || folder.contains("..")
                {
                    return Err(format!("非法 JS 脚本目录名: {folder_name_raw}"));
                }
                folder.to_string()
            }
            ProjectType::KeyMouse => {
                // 与 js_catalog::safe_key_mouse_name 保持一致的安全性校验（后者为模块私有函数）。
                if name.contains(['/', '\\', ':', '\0']) || name.contains("..") || name == "." {
                    return Err(format!("非法键鼠脚本文件名: {name_raw}"));
                }
                folder_name_raw.trim().to_string()
            }
            ProjectType::Builtin => {
                let folder = folder_name_raw.trim();
                if bgi_control::OneDragonStepKind::from_builtin_key(folder).is_none() {
                    return Err(format!("未知的内置日常任务: {folder}"));
                }
                folder.to_string()
            }
            ProjectType::Pathing => {
                let normalized = normalize_pathing_folder_name(
                    folder_name_raw,
                    Path::new(self.pathing_root.as_deref().unwrap_or("")),
                );
                if !normalized.is_empty() {
                    let (scheme, segs) = split_path_scheme_and_segments(&normalized);
                    if scheme != PathScheme::Relative
                        || segs.iter().any(|s| s == "..")
                        || normalized.contains(':')
                        || normalized.contains('\0')
                    {
                        return Err(format!("非法或越界的路径目录: {folder_name_raw}"));
                    }
                }
                let (name_scheme, name_segs) = split_path_scheme_and_segments(name);
                if name_scheme != PathScheme::Relative
                    || name_segs.iter().any(|s| s == "..")
                    || name.contains(':')
                    || name.contains('\0')
                {
                    return Err(format!("非法或越界的路径文件名: {name_raw}"));
                }
                normalized
            }
            ProjectType::Shell => folder_name_raw.trim().to_string(),
            ProjectType::Unknown(other) => {
                return Err(format!("不支持的项目类型「{other}」"));
            }
        };
        Ok((project_type, folder_name, name.to_string()))
    }

    /// 往组里新增项目。项目类型按 C# 类型解析并统一校验。
    pub fn add_project(
        &mut self,
        group_name: &str,
        project_type: &str,
        folder_name: &str,
        name: &str,
    ) -> Result<(), String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        let (project_type, folder_name, name) =
            self.validate_and_normalize_project(group_name, project_type, folder_name, name)?;
        let next_index = self.groups[pos]
            .projects
            .iter()
            .map(|p| p.index)
            .max()
            .unwrap_or(0)
            + 1;
        self.groups[pos].projects.push(ScriptGroupProject {
            index: next_index,
            name,
            folder_name,
            project_type,
            ..Default::default()
        });
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 按索引删除项目。
    pub fn remove_project(&mut self, group_name: &str, index: i32) -> Result<(), String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        let project_pos = self.groups[pos]
            .projects
            .iter()
            .position(|p| p.index == index)
            .ok_or_else(|| format!("找不到项目序号 {index}"))?;
        self.groups[pos].projects.remove(project_pos);
        for (i, project) in self.groups[pos].projects.iter_mut().enumerate() {
            project.index = (i + 1) as i32;
        }
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 重命名配置组（保存新 JSON 并移除旧 JSON）。
    pub fn rename_group(&mut self, old_name: &str, new_name: &str) -> Result<(), String> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("新配置组名不能为空".into());
        }
        validate_group_name(new_name)?;
        if self.is_running() && self.group_name == old_name {
            return Err("无法重命名正在运行的配置组".into());
        }
        if old_name == new_name {
            return Ok(());
        }
        if self.groups.iter().any(|g| g.name == new_name) {
            return Err(format!("配置组「{new_name}」已存在"));
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == old_name)
            .ok_or_else(|| format!("找不到配置组「{old_name}」"))?;
        let mut renamed = self.groups[pos].clone();
        renamed.name = new_name.to_string();
        self.store.save(&renamed)?;
        self.store.remove_group(old_name)?;
        self.groups[pos] = renamed;
        Ok(())
    }

    /// 复制现有配置组为新组。
    pub fn duplicate_group(&mut self, source_name: &str, new_name: &str) -> Result<(), String> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("新配置组名不能为空".into());
        }
        validate_group_name(new_name)?;
        if self.groups.iter().any(|g| g.name == new_name) {
            return Err(format!("配置组「{new_name}」已存在"));
        }
        let src = self
            .groups
            .iter()
            .find(|g| g.name == source_name)
            .ok_or_else(|| format!("找不到配置组「{source_name}」"))?
            .clone();
        let next_index = self.groups.iter().map(|g| g.index).max().unwrap_or(0) + 1;
        let cloned = ScriptGroup {
            index: next_index,
            name: new_name.to_string(),
            config: src.config,
            projects: src.projects,
            notify_on_complete: src.notify_on_complete,
            task_overrides: src.task_overrides,
            ..Default::default()
        };
        self.store.save(&cloned)?;
        self.groups.push(cloned);
        self.groups.sort_by_key(|g| g.index);
        Ok(())
    }

    /// 批量往配置组追加项目。
    pub fn batch_add_projects(
        &mut self,
        group_name: &str,
        items: &[bgi_control::BatchScriptGroupProject],
    ) -> Result<usize, String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        if items.is_empty() {
            return Ok(0);
        }
        let mut parsed_items = Vec::with_capacity(items.len());
        for item in items {
            let (project_type, folder_name, name) = self.validate_and_normalize_project(
                group_name,
                &item.project_type,
                &item.folder_name,
                &item.name,
            )?;
            parsed_items.push((
                project_type,
                folder_name,
                name,
                item.js_script_settings.clone(),
            ));
        }
        let mut next_index = self.groups[pos]
            .projects
            .iter()
            .map(|p| p.index)
            .max()
            .unwrap_or(0)
            + 1;
        for (project_type, folder_name, name, js_script_settings_object) in parsed_items {
            self.groups[pos].projects.push(ScriptGroupProject {
                index: next_index,
                name,
                folder_name,
                project_type,
                js_script_settings_object,
                ..Default::default()
            });
            next_index += 1;
        }
        self.store.save(&self.groups[pos])?;
        Ok(items.len())
    }

    /// 切换单个项目的启用/禁用状态。
    pub fn toggle_project(
        &mut self,
        group_name: &str,
        index: i32,
        enabled: bool,
    ) -> Result<(), String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        let project = self.groups[pos]
            .projects
            .iter_mut()
            .find(|p| p.index == index)
            .ok_or_else(|| format!("找不到项目序号 {index}"))?;
        project.status = if enabled {
            "Enabled".to_string()
        } else {
            "Disabled".to_string()
        };
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 原子地切换组内全部项目的启用/禁用状态（仅在有变更时执行单次落盘），返回实际变更项数。
    pub fn set_all_projects_enabled(
        &mut self,
        group_name: &str,
        enabled: bool,
    ) -> Result<usize, String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        let target_status = if enabled { "Enabled" } else { "Disabled" };
        let mut changed = 0usize;
        for project in &mut self.groups[pos].projects {
            if project.status != target_status {
                project.status = target_status.to_string();
                changed += 1;
            }
        }
        if changed > 0 {
            self.store.save(&self.groups[pos])?;
        }
        Ok(changed)
    }

    /// 移动单个项目到目标索引位置，并重排 #1..#N 序号。
    pub fn move_project(
        &mut self,
        group_name: &str,
        index: i32,
        target_index: i32,
    ) -> Result<(), String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        let from_pos = self.groups[pos]
            .projects
            .iter()
            .position(|p| p.index == index)
            .ok_or_else(|| format!("找不到项目序号 {index}"))?;
        let to_pos = self.groups[pos]
            .projects
            .iter()
            .position(|p| p.index == target_index)
            .ok_or_else(|| format!("找不到目标项目序号 {target_index}"))?;
        if from_pos == to_pos {
            return Ok(());
        }
        let moved = self.groups[pos].projects.remove(from_pos);
        self.groups[pos].projects.insert(to_pos, moved);
        for (i, project) in self.groups[pos].projects.iter_mut().enumerate() {
            project.index = (i + 1) as i32;
        }
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 更新单个项目的运行轮数和/或 JS 脚本参数。
    pub fn update_project(
        &mut self,
        group_name: &str,
        index: i32,
        run_num: i32,
        js_script_settings: Option<Value>,
    ) -> Result<(), String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法修改正在运行的配置组".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        let project = self.groups[pos]
            .projects
            .iter_mut()
            .find(|p| p.index == index)
            .ok_or_else(|| format!("找不到项目序号 {index}"))?;
        project.run_num = run_num.max(1);
        project.js_script_settings_object = js_script_settings;
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 更新组级选项（如完成后推送通知）。
    pub fn update_group_options(
        &mut self,
        group_name: &str,
        notify_on_complete: bool,
    ) -> Result<(), String> {
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        self.groups[pos].notify_on_complete = notify_on_complete;
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 更新组级独立任务配置（跟随全局或使用本组独立设置）。
    pub fn update_group_task_overrides(
        &mut self,
        group_name: &str,
        overrides: bgi_control::GroupTaskOverrides,
    ) -> Result<(), String> {
        if self.is_running() && self.group_name == group_name {
            return Err("无法在运行期间修改该配置组的独立任务设置".into());
        }
        let pos = self
            .groups
            .iter()
            .position(|g| g.name == group_name)
            .ok_or_else(|| format!("找不到配置组「{group_name}」"))?;
        self.groups[pos].task_overrides = overrides;
        self.store.save(&self.groups[pos])?;
        Ok(())
    }

    /// 解析当前项目生效的组级独立任务覆写：优先项目所属组，若未启用则回退至启动根组。
    fn resolve_effective_task_overrides(
        &self,
        group_idx: usize,
    ) -> Option<bgi_control::GroupTaskOverrides> {
        if let Some(group) = self.groups.get(group_idx)
            && group.task_overrides.use_custom_tasks
        {
            return Some(group.task_overrides.clone());
        }
        self.groups
            .iter()
            .find(|g| g.name == self.group_name && g.task_overrides.use_custom_tasks)
            .map(|g| g.task_overrides.clone())
    }

    /// 当 `User/ScriptGroup` 为空时，自动将旧版 `OneDragonConfig` 迁移为默认配置组。
    pub fn migrate_one_dragon_if_empty(
        &mut self,
        cfg: &bgi_control::OneDragonConfig,
    ) -> Result<bool, String> {
        if !self.groups.is_empty() {
            return Ok(false);
        }
        let group = one_dragon_to_script_group(cfg, 1);
        self.store.save(&group)?;
        self.groups.push(group);
        Ok(true)
    }

    pub fn current_notify_on_complete(&self) -> bool {
        self.groups
            .iter()
            .find(|g| g.name == self.group_name)
            .is_some_and(|g| g.notify_on_complete)
    }

    /// 启动一个组。返回第一步动作。
    pub fn start(&mut self, name: &str, from_index: Option<i32>) -> Result<Step, String> {
        let root_idx = self
            .groups
            .iter()
            .position(|g| g.name == name)
            .ok_or_else(|| format!("找不到配置组「{name}」"))?;
        let start_pos = from_index
            .and_then(|idx| self.groups[root_idx].projects.iter().position(|p| p.index == idx))
            .unwrap_or(0);

        let mut queue = Vec::new();
        let mut visiting = std::collections::HashSet::new();
        self.expand_group(root_idx, start_pos, &mut visiting, &mut queue, 0)?;

        self.group_name = name.to_string();
        self.queue = queue;
        self.cursor = 0;
        self.current_run = 0;
        if self.queue.is_empty() {
            return Ok(Step::Done);
        }
        self.prepare_current()
    }

    fn expand_group(
        &self,
        group_idx: usize,
        start_pos: usize,
        visiting: &mut std::collections::HashSet<String>,
        queue: &mut Vec<QueuedEntry>,
        depth: usize,
    ) -> Result<(), String> {
        const MAX_NESTING_DEPTH: usize = 8;
        if depth > MAX_NESTING_DEPTH {
            return Err("配置组嵌套层级过深（超过 8 层）".into());
        }
        let group = &self.groups[group_idx];
        if !visiting.insert(group.name.clone()) {
            return Err(format!("检测到配置组循环引用：「{}」", group.name));
        }

        for pos in start_pos..group.projects.len() {
            let project = &group.projects[pos];
            if !project.is_enabled() {
                continue;
            }
            if project.project_type == ProjectType::ScriptGroup {
                let child_idx = self
                    .groups
                    .iter()
                    .position(|g| g.name == project.name)
                    .ok_or_else(|| format!("找不到引用的子配置组「{}」", project.name))?;
                let runs = project.run_num.max(1);
                for _ in 0..runs {
                    self.expand_group(child_idx, 0, visiting, queue, depth + 1)?;
                }
                continue;
            }
            match should_skip(group, project, &self.store) {
                Some(reason) => {
                    tracing::info!("配置组跳过 {}：{reason}", project.name);
                }
                None => queue.push(QueuedEntry {
                    group_idx,
                    project_idx: pos,
                }),
            }
        }

        visiting.remove(&group.name);
        Ok(())
    }

    /// 准备当前项目：判断类型、写断点标记。
    fn prepare_current(&mut self) -> Result<Step, String> {
        let Some(&entry) = self.queue.get(self.cursor) else {
            return Ok(Step::Done);
        };
        let group = &self.groups[entry.group_idx];
        let project = &group.projects[entry.project_idx];
        self.current_folder = project.folder_name.clone();
        self.current_project_name = project.name.clone();
        self.current_type = project.project_type.as_str().to_string();
        self.current_run = 1;

        // 写断点标记，供停止后「从此项目开始」。
        let _ = save_schedule_marker(
            self.store.dir().parent().unwrap_or(Path::new(".")),
            &NextScheduledTask {
                group_name: self.group_name.clone(),
                index: project.index,
                folder_name: project.folder_name.clone(),
                name: project.name.clone(),
            },
        );

        match project.project_type {
            ProjectType::Javascript => {
                let script_root = self
                    .store
                    .dir()
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join("JsScript");
                let project_dir = script_root.join(&project.folder_name);
                let manifest_path = project_dir.join("manifest.json");
                if !manifest_path.is_file() {
                    return Err(format!("找不到 JS 脚本项目: {}", project_dir.display()));
                }
                let manifest_text = fs::read_to_string(&manifest_path)
                    .map_err(|e| format!("读取 JS manifest 失败: {e}"))?;
                let manifest = bgi_script::Manifest::parse(&manifest_text)
                    .map_err(|e| format!("解析 JS manifest 失败: {e}"))?;
                let mut defaults = std::collections::BTreeMap::new();
                if let Some(settings_ui) = manifest.settings_ui.as_deref() {
                    let settings_path = bgi_script::safe_join(&project_dir, settings_ui)
                        .ok_or_else(|| format!("settings_ui 路径非法: {settings_ui}"))?;
                    let settings_text = fs::read_to_string(&settings_path)
                        .map_err(|e| format!("读取 JS settings 失败 {settings_ui}: {e}"))?;
                    let controls = bgi_script::parse_settings_ui(&settings_text)
                        .map_err(|e| format!("解析 JS settings 失败 {settings_ui}: {e}"))?;
                    defaults = bgi_script::settings_defaults(&controls);
                }
                let settings = bgi_script::merge_settings(
                    &defaults,
                    project.js_script_settings_object.as_ref(),
                );
                Ok(Step::RunScript {
                    project_dir,
                    main: manifest.main,
                    settings: serde_json::to_value(settings)
                        .map_err(|e| format!("合并 JS settings 失败: {e}"))?,
                })
            }
            ProjectType::Pathing => {
                let relative = project.pathing_relative();
                let path = self.resolve_pathing(&relative)?;
                Ok(Step::RunPath(path))
            }
            ProjectType::KeyMouse => {
                let user_root = self.store.dir().parent().unwrap_or(Path::new("."));
                let km_root = user_root.join("KeyMouseScript");
                let mut candidate = km_root.join(&project.name);
                if !candidate.is_file() && !project.name.to_ascii_lowercase().ends_with(".json") {
                    candidate = km_root.join(format!("{}.json", project.name));
                }
                if !candidate.is_file() {
                    return Err(format!(
                        "找不到键鼠脚本 {}: {}",
                        project.name,
                        candidate.display()
                    ));
                }
                Ok(Step::RunKeyMouse {
                    name: project.name.clone(),
                    path: candidate,
                })
            }
            ProjectType::Shell => {
                let shell_cfg = if group.config.enable_shell_config {
                    &group.config.shell_config
                } else {
                    &Value::Null
                };
                let disable = shell_cfg
                    .get("disable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let timeout_secs = shell_cfg
                    .get("timeout")
                    .and_then(Value::as_i64)
                    .unwrap_or(60);
                let output = shell_cfg
                    .get("output")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                Ok(Step::RunShell {
                    command: project.name.clone(),
                    disable,
                    timeout_secs,
                    output,
                })
            }
            ProjectType::Builtin => {
                let kind = bgi_control::OneDragonStepKind::from_builtin_key(&project.folder_name)
                    .ok_or_else(|| format!("未知的内置日常任务: {}", project.folder_name))?;
                let group_overrides = self.resolve_effective_task_overrides(entry.group_idx);
                Ok(Step::RunBuiltin {
                    name: project.name.clone(),
                    kind,
                    settings: project.js_script_settings_object.clone(),
                    group_overrides,
                })
            }
            ProjectType::ScriptGroup | ProjectType::Unknown(_) => Ok(Step::Unsupported {
                project_type: self.current_type.clone(),
            }),
        }
    }

    /// 解析 Pathing 项目到实际文件：优先 folder/name 拼接，再尝试直接文件名。
    fn resolve_pathing(&self, relative: &str) -> Result<String, String> {
        // 路径根目录来自 config；这里通过 store 目录反推 user 目录再取配置不现实，
        // 因此由 core 侧注入 base 目录（见 set_pathing_root）。
        let root = self
            .pathing_root
            .as_deref()
            .ok_or_else(|| "未设置路径根目录".to_string())?;
        // 兼容存量历史绝对路径：仅当严格位于 `pathing_root` 内且不含 `..` 时才剥离前缀，
        // 外部盘符 / UNC / 穿越路径原样交给 `safe_relative` 拒绝。
        let normalized = normalize_pathing_folder_name(relative, Path::new(root));
        let safe_rel = bgi_script::safe_relative(&normalized)
            .ok_or_else(|| format!("非法路径文件引用: {relative}"))?;
        let candidate = Path::new(root).join(&safe_rel);
        if candidate.exists() {
            return Ok(candidate.to_string_lossy().to_string());
        }
        // 尝试在根目录下递归查找同名文件
        let file_name = safe_rel
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(relative);
        if let Some(found) = find_file_recursive(Path::new(root), file_name, 6) {
            return Ok(found.to_string_lossy().to_string());
        }
        Err(format!("找不到路径文件 {relative}（根目录 {root}）"))
    }

    /// 核心注入的路径根目录。
    pub fn set_pathing_root(&mut self, root: String) {
        self.pathing_root = Some(root);
    }

    /// 当前项目的执行记录素材。
    pub fn record_context(&self) -> (String, String, String) {
        (
            self.current_folder.clone(),
            self.current_project_name.clone(),
            self.current_type.clone(),
        )
    }

    /// 一个项目执行结束，推进到下一项目/下一轮。成功时写执行记录。
    pub fn on_finished(&mut self, success: bool) -> Result<Step, String> {
        if !self.is_running() {
            return Ok(Step::Done);
        }
        let (folder, name, project_type) = self.record_context();
        let group_name = self.group_name.clone();
        let start = now_iso();
        let record = ExecutionRecord {
            guid: new_record_id(&group_name, &name),
            group_name,
            project_name: name,
            folder_name: folder,
            project_type,
            server_start_time: None,
            start_time: start.clone(),
            server_end_time: None,
            end_time: now_iso(),
            is_successful: success,
        };
        if let Err(error) = self.store.append_record(&record) {
            tracing::warn!("写入执行记录失败: {error}");
        }

        let entry = self.queue[self.cursor];
        let run_num = self.groups[entry.group_idx].projects[entry.project_idx]
            .run_num
            .max(1);
        if success && self.current_run < run_num {
            self.current_run += 1;
            return self.prepare_current();
        }

        self.cursor += 1;
        self.current_run = 0;
        self.prepare_current()
    }

    /// 当前进度摘要。
    pub fn progress(&self) -> Option<bgi_control::ScriptGroupProgress> {
        if !self.is_running() {
            return None;
        }
        Some(bgi_control::ScriptGroupProgress {
            group_name: self.group_name.clone(),
            project_name: self.current_project_name.clone(),
            project_index: self.cursor + 1,
            project_total: self.queue.len(),
            run_num: self.current_run,
        })
    }

    pub fn stop(&mut self) {
        self.queue.clear();
        self.cursor = 0;
        self.current_run = 0;
    }
}

/// 组执行器给出的下一步动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// 启动一条路径文件。
    RunPath(String),
    /// 执行一个 Javascript 脚本项目。
    RunScript {
        project_dir: PathBuf,
        main: String,
        settings: Value,
    },
    /// 回放一个键鼠录制脚本（`User/KeyMouseScript/<name>`）。
    RunKeyMouse { name: String, path: PathBuf },
    /// 执行一条 Shell 命令。
    RunShell {
        command: String,
        disable: bool,
        timeout_secs: i64,
        output: bool,
    },
    /// 执行一个内置日常任务（支持组级独立任务覆写与单步参数覆盖）。
    RunBuiltin {
        name: String,
        kind: bgi_control::OneDragonStepKind,
        settings: Option<Value>,
        group_overrides: Option<bgi_control::GroupTaskOverrides>,
    },
    /// 类型不支持时记日志后推进。
    Unsupported { project_type: String },
    /// 组已跑完。
    Done,
}

pub(super) const STANDALONE_JS_SETTINGS_FILE: &str = "settings.user.json";

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathScheme {
    Relative,
    DriveAbs,
    Unc,
    RootSlash,
}

fn split_path_scheme_and_segments(raw: &str) -> (PathScheme, Vec<String>) {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);
    let scheme = if stripped.starts_with(r"\\") || stripped.starts_with("//") {
        PathScheme::Unc
    } else if stripped.len() >= 2
        && stripped.as_bytes()[0].is_ascii_alphabetic()
        && stripped.as_bytes()[1] == b':'
    {
        PathScheme::DriveAbs
    } else if stripped.starts_with(['/', '\\']) {
        PathScheme::RootSlash
    } else {
        PathScheme::Relative
    };
    let segs = stripped
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .map(ToOwned::to_owned)
        .collect();
    (scheme, segs)
}

/// 将 `ProjectType::Pathing` 的目录或相对路径归一化为相对 `pathing_root` 的 `/` 路径。
///
/// - 相对路径（不含 `..`）：统一 `\` → `/` 并去除首尾 `/` 与冗余 `.`。
/// - 绝对路径且严格位于 `pathing_root` 内（忽略大小写、`\\?\` 与分隔符差异，按段匹配以防
///   `AutoPathing2` 误剥离）：剥离 `pathing_root` 前缀后返回相对 `/` 路径（根目录返回 `""`）。
/// - 绝对路径但在 `pathing_root` 外、scheme 不匹配或含 `..` 越界：原样返回，交由
///   `bgi_script::safe_relative` 安全拒绝。
pub fn normalize_pathing_folder_name(raw_folder: &str, pathing_root: &Path) -> String {
    let trimmed = raw_folder.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (scheme, segs) = split_path_scheme_and_segments(trimmed);
    if segs.iter().any(|s| s == "..") {
        return trimmed.to_string();
    }
    if scheme == PathScheme::Relative {
        return segs.join("/");
    }
    let root_str = pathing_root.to_string_lossy();
    let (root_scheme, root_segs) = split_path_scheme_and_segments(&root_str);
    if scheme != root_scheme || root_segs.is_empty() || segs.len() < root_segs.len() {
        return trimmed.to_string();
    }
    let matches_prefix = root_segs
        .iter()
        .zip(segs.iter())
        .all(|(r, s)| r.eq_ignore_ascii_case(s));
    if !matches_prefix {
        return trimmed.to_string();
    }
    segs[root_segs.len()..].join("/")
}

#[cfg(test)]
mod pathing_resolve_tests {
    use super::*;

    #[test]
    fn resolve_pathing_rejects_traversal_and_absolute_paths() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgi-runner-path-{}-{nonce}", std::process::id()));
        let pathing = root.join("AutoPathing");
        let outside = root.join("outside.json");
        let inside = pathing.join("蒙德/route.json");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "{}").unwrap();
        std::fs::write(&inside, "{}").unwrap();

        let mut runner = GroupRunner::new(&root);
        runner.set_pathing_root(pathing.to_string_lossy().into_owned());
        assert!(runner.resolve_pathing("../outside.json").is_err());
        assert!(runner.resolve_pathing("..\\outside.json").is_err());
        assert!(runner.resolve_pathing("C:/Windows/win.ini").is_err());
        assert!(runner.resolve_pathing(r"C:\Windows\System32\evil.json").is_err());
        assert!(
            runner
                .resolve_pathing(&format!("{}/../outside.json", pathing.display()))
                .is_err()
        );
        assert!(
            runner
                .resolve_pathing(&format!("{}2/route.json", pathing.display()))
                .is_err()
        );
        assert_eq!(
            PathBuf::from(runner.resolve_pathing("蒙德/route.json").unwrap()),
            inside
        );
        assert_eq!(
            PathBuf::from(runner.resolve_pathing(&inside.to_string_lossy()).unwrap()),
            inside
        );
        assert_eq!(
            PathBuf::from(
                runner
                    .resolve_pathing(&format!(r"\\?\{}", inside.display()))
                    .unwrap()
            ),
            inside
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_pathing_folder_name_handles_inside_outside_and_boundaries() {
        let root = Path::new(r"D:\bgiprro\bettergi-rs\User\AutoPathing");
        assert_eq!(
            normalize_pathing_folder_name(
                r"D:\bgiprro\bettergi-rs\User\AutoPathing\地方特产\至冬\妖精绿艾",
                root
            ),
            "地方特产/至冬/妖精绿艾"
        );
        assert_eq!(
            normalize_pathing_folder_name(
                r"\\?\d:\bgiprro\bettergi-rs\user\autopathing\地方特产\枫丹\",
                root
            ),
            "地方特产/枫丹"
        );
        assert_eq!(
            normalize_pathing_folder_name(r"D:\bgiprro\bettergi-rs\User\AutoPathing", root),
            ""
        );
        assert_eq!(
            normalize_pathing_folder_name(r"地方特产\至冬\金蕨/", root),
            "地方特产/至冬/金蕨"
        );
        // 兄弟目录（AutoPathing2）、外部盘符、越界 `..` 一律保持原样
        let sibling = r"D:\bgiprro\bettergi-rs\User\AutoPathing2\evil";
        assert_eq!(normalize_pathing_folder_name(sibling, root), sibling);
        let external = r"C:\Windows\System32";
        assert_eq!(normalize_pathing_folder_name(external, root), external);
        let traversal = r"D:\bgiprro\bettergi-rs\User\AutoPathing\..\outside";
        assert_eq!(normalize_pathing_folder_name(traversal, root), traversal);
    }

    #[test]
    fn add_and_batch_add_normalize_abs_pathing_folder_name() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgi-runner-norm-{}-{nonce}", std::process::id()));
        let pathing = root.join("AutoPathing");
        std::fs::create_dir_all(&pathing).unwrap();

        let mut runner = GroupRunner::new(&root);
        runner.set_pathing_root(pathing.to_string_lossy().into_owned());
        runner.create_group("测试组").unwrap();

        let abs_folder = pathing.join("地方特产").join("至冬").join("妖精绿艾");
        runner
            .add_project(
                "测试组",
                "Pathing",
                &abs_folder.to_string_lossy(),
                "01.json",
            )
            .unwrap();
        runner
            .batch_add_projects(
                "测试组",
                &[bgi_control::BatchScriptGroupProject {
                    project_type: "Pathing".into(),
                    folder_name: pathing
                        .join("地方特产")
                        .join("枫丹")
                        .to_string_lossy()
                        .into_owned(),
                    name: "02.json".into(),
                    js_script_settings: None,
                }],
            )
            .unwrap();

        let projects = &runner.summaries()[0].projects;
        assert_eq!(projects[0].folder_name, "地方特产/至冬/妖精绿艾");
        assert_eq!(projects[1].folder_name, "地方特产/枫丹");

        // 外部绝对路径在添加阶段直接拒绝，且不破坏既有列表
        assert!(
            runner
                .add_project("测试组", "Pathing", r"C:\Windows\System32", "evil.json")
                .is_err()
        );
        assert!(
            runner
                .batch_add_projects(
                    "测试组",
                    &[
                        bgi_control::BatchScriptGroupProject {
                            project_type: "Pathing".into(),
                            folder_name: "地方特产/蒙德".into(),
                            name: "03.json".into(),
                            js_script_settings: None,
                        },
                        bgi_control::BatchScriptGroupProject {
                            project_type: "Pathing".into(),
                            folder_name: r"C:\Windows\System32".into(),
                            name: "evil.json".into(),
                            js_script_settings: None,
                        },
                    ],
                )
                .is_err()
        );
        assert_eq!(runner.summaries()[0].project_count, 2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
