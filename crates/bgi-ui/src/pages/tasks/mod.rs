mod combat;
mod daily;
mod life_growth;

#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_tasks_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let task_active = snapshot.task_state.is_task_active();

        theme::segmented_tabs(
            ui,
            &mut self.tasks_sub_tab,
            &[
                (TasksSubTab::Combat, "战斗与刷本"),
                (TasksSubTab::Daily, "日常与采集"),
                (TasksSubTab::LifeMacro, "快捷宏与生活"),
                (TasksSubTab::Growth, "角色与圣遗物"),
                (TasksSubTab::Results, "最近结果"),
            ],
        );
        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .id_salt("tasks_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if snapshot.selected_window.is_none() {
                    theme::accent_card(ui, p.accent_amber, |ui| {
                        ui.label(
                            RichText::new("尚未绑定游戏窗口：请先在顶部工具栏选择目标游戏窗口。")
                                .size(theme::text::BODY)
                                .color(p.accent_amber),
                        );
                    });
                    ui.add_space(6.0);
                }

                self.render_active_task_banner(ui, client, snapshot);

                match self.tasks_sub_tab {
                    TasksSubTab::Combat => {
                        self.render_tasks_combat(ui, client, snapshot, task_active)
                    }
                    TasksSubTab::Daily => {
                        self.render_tasks_daily(ui, client, snapshot, task_active)
                    }
                    TasksSubTab::LifeMacro => self.render_tasks_life_macro(ui, client, task_active),
                    TasksSubTab::Growth => {
                        self.render_tasks_growth(ui, client, snapshot, task_active)
                    }
                    TasksSubTab::Results => self.render_tasks_results(ui, snapshot),
                }
            });
    }

    fn render_tasks_results(&self, ui: &mut egui::Ui, snapshot: &UiSnapshot) {
        if snapshot.last_task_report.is_none() && snapshot.last_salvage_preview_report.is_none() {
            theme::empty_state(
                ui,
                "暂无最近任务执行报告",
                "运行任意独立任务或圣遗物分解预览后，详细结果与耗时统计会显示在此处。",
            );
            return;
        }
        if let Some(report) = &snapshot.last_task_report {
            self.render_last_task_report(ui, report);
        }
        if let Some(preview) = &snapshot.last_salvage_preview_report {
            ui.add_space(10.0);
            self.render_salvage_preview_report(ui, preview);
        }
    }

    pub(crate) fn render_last_task_report(&self, ui: &mut egui::Ui, report: &bgi_control::TaskReport) {
        let p = theme::palette(ui.ctx());
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::card_title(ui, "最近任务结果");
                theme::badge(
                    ui,
                    &format!("{:?}", report.outcome),
                    p.accent_sky,
                    p.soft_tint(p.accent_sky),
                );
                ui.label(
                    RichText::new(format!(
                        "「{}」· 完成 {} 轮 · {} ms · 阶段 {}",
                        report.task_name, report.runs_completed, report.elapsed_ms, report.stage
                    ))
                    .size(theme::text::UI)
                    .color(p.text_secondary),
                );
            });
            if let Some(index) = report.current_index {
                ui.label(
                    RichText::new(format!("停止/失败点位: {}/{}", index, report.total_points))
                        .size(theme::text::BODY)
                        .color(p.text_muted),
                );
            }
            if let Some(failure) = &report.failure {
                ui.label(
                    RichText::new(failure)
                        .size(theme::text::UI)
                        .color(p.error_text()),
                );
            }
        });
    }

    pub(crate) fn render_salvage_preview_report(
        &self,
        ui: &mut egui::Ui,
        preview: &bgi_control::SalvagePreviewReport,
    ) {
        let p = theme::palette(ui.ctx());
        theme::card(ui, |ui| {
            theme::card_title(ui, "圣遗物分解预览报告（只读未分解）");
            ui.label(
                RichText::new(format!(
                    "状态: {:?} | 页数: {} | 滚屏: {} | 候选: {} | 跳过(空{} 锁{} 选{} 五星{} 重叠{})",
                    preview.stop_reason,
                    preview.pages_seen,
                    preview.interactions_used,
                    preview.candidates.len(),
                    preview.skipped.empty,
                    preview.skipped.locked,
                    preview.skipped.selected,
                    preview.skipped.five_star,
                    preview.skipped.overlapping
                ))
                .size(theme::text::BODY)
                .color(p.text_secondary),
            );
            if let Some(failure) = &preview.failure {
                ui.label(RichText::new(failure).color(p.error_text()));
            }
            if !preview.candidates.is_empty() {
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("salvage_preview_candidates")
                    .max_height(150.0)
                    .show(ui, |ui| {
                        for c in &preview.candidates {
                            ui.label(
                                RichText::new(format!(
                                    "#{} 页{} 格{} ({}行{}列) {}星 置信度 {:.3}",
                                    c.id,
                                    c.position.page + 1,
                                    c.position.slot,
                                    c.position.row + 1,
                                    c.position.column + 1,
                                    c.star,
                                    c.confidence
                                ))
                                .monospace()
                                .size(theme::text::BODY),
                            );
                        }
                    });
            }
        });
    }
}
