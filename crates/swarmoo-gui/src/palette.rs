use eframe::egui::{self, Color32, CornerRadius, Frame, Key, Margin, RichText, Stroke};
use swarmoo_core::{BotRole, EngineKind, IpcRequest, Locale, i18n};

use crate::controller::{FocusTarget, GuiController, NavTab, SettingsSubTab};
use crate::theme::{
    ACCENT, ACCENT_FILL, BG_ELEVATED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE, DANGER, SKY,
    SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge,
};

#[derive(Debug, Clone)]
pub enum PaletteCommand {
    Navigate(NavTab),
    OpenCapabilities,
    OpenBlackboard,
    SelectProject(String),
    FocusBot(String),
    SelectTask(String),
    QuickNewTask,
    QuickNewProject,
    QuickSpawnBot(EngineKind),
    ToggleScene,
    ToggleLocale,
    PreviewContext,
    Refresh,
    OpenShortcuts,
    RequestQuit,
}

#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub category: String,
    pub label: String,
    pub hint: String,
    pub command: PaletteCommand,
}

pub fn build_palette_entries(ctrl: &GuiController) -> Vec<PaletteEntry> {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let mut items = Vec::new();

    // Quick actions first when query is empty so power users see immediate creation shortcuts
    let act_cat = if is_zh { "操作" } else { "Action" };
    if ctrl.active_project().is_some() {
        items.push(PaletteEntry {
            category: act_cat.into(),
            label: i18n::t(loc, "tasks.new_task").into(),
            hint: "⌘ N".into(),
            command: PaletteCommand::QuickNewTask,
        });
    }

    // Navigation
    let nav_cat = if is_zh { "导航" } else { "Navigate" };
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.kanban").into(),
        hint: "⌘ 1".into(),
        command: PaletteCommand::Navigate(NavTab::Kanban),
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.bots").into(),
        hint: "⌘ 2".into(),
        command: PaletteCommand::Navigate(NavTab::Bots),
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.chat").into(),
        hint: "⌘ 3".into(),
        command: PaletteCommand::Navigate(NavTab::Chat),
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.inbox").into(),
        hint: "⌘ 4".into(),
        command: PaletteCommand::Navigate(NavTab::Inbox),
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.capabilities").into(),
        hint: "⌘ 5".into(),
        command: PaletteCommand::OpenCapabilities,
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.settings").into(),
        hint: "⌘ ,".into(),
        command: PaletteCommand::Navigate(NavTab::Settings),
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "kanban.blackboard").into(),
        hint: String::new(),
        command: PaletteCommand::OpenBlackboard,
    });
    items.push(PaletteEntry {
        category: nav_cat.into(),
        label: i18n::t(loc, "nav.projects").into(),
        hint: String::new(),
        command: PaletteCommand::Navigate(NavTab::Projects),
    });

    // Remaining quick actions
    if ctrl.active_project().is_some() {
        for (eng, name) in [
            (EngineKind::ClaudeCode, "Claude Code"),
            (EngineKind::Codex, "Codex"),
            (EngineKind::Agy, "AGY"),
        ] {
            items.push(PaletteEntry {
                category: act_cat.into(),
                label: if is_zh {
                    format!("启动 {name} 机器人")
                } else {
                    format!("Launch {name} Bot")
                },
                hint: String::new(),
                command: PaletteCommand::QuickSpawnBot(eng),
            });
        }
        items.push(PaletteEntry {
            category: act_cat.into(),
            label: i18n::t(loc, "cap.preview_ctx").into(),
            hint: String::new(),
            command: PaletteCommand::PreviewContext,
        });
    }
    items.push(PaletteEntry {
        category: act_cat.into(),
        label: i18n::t(loc, "projects.new").into(),
        hint: String::new(),
        command: PaletteCommand::QuickNewProject,
    });
    items.push(PaletteEntry {
        category: act_cat.into(),
        label: if ctrl.show_scene {
            i18n::t(loc, "bots.scene_hide").into()
        } else {
            i18n::t(loc, "bots.scene_show").into()
        },
        hint: String::new(),
        command: PaletteCommand::ToggleScene,
    });
    items.push(PaletteEntry {
        category: act_cat.into(),
        label: if is_zh {
            "切换语言 (EN / 中文)".into()
        } else {
            "Switch Language (EN / 中文)".into()
        },
        hint: String::new(),
        command: PaletteCommand::ToggleLocale,
    });
    items.push(PaletteEntry {
        category: act_cat.into(),
        label: i18n::t(loc, "status.refresh").into(),
        hint: "⌘R".into(),
        command: PaletteCommand::Refresh,
    });
    items.push(PaletteEntry {
        category: act_cat.into(),
        label: i18n::t(loc, "shortcuts.title").into(),
        hint: "⌘/".into(),
        command: PaletteCommand::OpenShortcuts,
    });
    items.push(PaletteEntry {
        category: act_cat.into(),
        label: i18n::t(loc, "status.quit").into(),
        hint: String::new(),
        command: PaletteCommand::RequestQuit,
    });

    // Projects
    let proj_cat = if is_zh { "项目" } else { "Project" };
    for p in &ctrl.snapshot.projects {
        items.push(PaletteEntry {
            category: proj_cat.into(),
            label: p.name.clone(),
            hint: p.primary_repo_path.display().to_string(),
            command: PaletteCommand::SelectProject(p.id.clone()),
        });
    }

    // Bots in active project
    let bot_cat = if is_zh { "机器人" } else { "Bot" };
    for b in ctrl.active_project_bots() {
        items.push(PaletteEntry {
            category: bot_cat.into(),
            label: b.nickname.clone(),
            hint: i18n::bot_state_label(loc, b.state).into(),
            command: PaletteCommand::FocusBot(b.id),
        });
    }

    // Tasks in active project
    let task_cat = if is_zh { "任务" } else { "Task" };
    let active_pid = ctrl.active_project().map(|p| p.id.as_str());
    for t in ctrl
        .snapshot
        .tasks
        .iter()
        .filter(|t| active_pid.is_none_or(|pid| t.project_id == pid))
    {
        items.push(PaletteEntry {
            category: task_cat.into(),
            label: t.title.clone(),
            hint: i18n::task_status_label(loc, t.status).into(),
            command: PaletteCommand::SelectTask(t.id.clone()),
        });
    }

    items
}

pub fn filter_palette_entries<'a>(
    entries: &'a [PaletteEntry],
    query: &str,
) -> Vec<&'a PaletteEntry> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return entries.iter().take(14).collect();
    }
    let mut scored: Vec<(i32, &'a PaletteEntry)> = entries
        .iter()
        .filter_map(|e| {
            let hay = format!("{} {} {}", e.category, e.label, e.hint).to_ascii_lowercase();
            if !tokens.iter().all(|tok| hay.contains(tok)) {
                return None;
            }
            let lbl = e.label.to_ascii_lowercase();
            let score = if lbl.starts_with(&tokens[0]) {
                100
            } else if lbl.contains(&tokens[0]) {
                60
            } else {
                20
            };
            Some((score, e))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.into_iter().take(14).map(|(_, e)| e).collect()
}

pub fn execute_palette_command(ctrl: &mut GuiController, cmd: PaletteCommand) {
    match cmd {
        PaletteCommand::Navigate(tab) => ctrl.on_tab_selected(tab),
        PaletteCommand::OpenCapabilities => ctrl.open_capabilities(),
        PaletteCommand::OpenBlackboard => {
            ctrl.drafts.bb_subtab = 1;
            ctrl.on_tab_selected(NavTab::Kanban);
        }
        PaletteCommand::SelectProject(pid) => {
            ctrl.select_project(pid);
            if ctrl.active_tab == NavTab::Projects {
                ctrl.on_tab_selected(NavTab::Kanban);
            }
        }
        PaletteCommand::FocusBot(bid) => {
            ctrl.selected_bot_id = Some(bid.clone());
            ctrl.active_tab = NavTab::Bots;
            ctrl.enqueue(IpcRequest::PtyAttach {
                bot_id: bid,
                cols: 100,
                rows: 30,
            });
        }
        PaletteCommand::SelectTask(tid) => {
            ctrl.selected_task_id = Some(tid);
            ctrl.drafts.bb_subtab = 0;
            ctrl.on_tab_selected(NavTab::Kanban);
        }
        PaletteCommand::QuickNewTask => {
            ctrl.drafts.bb_subtab = 0;
            ctrl.on_tab_selected(NavTab::Kanban);
            ctrl.focus_next = Some(FocusTarget::TaskTitle);
        }
        PaletteCommand::QuickNewProject => {
            ctrl.on_tab_selected(NavTab::Projects);
            ctrl.focus_next = Some(FocusTarget::ProjectRepoPath);
        }
        PaletteCommand::QuickSpawnBot(engine) => {
            if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                ctrl.active_tab = NavTab::Bots;
                ctrl.quick_spawn_bot(pid, engine, BotRole::Worker, BotRole::Worker.default_model_slot());
            }
        }
        PaletteCommand::ToggleScene => {
            ctrl.show_scene = !ctrl.show_scene;
        }
        PaletteCommand::ToggleLocale => ctrl.toggle_locale(),
        PaletteCommand::PreviewContext => {
            if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                ctrl.preview_capabilities(pid, BotRole::Worker, ctrl.selected_bot_id.clone(), None);
            }
        }
        PaletteCommand::Refresh => ctrl.refresh_snapshot(),
        PaletteCommand::OpenShortcuts => ctrl.show_shortcuts_modal = true,
        PaletteCommand::RequestQuit => ctrl.show_quit_confirm = true,
    }
}

/// Processes global Command-key shortcuts safely (never steals raw keys from PTY or text fields).
pub fn handle_global_shortcuts(ctrl: &mut GuiController, ctx: &egui::Context) {
    let mut open_palette = false;
    let mut toggle_shortcuts = false;
    let mut esc_pressed = false;
    let mut nav_target: Option<NavTab> = None;
    let mut open_caps = false;
    let mut quick_new = false;
    let mut refresh = false;
    let mut save_active = false;

    ctx.input_mut(|i| {
        if i.consume_key(egui::Modifiers::COMMAND, Key::K) {
            open_palette = true;
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Slash) {
            toggle_shortcuts = true;
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Num1) {
            nav_target = Some(NavTab::Kanban);
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Num2) {
            nav_target = Some(NavTab::Bots);
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Num3) {
            nav_target = Some(NavTab::Chat);
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Num4) {
            nav_target = Some(NavTab::Inbox);
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Num5) {
            open_caps = true;
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::Comma) {
            nav_target = Some(NavTab::Settings);
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::N) {
            quick_new = true;
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::R) {
            refresh = true;
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::S) {
            save_active = true;
        }
        if i.key_pressed(Key::Escape) {
            esc_pressed = true;
        }
    });

    if open_palette {
        ctrl.show_palette = !ctrl.show_palette;
        if ctrl.show_palette {
            ctrl.palette_query.clear();
            ctrl.palette_index = 0;
            ctrl.focus_next = Some(FocusTarget::PaletteInput);
        }
    }
    if toggle_shortcuts {
        ctrl.show_shortcuts_modal = !ctrl.show_shortcuts_modal;
    }
    if let Some(tab) = nav_target {
        if tab == NavTab::Settings {
            ctrl.settings_subtab = SettingsSubTab::General;
        }
        ctrl.on_tab_selected(tab);
    }
    if open_caps {
        ctrl.open_capabilities();
    }
    if quick_new {
        if ctrl.snapshot.projects.is_empty() || ctrl.active_tab == NavTab::Projects {
            ctrl.on_tab_selected(NavTab::Projects);
            ctrl.focus_next = Some(FocusTarget::ProjectRepoPath);
        } else if ctrl.active_tab == NavTab::Settings
            && ctrl.settings_subtab == SettingsSubTab::Capabilities
        {
            ctrl.start_new_capability_draft();
        } else {
            ctrl.drafts.bb_subtab = 0;
            ctrl.on_tab_selected(NavTab::Kanban);
            ctrl.focus_next = Some(FocusTarget::TaskTitle);
        }
    }
    if refresh {
        ctrl.refresh_snapshot();
    }
    if save_active
        && ctrl.active_tab == NavTab::Settings
        && ctrl.settings_subtab == SettingsSubTab::Capabilities
        && !ctrl.drafts.cap_selected_id.trim().is_empty()
    {
        let kind = ctrl.capabilities_subtab.kind();
        let note = (!ctrl.drafts.cap_save_note.trim().is_empty())
            .then(|| ctrl.drafts.cap_save_note.trim().to_string());
        ctrl.save_capability(
            kind,
            ctrl.drafts.cap_selected_id.trim().to_string(),
            ctrl.drafts.cap_selected_layer,
            ctrl.drafts.cap_editor_content.clone(),
            note,
        );
    }
    if esc_pressed {
        if ctrl.show_palette {
            ctrl.show_palette = false;
        } else if ctrl.show_shortcuts_modal {
            ctrl.show_shortcuts_modal = false;
        } else if ctrl.show_quit_confirm {
            ctrl.show_quit_confirm = false;
        } else if ctrl.show_preview_modal {
            ctrl.show_preview_modal = false;
        } else if ctrl.confirm_delete_key.is_some() {
            ctrl.confirm_delete_key = None;
        }
    }
}

pub fn render_command_palette(ctrl: &mut GuiController, ctx: &egui::Context) {
    if !ctrl.show_palette {
        return;
    }
    let loc = ctrl.locale;
    let entries = build_palette_entries(ctrl);
    let filtered = filter_palette_entries(&entries, &ctrl.palette_query);
    if !filtered.is_empty() && ctrl.palette_index >= filtered.len() {
        ctrl.palette_index = 0;
    }

    let mut chosen: Option<PaletteCommand> = None;
    let mut close_now = false;

    ctx.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) && !filtered.is_empty() {
            ctrl.palette_index = (ctrl.palette_index + 1) % filtered.len();
        }
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) && !filtered.is_empty() {
            ctrl.palette_index = if ctrl.palette_index == 0 {
                filtered.len() - 1
            } else {
                ctrl.palette_index - 1
            };
        }
        if i.consume_key(egui::Modifiers::NONE, Key::Enter)
            && let Some(item) = filtered.get(ctrl.palette_index)
        {
            chosen = Some(item.command.clone());
            close_now = true;
        }
    });

    egui::Area::new(egui::Id::unique("swarmoo_palette_backdrop"))
        .fixed_pos(egui::pos2(0.0, 0.0))
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            let screen = ctx.content_rect();
            let resp = ui.allocate_rect(screen, egui::Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(135));
            if resp.clicked() {
                close_now = true;
            }
        });

    egui::Window::new("command_palette")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 88.0))
        .default_width(560.0)
        .max_width(560.0)
        .frame(
            Frame::new()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.2, BORDER_STRONG))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 12],
                    blur: 28,
                    spread: 2,
                    color: Color32::from_black_alpha(160),
                }),
        )
        .show(ctx, |ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut ctrl.palette_query)
                    .desired_width(f32::INFINITY)
                    .hint_text(i18n::t(loc, "palette.placeholder"))
                    .font(egui::FontId::proportional(14.5)),
            );
            if ctrl.focus_next == Some(FocusTarget::PaletteInput) {
                resp.request_focus();
                ctrl.focus_next = None;
            }
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);

            if filtered.is_empty() {
                ui.label(
                    RichText::new(i18n::t(loc, "palette.empty")).color(TEXT_MUTED),
                );
            } else {
                egui::ScrollArea::vertical()
                    .max_height(340.0)
                    .show(ui, |ui| {
                        for (idx, item) in filtered.iter().enumerate() {
                            let is_sel = idx == ctrl.palette_index;
                            let row_frame = Frame::new()
                                .fill(if is_sel {
                                    Color32::from_rgb(33, 55, 96)
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 6));
                            let resp = row_frame
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        badge(ui, &item.category, SKY);
                                        ui.label(
                                            RichText::new(&item.label)
                                                .strong()
                                                .color(if is_sel {
                                                    Color32::WHITE
                                                } else {
                                                    TEXT_PRIMARY
                                                }),
                                        );
                                        if !item.hint.is_empty() {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(&item.hint)
                                                            .small()
                                                            .color(TEXT_MUTED),
                                                    );
                                                },
                                            );
                                        }
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if resp.hovered() {
                                ctrl.palette_index = idx;
                            }
                            if resp.clicked() {
                                chosen = Some(item.command.clone());
                                close_now = true;
                            }
                        }
                    });
            }
            ui.add_space(6.0);
            ui.separator();
            ui.label(
                RichText::new(if loc == Locale::Zh {
                    "↑↓ 选择  ·  ↵ 执行  ·  Esc 关闭"
                } else {
                    "↑↓ Select  ·  ↵ Run  ·  Esc Close"
                })
                .small()
                .color(TEXT_MUTED),
            );
        });

    if let Some(cmd) = chosen {
        execute_palette_command(ctrl, cmd);
    }
    if close_now {
        ctrl.show_palette = false;
    }
}

pub fn render_shortcuts_modal(ctrl: &mut GuiController, ctx: &egui::Context) {
    if !ctrl.show_shortcuts_modal {
        return;
    }
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let mut open = ctrl.show_shortcuts_modal;
    egui::Window::new(i18n::t(loc, "shortcuts.title"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(420.0)
        .max_width(420.0)
        .show(ctx, |ui| {
            let rows: &[(&str, &str, &str)] = &[
                ("⌘K", "Open Command Palette", "打开命令面板"),
                ("⌘1", "Go to Tasks", "切换到任务看板"),
                ("⌘2", "Go to Bots & Terminal", "切换到机器人与终端"),
                ("⌘3", "Go to Chat", "切换到对话"),
                ("⌘4", "Go to Global Inbox", "切换到全局收件箱"),
                ("⌘5", "Go to Capabilities (Skills & Prompts)", "切换到能力库"),
                ("⌘,", "Open Settings", "打开设置"),
                ("⌘N", "Quick Create (Task / Project / Asset)", "快速新建（任务/项目/能力）"),
                ("⌘S", "Save Active Editor", "保存当前编辑器"),
                ("⌘R", "Refresh Workspace", "刷新工作区状态"),
                ("⌘/", "Show / Hide Shortcuts", "显示 / 隐藏快捷键"),
                ("Esc", "Close Modal / Cancel Confirmation", "关闭弹窗 / 取消确认"),
            ];
            egui::Grid::new("shortcuts_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    for (key, en, zh) in rows {
                        badge(ui, *key, ACCENT);
                        ui.label(
                            RichText::new(if is_zh { *zh } else { *en }).color(TEXT_SECONDARY),
                        );
                        ui.end_row();
                    }
                });
        });
    ctrl.show_shortcuts_modal = open;
}

/// Safe Quit / Stop Daemon confirmation dialog preventing accidental termination.
/// Returns `Some(stop_daemon)` when the user confirms closing the window.
pub fn render_quit_confirm_modal(ctrl: &mut GuiController, ctx: &egui::Context) -> Option<bool> {
    if !ctrl.show_quit_confirm {
        return None;
    }
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let active_bots = ctrl
        .snapshot
        .bots
        .iter()
        .filter(|b| !matches!(b.state, swarmoo_core::BotState::Done | swarmoo_core::BotState::Error))
        .count();
    let active_runs = ctrl
        .snapshot
        .active_runs
        .iter()
        .filter(|r| {
            matches!(
                r.status,
                swarmoo_core::WorkerRunStatus::Queued | swarmoo_core::WorkerRunStatus::Running
            )
        })
        .count();

    let mut open = ctrl.show_quit_confirm;
    let mut cancelled = false;
    let mut decision: Option<bool> = None;

    egui::Window::new(i18n::t(loc, "quit.title"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(440.0)
        .max_width(440.0)
        .frame(
            Frame::new()
                .fill(BG_ELEVATED)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16)),
        )
        .show(ctx, |ui| {
            let summary = if is_zh {
                format!(
                    "当前有 {} 个运行中的机器人、{} 个进行中的后台任务。",
                    active_bots, active_runs
                )
            } else {
                format!(
                    "Currently running: {} active bot(s), {} active background worker run(s).",
                    active_bots, active_runs
                )
            };
            ui.label(RichText::new(summary).color(TEXT_PRIMARY));
            if active_bots > 0 || active_runs > 0 {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(if is_zh {
                        "停止后台服务会立即中断所有正在运行的机器人和任务。"
                    } else {
                        "Stopping the daemon will terminate all running bots and background worker runs."
                    })
                    .small()
                    .color(WARNING),
                );
            }
            ui.add_space(12.0);
            ui.vertical_centered_justified(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(i18n::t(loc, "quit.keep_running"))
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ACCENT_FILL)
                        .stroke(Stroke::new(1.0, ACCENT))
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    decision = Some(false);
                }
                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(i18n::t(loc, "quit.stop_all"))
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(185, 28, 28))
                        .stroke(Stroke::new(1.0, DANGER))
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    decision = Some(true);
                }
                ui.add_space(6.0);
                if ui.button(i18n::t(loc, "action.cancel")).clicked() {
                    cancelled = true;
                }
            });
            let _ = SUCCESS;
        });

    ctrl.show_quit_confirm = open && !cancelled && decision.is_none();
    decision
}
