use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, CentralPanel, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame,
    Margin, Panel, RichText, Stroke, Visuals,
};
use swarmoo_core::{
    BindingScope, Bot, BotRole, BotState, ConfigPatch, CustomLlmApiConfig, EngineKind,
    FindingAdjudication, InboxCategory, InboxItem, InboxStatus, IpcRequest, JrpgTheme, Locale,
    ModelSlot, PowCommandResult, PowEvidence, ProjectSpec, ResetCardHookConfig, ReviewFinding,
    ReviewSeverity, RiskLane, SafetyMode, SwarmooPaths, TaskExecutionMode, TaskSpec, TaskStatus,
    WorkerRunStatus, i18n as core_i18n,
};

use crate::assets::{JETBRAINS_MONO_BOLD, JETBRAINS_MONO_REGULAR, SpriteAtlas};
use crate::controller::{CloseAction, GuiController, NavTab, SettingsSubTab};
use crate::ipc_bridge::{BridgeMessage, IpcBridge};
use crate::jrpg::{MapRect, SpriteTextureCache, build_map_layout, render_jrpg_map};
use crate::terminal::{DEFAULT_MAX_SCROLLBACK, TerminalCanvasState, render_terminal_canvas};

pub struct SwarmooGuiApp {
    ctrl: GuiController,
    bridge: IpcBridge,
    atlas: SpriteAtlas,
    textures: SpriteTextureCache,
    allow_close_once: bool,
    last_anim_step: f64,
}

impl SwarmooGuiApp {
    pub fn new(cc: &eframe::CreationContext<'_>, paths: SwarmooPaths) -> anyhow::Result<Self> {
        install_embedded_fonts(&cc.egui_ctx);
        apply_swarmoo_theme(&cc.egui_ctx);
        let atlas = SpriteAtlas::load_embedded()?;
        let bridge = IpcBridge::spawn(paths, cc.egui_ctx.clone());
        Ok(Self {
            ctrl: GuiController::new(),
            bridge,
            atlas,
            textures: SpriteTextureCache::default(),
            allow_close_once: false,
            last_anim_step: 0.0,
        })
    }

    fn flush_requests(&mut self) {
        for req in self.ctrl.drain_requests() {
            self.bridge.send(req);
        }
    }

    fn poll_bridge(&mut self) {
        for msg in self.bridge.drain_messages() {
            match msg {
                BridgeMessage::Connected => {
                    self.ctrl.connection_status = "connected".into();
                }
                BridgeMessage::Disconnected(reason) => {
                    self.ctrl.connection_status = format!("offline: {reason}");
                }
                BridgeMessage::Error(err) => {
                    self.ctrl.status_banner = Some(err);
                }
                BridgeMessage::Event(ev) => self.ctrl.apply_event(ev),
                BridgeMessage::Response { request, response } => {
                    self.ctrl.apply_response(request, response);
                }
            }
        }
    }

    fn render_projects_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(core_i18n::t(loc, "nav.projects"));
            ui.add_space(6.0);

            let projects = self.ctrl.snapshot.projects.clone();
            if projects.is_empty() {
                ui.label(
                    RichText::new("No projects yet. Create one below to get started.")
                        .color(Color32::from_rgb(148, 163, 184)),
                );
            } else {
                for proj in projects {
                    let selected = self.ctrl.selected_project_id.as_deref() == Some(proj.id.as_str());
                    let bot_count = self
                        .ctrl
                        .snapshot
                        .bots
                        .iter()
                        .filter(|b| b.project_id == proj.id)
                        .count();
                    card_frame(selected).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let title = RichText::new(&proj.name).strong().size(15.0);
                            if ui.selectable_label(selected, title).clicked() {
                                self.ctrl.select_project(proj.id.clone());
                            }
                            let count_lbl = format_bot_count(loc, bot_count);
                            badge(ui, count_lbl, Color32::from_rgb(52, 211, 153));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .button(
                                        RichText::new(core_i18n::t(loc, "action.delete"))
                                            .color(Color32::from_rgb(248, 113, 113)),
                                    )
                                    .clicked()
                                {
                                    self.ctrl.delete_project(proj.id.clone());
                                }
                                if ui.button(core_i18n::t(loc, "projects.open")).clicked() {
                                    self.ctrl.select_project(proj.id.clone());
                                    self.ctrl.on_tab_selected(NavTab::Bots);
                                }
                            });
                        });
                        ui.label(
                            RichText::new(format!(
                                "{}   ·   {} · {:?}",
                                proj.primary_repo_path.display(),
                                core_i18n::theme_label(loc, proj.jrpg_theme),
                                proj.safety_mode
                            ))
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                        );
                    });
                    ui.add_space(4.0);
                }
            }

            ui.add_space(10.0);
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(core_i18n::t(loc, "projects.new")).strong().size(14.0));
                ui.add_space(6.0);
                egui::Grid::new("new_project_grid")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(core_i18n::t(loc, "projects.repo_path"));
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ctrl.drafts.proj_repo)
                                    .desired_width(420.0)
                                    .hint_text("/Users/.../project"),
                            );
                            if ui.button(core_i18n::t(loc, "action.browse")).clicked()
                                && let Some(dir) = rfd::FileDialog::new().pick_folder()
                            {
                                if self.ctrl.drafts.proj_name.trim().is_empty()
                                    && let Some(base) = dir.file_name().and_then(|n| n.to_str())
                                {
                                    self.ctrl.drafts.proj_name = base.to_string();
                                }
                                self.ctrl.drafts.proj_repo = dir.display().to_string();
                            }
                        });
                        ui.end_row();

                        ui.label(core_i18n::t(loc, "projects.name"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.proj_name)
                                .desired_width(240.0)
                                .hint_text("my-project"),
                        );
                        ui.end_row();
                    });

                ui.add_space(4.0);
                egui::CollapsingHeader::new(core_i18n::t(loc, "ui.advanced"))
                    .id_salt("new_project_advanced")
                    .default_open(false)
                    .show(ui, |ui| {
                        egui::Grid::new("new_project_adv_grid")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(core_i18n::t(loc, "projects.theme"));
                                let theme = self
                                    .ctrl
                                    .drafts
                                    .proj_theme
                                    .get_or_insert(JrpgTheme::Office);
                                ui.horizontal(|ui| {
                                    for t in [
                                        JrpgTheme::HeroesDemonLord,
                                        JrpgTheme::Office,
                                        JrpgTheme::Classroom,
                                    ] {
                                        ui.selectable_value(
                                            theme,
                                            t,
                                            core_i18n::theme_label(loc, t),
                                        );
                                    }
                                });
                                ui.end_row();

                                ui.label(core_i18n::t(loc, "projects.safety"));
                                let safety = self
                                    .ctrl
                                    .drafts
                                    .proj_safety
                                    .get_or_insert(SafetyMode::Tiered);
                                ui.horizontal(|ui| {
                                    ui.selectable_value(safety, SafetyMode::Tiered, "Tiered");
                                    ui.selectable_value(safety, SafetyMode::Yolo, "Yolo");
                                });
                                ui.end_row();
                            });
                        ui.checkbox(
                            &mut self.ctrl.drafts.proj_spawn_admin,
                            "Spawn resident Admin Bot (optional)",
                        );
                    });

                ui.add_space(6.0);
                let theme_val = self.ctrl.drafts.proj_theme.unwrap_or(JrpgTheme::Office);
                let safety_val = self.ctrl.drafts.proj_safety.unwrap_or(SafetyMode::Tiered);
                let can_create = !self.ctrl.drafts.proj_name.trim().is_empty()
                    && !self.ctrl.drafts.proj_repo.trim().is_empty();
                if ui
                    .add_enabled(
                        can_create,
                        accent_button_if(core_i18n::t(loc, "action.create"), can_create),
                    )
                    .clicked()
                {
                    let name = std::mem::take(&mut self.ctrl.drafts.proj_name)
                        .trim()
                        .to_string();
                    let repo = PathBuf::from(self.ctrl.drafts.proj_repo.trim());
                    let spawn_admin = self.ctrl.drafts.proj_spawn_admin;
                    self.ctrl.drafts.proj_repo.clear();
                    self.ctrl.drafts.proj_spawn_admin = false;
                    self.ctrl.upsert_project(ProjectSpec {
                        id: None,
                        name,
                        primary_repo_path: repo,
                        readonly_repos: vec![],
                        safety_mode: safety_val,
                        jrpg_theme: theme_val,
                        template_source: None,
                        config_json: None,
                        spawn_admin,
                    });
                }
            });

            if let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone()) {
                ui.add_space(10.0);
                ui.label(RichText::new("Project Capabilities & Context").strong());
                crate::capabilities_view::render_binding_chips_bar(
                    &mut self.ctrl,
                    ui,
                    BindingScope::Project(pid.clone()),
                    &pid,
                );
            }

            ui.add_space(10.0);
            egui::CollapsingHeader::new("Project Template ZIP (Export / Import)")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("ZIP:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.template_path)
                                .desired_width(340.0)
                                .hint_text("/path/to/template.zip"),
                        );
                        if ui.button(core_i18n::t(loc, "action.browse")).clicked()
                            && let Some(file) = rfd::FileDialog::new().pick_file()
                        {
                            self.ctrl.drafts.template_path = file.display().to_string();
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button(core_i18n::t(loc, "action.export")).clicked()
                            && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
                            && !self.ctrl.drafts.template_path.trim().is_empty()
                        {
                            self.ctrl.export_template(
                                pid,
                                PathBuf::from(self.ctrl.drafts.template_path.trim()),
                            );
                        }
                        ui.label("Target Repo:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.template_repo)
                                .desired_width(240.0)
                                .hint_text("/path/to/repo"),
                        );
                        if ui.button(core_i18n::t(loc, "action.import")).clicked()
                            && !self.ctrl.drafts.template_path.trim().is_empty()
                            && !self.ctrl.drafts.template_repo.trim().is_empty()
                        {
                            self.ctrl.import_template(
                                PathBuf::from(self.ctrl.drafts.template_path.trim()),
                                PathBuf::from(self.ctrl.drafts.template_repo.trim()),
                            );
                        }
                    });
                });
        });
    }

    fn render_bots_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        let active_proj = self.ctrl.active_project().cloned();

        // Header bar with scene toggle & theme switchers.
        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.bots"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_lbl = if self.ctrl.show_scene {
                    core_i18n::t(loc, "bots.scene_hide")
                } else {
                    core_i18n::t(loc, "bots.scene_show")
                };
                if ui.button(toggle_lbl).clicked() {
                    self.ctrl.show_scene = !self.ctrl.show_scene;
                }
                if self.ctrl.show_scene {
                    let cur_theme = self.ctrl.active_theme();
                    for t in [
                        JrpgTheme::Classroom,
                        JrpgTheme::Office,
                        JrpgTheme::HeroesDemonLord,
                    ] {
                        if ui
                            .selectable_label(cur_theme == t, theme_short(loc, t))
                            .clicked()
                        {
                            self.ctrl.set_project_theme(t);
                        }
                    }
                }
            });
        });

        let bots = self.ctrl.active_project_bots();

        // Collapsible JRPG collaboration scene.
        if self.ctrl.show_scene {
            let map_w = ui.available_width().max(260.0);
            let map_h = 204.0;
            let (map_rect_egui, _) =
                ui.allocate_exact_size(egui::Vec2::new(map_w, map_h), egui::Sense::hover());
            let bubbles = self.ctrl.bubble_messages();
            let layout = build_map_layout(
                self.ctrl.active_theme(),
                MapRect {
                    x: map_rect_egui.min.x,
                    y: map_rect_egui.min.y,
                    w: map_rect_egui.width(),
                    h: map_rect_egui.height(),
                },
                &bots,
                &bubbles,
                self.ctrl.selected_bot_id.as_deref(),
                self.ctrl.anim_tick,
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(map_rect_egui));
            if let Some(hit) =
                render_jrpg_map(&mut child, &self.atlas, &mut self.textures, &layout, loc)
            {
                self.ctrl.apply_map_hit(hit);
            }
            ui.add_space(4.0);
        }

        // Clean Spawn Bot toolbar (power-user options tucked behind Advanced toggle).
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut engine_val = *self.ctrl.drafts.bot_engine.get_or_insert(EngineKind::Codex);
            let mut role_val = *self.ctrl.drafts.bot_role.get_or_insert(BotRole::Worker);
            let prev_role = role_val;
            let mut slot_val = *self
                .ctrl
                .drafts
                .bot_slot
                .get_or_insert(role_val.default_model_slot());

            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.ctrl.drafts.bot_nickname)
                        .desired_width(120.0)
                        .hint_text(core_i18n::t(loc, "bots.nickname")),
                );
                egui::ComboBox::from_id_salt("bot_engine")
                    .width(120.0)
                    .selected_text(engine_display(engine_val))
                    .show_ui(ui, |ui| {
                        for e in [
                            EngineKind::Codex,
                            EngineKind::ClaudeCode,
                            EngineKind::Agy,
                            EngineKind::OpenCode,
                            EngineKind::Pi,
                            EngineKind::DshTui,
                        ] {
                            ui.selectable_value(&mut engine_val, e, engine_display(e));
                        }
                    });
                egui::ComboBox::from_id_salt("bot_role")
                    .width(96.0)
                    .selected_text(format!("{role_val:?}"))
                    .show_ui(ui, |ui| {
                        for r in [
                            BotRole::Worker,
                            BotRole::Planner,
                            BotRole::Reviewer,
                            BotRole::Admin,
                        ] {
                            ui.selectable_value(&mut role_val, r, format!("{r:?}"));
                        }
                    });
                if role_val != prev_role {
                    slot_val = role_val.default_model_slot();
                    self.ctrl.drafts.bot_bare_profile = role_val.default_bare_profile();
                }
                let has_proj = active_proj.is_some();
                if ui
                    .add_enabled(
                        has_proj,
                        accent_button_if(
                            format!("+ {}", core_i18n::t(loc, "action.spawn")),
                            has_proj,
                        ),
                    )
                    .clicked()
                    && let Some(pid) = active_proj.as_ref().map(|p| p.id.clone())
                {
                    self.ctrl
                        .quick_spawn_bot(pid, engine_val, role_val, slot_val);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let adv_lbl = if self.ctrl.drafts.bot_show_advanced {
                        format!("▾ {}", core_i18n::t(loc, "ui.advanced"))
                    } else {
                        format!("▸ {}", core_i18n::t(loc, "ui.advanced"))
                    };
                    if ui
                        .selectable_label(self.ctrl.drafts.bot_show_advanced, adv_lbl)
                        .clicked()
                    {
                        self.ctrl.drafts.bot_show_advanced = !self.ctrl.drafts.bot_show_advanced;
                    }
                });
            });

            if self.ctrl.drafts.bot_show_advanced {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Slot:")
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    egui::ComboBox::from_id_salt("bot_slot")
                        .width(104.0)
                        .selected_text(format!("{slot_val:?}"))
                        .show_ui(ui, |ui| {
                            for s in [
                                ModelSlot::Coder,
                                ModelSlot::Planner,
                                ModelSlot::Reviewer,
                                ModelSlot::AutomationSummarizer,
                            ] {
                                ui.selectable_value(&mut slot_val, s, format!("{s:?}"));
                            }
                        });
                    ui.checkbox(
                        &mut self.ctrl.drafts.bot_bare_profile,
                        core_i18n::t(loc, "bots.bare_profile"),
                    );
                    ui.checkbox(
                        &mut self.ctrl.drafts.bot_mcp,
                        core_i18n::t(loc, "bots.mcp"),
                    );
                    if let Some(pid) = active_proj.as_ref().map(|p| p.id.clone())
                        && ui.small_button("Preview Effective Context").clicked()
                    {
                        self.ctrl.preview_capabilities(
                            pid,
                            role_val,
                            self.ctrl.selected_bot_id.clone(),
                            None,
                        );
                    }
                });
                if let Some(pid) = active_proj.as_ref().map(|p| p.id.clone()) {
                    crate::capabilities_view::render_binding_chips_bar(
                        &mut self.ctrl,
                        ui,
                        BindingScope::Role(role_val),
                        &pid,
                    );
                }
            }

            self.ctrl.drafts.bot_engine = Some(engine_val);
            self.ctrl.drafts.bot_role = Some(role_val);
            self.ctrl.drafts.bot_slot = Some(slot_val);
        });

        ui.add_space(4.0);

        // Bot selector tabs + lifecycle controls.
        let selected_bot = self
            .ctrl
            .selected_bot_id
            .as_deref()
            .and_then(|id| bots.iter().find(|b| b.id == id))
            .cloned();

        ui.horizontal_wrapped(|ui| {
            for bot in &bots {
                let is_sel = self.ctrl.selected_bot_id.as_deref() == Some(bot.id.as_str());
                let dot_color = state_color(bot.state);
                let expr_tex = self.textures.get_or_load(
                    ui.ctx(),
                    &self.atlas,
                    self.atlas.expression_icon(bot.state),
                );
                let label = format!(
                    "{} [{} · {}]",
                    bot.nickname,
                    engine_short(bot.engine),
                    core_i18n::bot_state_label(loc, bot.state)
                );
                let rich = RichText::new(label).color(if is_sel {
                    Color32::WHITE
                } else {
                    dot_color
                });
                let btn = egui::Button::image_and_text(
                    egui::Image::new((expr_tex.id(), egui::Vec2::splat(16.0))),
                    rich,
                )
                .selected(is_sel);
                if ui.add(btn).clicked() {
                    self.ctrl.selected_bot_id = Some(bot.id.clone());
                    self.ctrl.enqueue(IpcRequest::PtyAttach {
                        bot_id: bot.id.clone(),
                        cols: 100,
                        rows: 30,
                    });
                }
            }

            if let Some(bot) = &selected_bot {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(
                            RichText::new(core_i18n::t(loc, "action.delete"))
                                .color(Color32::from_rgb(248, 113, 113)),
                        )
                        .clicked()
                    {
                        self.ctrl.delete_bot(bot.id.clone());
                    }
                    if ui.button(core_i18n::t(loc, "action.teardown")).clicked() {
                        self.ctrl.teardown_bot(bot.id.clone());
                    }
                    if ui.button(core_i18n::t(loc, "action.ctrl_c")).clicked() {
                        self.ctrl.enqueue(IpcRequest::PtyInput {
                            bot_id: bot.id.clone(),
                            bytes: vec![0x03],
                        });
                    }
                    if ui
                        .button(
                            RichText::new(core_i18n::t(loc, "action.restart"))
                                .color(Color32::from_rgb(96, 165, 250)),
                        )
                        .clicked()
                    {
                        self.ctrl.restart_bot(bot.id.clone());
                    }
                });
            }
        });

        // Stopped/Error actionable notice above terminal (toolbar above provides Restart).
        if let Some(bot) = &selected_bot
            && matches!(bot.state, BotState::Done | BotState::Error)
        {
            Frame::new()
                .fill(Color32::from_rgb(56, 36, 22))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(format!(
                            "Bot '{}' ({}) is {:?} — click {} above to launch a live CLI session.",
                            bot.nickname,
                            engine_display(bot.engine),
                            bot.state,
                            core_i18n::t(loc, "action.restart")
                        ))
                        .color(Color32::from_rgb(253, 224, 71)),
                    );
                });
        }

        ui.add_space(4.0);

        if let Some(bot_id) = self.ctrl.selected_bot_id.clone() {
            let term = self
                .ctrl
                .terminals
                .entry(bot_id.clone())
                .or_insert_with(|| TerminalCanvasState::new(100, 30, DEFAULT_MAX_SCROLLBACK));
            let out = render_terminal_canvas(ui, term, 13.5);
            if let Some((cols, rows)) = out.resized {
                self.ctrl.enqueue(IpcRequest::PtyResize {
                    bot_id: bot_id.clone(),
                    cols,
                    rows,
                });
            }
            if !out.bytes_to_send.is_empty() {
                self.ctrl.enqueue(IpcRequest::PtyInput {
                    bot_id,
                    bytes: out.bytes_to_send,
                });
            }
        } else {
            card_frame(false).show(ui, |ui| {
                ui.label(
                    RichText::new(
                        "No Bot selected. Create a Project first or click '+ Spawn Bot' above to launch Codex, Claude Code, or AGY.",
                    )
                    .color(Color32::from_rgb(148, 163, 184)),
                );
            });
        }
    }

    fn render_chat_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        let bots = self.ctrl.active_project_bots();
        let active_pid = self.ctrl.active_project().map(|p| p.id.clone());

        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.chat"));
            if let Some(proj) = self.ctrl.active_project() {
                badge(ui, &proj.name, Color32::from_rgb(59, 130, 246));
            }
            ui.separator();
            if ui
                .selectable_label(self.ctrl.selected_channel_id == "main", "#main")
                .clicked()
            {
                self.ctrl.select_chat_channel("main");
            }
            let pid_ref = active_pid.as_deref();
            for task in self
                .ctrl
                .snapshot
                .tasks
                .iter()
                .filter(|t| pid_ref.is_none_or(|p| t.project_id == p))
                .cloned()
                .collect::<Vec<_>>()
            {
                let ch = format!("swarm:{}", task.id);
                let short = format!("#{}", task.title.chars().take(18).collect::<String>());
                if ui
                    .selectable_label(self.ctrl.selected_channel_id == ch, short)
                    .clicked()
                {
                    self.ctrl.select_chat_channel(ch);
                }
            }
        });
        ui.separator();

        // Reserve exact vertical height so @mention chips + composer stay anchored at the bottom.
        let feed_h = (ui.available_height() - 84.0).max(140.0);
        let (_, feed_rect) = ui.allocate_space(egui::vec2(ui.available_width(), feed_h));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(feed_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
            |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(feed_h)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let msgs: Vec<_> = self
                            .ctrl
                            .chat_messages
                            .iter()
                            .filter(|m| {
                                m.channel_id == self.ctrl.selected_channel_id
                                    && active_pid
                                        .as_deref()
                                        .is_none_or(|pid| m.project_id == pid)
                            })
                            .cloned()
                            .collect();

                        if msgs.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(
                                    "No messages in this channel yet. Mention @all or @BotName below to collaborate with your Bots.",
                                )
                                .color(Color32::from_rgb(148, 163, 184)),
                            );
                        } else {
                            for msg in msgs {
                                let (sender_name, sender_color) = if msg.sender_bot_id == "human" {
                                    ("Human ★".to_string(), Color32::from_rgb(250, 204, 21))
                                } else if msg.sender_bot_id == "daemon" {
                                    ("Swarmoo".to_string(), Color32::from_rgb(148, 163, 184))
                                } else if let Some(b) =
                                    bots.iter().find(|b| b.id == msg.sender_bot_id)
                                {
                                    (
                                        format!("{} [{}]", b.nickname, engine_short(b.engine)),
                                        engine_color(b.engine),
                                    )
                                } else {
                                    (msg.sender_bot_id.clone(), Color32::from_rgb(96, 165, 250))
                                };

                                card_frame(msg.sender_bot_id == "human").show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(sender_name).strong().color(sender_color),
                                        );
                                        ui.label(
                                            RichText::new(format_ts(msg.created_at))
                                                .small()
                                                .color(Color32::from_rgb(120, 134, 152)),
                                        );
                                    });
                                    ui.label(
                                        RichText::new(&msg.content)
                                            .color(Color32::from_rgb(230, 237, 243)),
                                    );
                                });
                                ui.add_space(4.0);
                            }
                        }
                    });
            },
        );

        ui.separator();
        // Quick @mention chips.
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Mention:")
                    .small()
                    .color(Color32::from_rgb(148, 163, 184)),
            );
            if ui.small_button("@all").clicked() {
                append_mention(&mut self.ctrl.drafts.chat_input, "@all");
            }
            for bot in &bots {
                let chip = format!("@{}", bot.nickname);
                if ui.small_button(&chip).clicked() {
                    append_mention(&mut self.ctrl.drafts.chat_input, &chip);
                }
            }
        });

        ui.horizontal(|ui| {
            let input_w = (ui.available_width() - 96.0).max(160.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.ctrl.drafts.chat_input)
                    .desired_width(input_w)
                    .hint_text(core_i18n::t(loc, "chat.placeholder")),
            );
            let can_send =
                !self.ctrl.drafts.chat_input.trim().is_empty() && active_pid.is_some();
            let enter_pressed =
                resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let send_clicked = ui
                .add_enabled(
                    can_send,
                    accent_button_if(core_i18n::t(loc, "action.send"), can_send),
                )
                .clicked();
            if (enter_pressed || send_clicked)
                && !self.ctrl.drafts.chat_input.trim().is_empty()
                && let Some(pid) = active_pid
            {
                let content = std::mem::take(&mut self.ctrl.drafts.chat_input)
                    .trim()
                    .to_string();
                self.ctrl.post_chat(pid, content);
                resp.request_focus();
            }
        });
    }

    fn render_inbox_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        let all_bots = self.ctrl.snapshot.bots.clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(core_i18n::t(loc, "nav.inbox"));
                let folded = self.ctrl.folded_inbox_count();
                if folded > 0 {
                    badge(
                        ui,
                        format!("{}: {}", core_i18n::t(loc, "inbox.folded"), folded),
                        Color32::from_rgb(100, 116, 139),
                    );
                }
            });
            ui.add_space(6.0);

            let all_items: Vec<_> = self.ctrl.visible_user_inbox().into_iter().cloned().collect();
            let pending: Vec<_> = all_items
                .iter()
                .filter(|i| i.status == InboxStatus::Pending)
                .cloned()
                .collect();
            let resolved: Vec<_> = all_items
                .iter()
                .filter(|i| i.status != InboxStatus::Pending)
                .cloned()
                .collect();

            if pending.is_empty() {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(core_i18n::t(loc, "inbox.empty"))
                            .color(Color32::from_rgb(52, 211, 153)),
                    );
                });
            } else {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} ({})",
                            core_i18n::t(loc, "inbox.action_required"),
                            pending.len()
                        ))
                        .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.inbox_note)
                                .desired_width(260.0)
                                .hint_text("Optional note..."),
                        );
                    });
                });
                ui.add_space(4.0);

                let note = (!self.ctrl.drafts.inbox_note.trim().is_empty())
                    .then(|| self.ctrl.drafts.inbox_note.trim().to_string());

                for item in pending {
                    let cat_col = match item.category {
                        InboxCategory::Approval => Color32::from_rgb(245, 158, 11),
                        InboxCategory::Blocker => Color32::from_rgb(248, 113, 113),
                        InboxCategory::Decision => Color32::from_rgb(56, 189, 248),
                        InboxCategory::Deliverable => Color32::from_rgb(52, 211, 153),
                        _ => Color32::from_rgb(148, 163, 184),
                    };
                    let (headline, bot_ref) = format_inbox_summary(&item, &all_bots);
                    card_frame(true).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            badge(ui, format!("{:?}", item.category), cat_col);
                            ui.label(
                                RichText::new(&headline)
                                    .strong()
                                    .color(Color32::from_rgb(230, 237, 243)),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format_ts(item.created_at))
                                        .small()
                                        .color(Color32::from_rgb(120, 134, 152)),
                                );
                            });
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if item.category == InboxCategory::Approval {
                                if ui
                                    .add(accent_button(core_i18n::t(loc, "action.approve")))
                                    .clicked()
                                {
                                    self.ctrl.resolve_inbox(&item.id, true, note.clone());
                                }
                                if ui.button(core_i18n::t(loc, "action.reject")).clicked() {
                                    self.ctrl.resolve_inbox(&item.id, false, note.clone());
                                }
                            } else {
                                if ui
                                    .add(accent_button(core_i18n::t(loc, "action.resolve")))
                                    .clicked()
                                {
                                    self.ctrl.resolve_inbox(&item.id, true, note.clone());
                                }
                                if let Some(bid) = &bot_ref
                                    && ui.button(core_i18n::t(loc, "action.restart")).clicked()
                                {
                                    self.ctrl.restart_bot(bid.clone());
                                    self.ctrl.resolve_inbox(&item.id, true, note.clone());
                                }
                            }
                        });
                        egui::CollapsingHeader::new(core_i18n::t(loc, "ui.details"))
                            .id_salt(format!("inbox_detail_{}", item.id))
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(pretty_json_or_raw(&item.payload_json))
                                        .monospace()
                                        .small()
                                        .color(Color32::from_rgb(148, 163, 184)),
                                );
                                if let Some(pow) = &item.pow_evidence_json {
                                    ui.separator();
                                    ui.label(
                                        RichText::new(pretty_json_or_raw(pow))
                                            .monospace()
                                            .small()
                                            .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                }
                            });
                    });
                    ui.add_space(4.0);
                }
            }

            if !resolved.is_empty() {
                ui.add_space(8.0);
                egui::CollapsingHeader::new(format!(
                    "{} ({})",
                    core_i18n::t(loc, "inbox.resolved_history"),
                    resolved.len()
                ))
                .default_open(false)
                .show(ui, |ui| {
                    for item in resolved {
                        let (headline, _) = format_inbox_summary(&item, &all_bots);
                        card_frame(false).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                badge(
                                    ui,
                                    format!("{:?}", item.category),
                                    Color32::from_rgb(100, 116, 139),
                                );
                                badge(
                                    ui,
                                    format!("{:?}", item.status),
                                    Color32::from_rgb(52, 211, 153),
                                );
                                ui.label(headline);
                            });
                        });
                        ui.add_space(3.0);
                    }
                });
            }
        });
    }

    fn render_kanban_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.kanban"));
            ui.separator();
            ui.selectable_value(
                &mut self.ctrl.drafts.bb_subtab,
                0,
                core_i18n::t(loc, "kanban.board"),
            );
            if ui
                .selectable_value(
                    &mut self.ctrl.drafts.bb_subtab,
                    1,
                    core_i18n::t(loc, "kanban.blackboard"),
                )
                .clicked()
            {
                let ns = self.ctrl.drafts.bb_namespace.clone();
                if !ns.is_empty() {
                    self.ctrl.list_bb(ns);
                }
            }
        });
        ui.separator();

        if self.ctrl.drafts.bb_subtab == 0 {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Risk Lane:").small());
                ui.selectable_value(&mut self.ctrl.kanban_lane_filter, None, "All");
                ui.selectable_value(
                    &mut self.ctrl.kanban_lane_filter,
                    Some(RiskLane::Fast),
                    "Fast",
                );
                ui.selectable_value(
                    &mut self.ctrl.kanban_lane_filter,
                    Some(RiskLane::Standard),
                    "Standard",
                );
                ui.selectable_value(
                    &mut self.ctrl.kanban_lane_filter,
                    Some(RiskLane::Full),
                    "Full",
                );
            });
            ui.add_space(4.0);

            // Clean 4-column board grouping all 10 scheduler statuses.
            let (todo, in_prog, review, done) = {
                let cols = self.ctrl.kanban_columns();
                let mut todo: Vec<_> = cols.pending.into_iter().cloned().collect();
                todo.extend(cols.blocked.into_iter().cloned());
                todo.extend(cols.escalated.into_iter().cloned());
                let mut in_prog: Vec<_> = cols.in_progress.into_iter().cloned().collect();
                in_prog.extend(cols.ratcheting.into_iter().cloned());
                let mut review: Vec<_> = cols.ready_for_review.into_iter().cloned().collect();
                review.extend(cols.reviewing.into_iter().cloned());
                review.extend(cols.race_judging.into_iter().cloned());
                review.extend(cols.rework.into_iter().cloned());
                let done: Vec<_> = cols.done.into_iter().cloned().collect();
                (todo, in_prog, review, done)
            };
            let columns = [
                ("To Do", todo),
                ("In Progress", in_prog),
                ("Review", review),
                ("Done", done),
            ];
            let col_w = ((ui.available_width() - 128.0) / 4.0).clamp(160.0, 260.0);
            egui::ScrollArea::horizontal()
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        for (name, tasks) in columns {
                            card_frame(false).show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_min_width(col_w);
                                    ui.set_max_width(col_w);
                                    ui.label(
                                        RichText::new(format!("{name} ({})", tasks.len())).strong(),
                                    );
                                    ui.separator();
                                    if tasks.is_empty() {
                                        ui.label(
                                            RichText::new("—")
                                                .small()
                                                .color(Color32::from_rgb(100, 116, 139)),
                                        );
                                    }
                                    for t in tasks {
                                        let sel = self.ctrl.selected_task_id.as_deref()
                                            == Some(t.id.as_str());
                                        ui.horizontal_wrapped(|ui| {
                                            if ui.selectable_label(sel, &t.title).clicked() {
                                                self.ctrl.selected_task_id = Some(t.id.clone());
                                            }
                                            let lane_color = match t.lane {
                                                RiskLane::Fast => Color32::from_rgb(52, 211, 153),
                                                RiskLane::Standard => {
                                                    Color32::from_rgb(96, 165, 250)
                                                }
                                                RiskLane::Full => Color32::from_rgb(192, 132, 252),
                                            };
                                            badge(ui, format!("{:?}", t.lane), lane_color);
                                            if t.execution_mode == TaskExecutionMode::Race {
                                                badge(ui, "Race", Color32::from_rgb(244, 114, 182));
                                            }
                                            if matches!(
                                                t.status,
                                                TaskStatus::Blocked | TaskStatus::Escalated
                                            ) {
                                                badge(
                                                    ui,
                                                    format!("{:?}", t.status),
                                                    Color32::from_rgb(248, 113, 113),
                                                );
                                            } else if matches!(
                                                t.status,
                                                TaskStatus::Rework
                                                    | TaskStatus::Ratcheting
                                                    | TaskStatus::Reviewing
                                                    | TaskStatus::RaceJudging
                                            ) {
                                                badge(
                                                    ui,
                                                    format!("{:?}", t.status),
                                                    Color32::from_rgb(245, 158, 11),
                                                );
                                            }
                                        });
                                    }
                                });
                            });
                        }
                    });
                });

            ui.add_space(8.0);
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label("New Task:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.ctrl.drafts.task_title)
                            .desired_width(260.0)
                            .hint_text("Task title..."),
                    );
                    egui::ComboBox::from_id_salt("task_lane_sel")
                        .width(86.0)
                        .selected_text(format!("{:?}", self.ctrl.drafts.task_lane))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.ctrl.drafts.task_lane,
                                RiskLane::Fast,
                                "Fast",
                            );
                            ui.selectable_value(
                                &mut self.ctrl.drafts.task_lane,
                                RiskLane::Standard,
                                "Standard",
                            );
                            ui.selectable_value(
                                &mut self.ctrl.drafts.task_lane,
                                RiskLane::Full,
                                "Full",
                            );
                        });
                    if self.ctrl.drafts.task_lane == RiskLane::Full {
                        let mut is_race =
                            self.ctrl.drafts.task_execution_mode == TaskExecutionMode::Race;
                        if ui.checkbox(&mut is_race, "Race (2 Engines)").changed() {
                            self.ctrl.drafts.task_execution_mode = if is_race {
                                TaskExecutionMode::Race
                            } else {
                                TaskExecutionMode::Single
                            };
                        }
                    } else {
                        self.ctrl.drafts.task_execution_mode = TaskExecutionMode::Single;
                    }
                    let can_add = !self.ctrl.drafts.task_title.trim().is_empty()
                        && self.ctrl.active_project().is_some();
                    if ui
                        .add_enabled(can_add, accent_button_if("Add Task", can_add))
                        .clicked()
                        && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
                    {
                        let title = std::mem::take(&mut self.ctrl.drafts.task_title)
                            .trim()
                            .to_string();
                        let description = std::mem::take(&mut self.ctrl.drafts.task_description);
                        let scope_raw = self.ctrl.drafts.task_scope.trim().to_string();
                        let spec_raw = self.ctrl.drafts.task_spec_key.trim().to_string();
                        self.ctrl.upsert_task(TaskSpec {
                            id: None,
                            project_id: pid,
                            swarm_id: None,
                            title,
                            description,
                            deps: crate::controller::parse_csv(&self.ctrl.drafts.task_deps),
                            lane: self.ctrl.drafts.task_lane,
                            execution_mode: self.ctrl.drafts.task_execution_mode,
                            scope: (!scope_raw.is_empty()).then_some(scope_raw),
                            write_allowlist: crate::controller::parse_csv(
                                &self.ctrl.drafts.task_write_allowlist,
                            ),
                            scenarios: crate::controller::parse_csv(
                                &self.ctrl.drafts.task_scenarios,
                            ),
                            prompt_override: None,
                            skill_ops: vec![],
                            ratchets: vec![],
                            spec_key: (!spec_raw.is_empty()).then_some(spec_raw),
                            race_engines: vec![],
                            assignee_bot_id: None,
                            actor_id: None,
                            branch: None,
                            status: Some(TaskStatus::Pending),
                        });
                    }
                });
                egui::CollapsingHeader::new(core_i18n::t(loc, "ui.advanced"))
                    .id_salt("task_composer_adv")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Scope:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ctrl.drafts.task_scope)
                                    .desired_width(120.0)
                                    .hint_text("repo-root"),
                            );
                            ui.label("Allowlist:");
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.ctrl.drafts.task_write_allowlist,
                                )
                                .desired_width(200.0)
                                .hint_text("src/**, docs/**"),
                            );
                            ui.label("Deps:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ctrl.drafts.task_deps)
                                    .desired_width(140.0)
                                    .hint_text("t-1, t-2"),
                            );
                            ui.label("Scenarios:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.ctrl.drafts.task_scenarios)
                                    .desired_width(150.0)
                                    .hint_text("feature-standard"),
                            );
                            if self.ctrl.drafts.task_lane == RiskLane::Full {
                                ui.label("Spec Key:");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.ctrl.drafts.task_spec_key,
                                    )
                                    .desired_width(150.0)
                                    .hint_text("spec/change-1"),
                                );
                            }
                        });
                    });
            });

            if let Some(tid) = self.ctrl.selected_task_id.clone() {
                let task_meta = self
                    .ctrl
                    .snapshot
                    .tasks
                    .iter()
                    .find(|t| t.id == tid)
                    .cloned();
                let title = task_meta
                    .as_ref()
                    .map(|t| t.title.clone())
                    .unwrap_or_else(|| tid.clone());
                ui.add_space(6.0);
                card_frame(true).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&title).strong());
                        if let Some(t) = &task_meta {
                            badge(ui, format!("{:?}", t.status), Color32::from_rgb(56, 189, 248));
                            badge(ui, format!("{:?}", t.lane), Color32::from_rgb(167, 139, 250));
                        }
                        if ui.small_button("Run Ratchets").clicked() {
                            self.ctrl.run_task_ratchets(tid.clone());
                        }
                        if let Some(t) = &task_meta
                            && ui.small_button("Preview Context").clicked()
                        {
                            self.ctrl.preview_capabilities(
                                t.project_id.clone(),
                                BotRole::Worker,
                                None,
                                None,
                            );
                        }
                    });

                    // DAG dependency chips.
                    if let Some(t) = &task_meta
                        && !t.deps.is_empty()
                    {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Depends on:").small());
                            for dep in &t.deps {
                                if ui.small_button(dep).clicked() {
                                    self.ctrl.selected_task_id = Some(dep.clone());
                                }
                            }
                        });
                    }

                    // Active & historical Worker Runs for this task.
                    let runs: Vec<_> = self
                        .ctrl
                        .snapshot
                        .active_runs
                        .iter()
                        .filter(|r| r.task_id == tid)
                        .cloned()
                        .collect();
                    if !runs.is_empty() {
                        ui.separator();
                        ui.label(RichText::new(format!("Worker Runs ({})", runs.len())).strong());
                        for run in runs {
                            ui.horizontal_wrapped(|ui| {
                                badge(
                                    ui,
                                    format!("{:?}", run.role),
                                    Color32::from_rgb(96, 165, 250),
                                );
                                badge(
                                    ui,
                                    engine_short(run.engine),
                                    Color32::from_rgb(148, 163, 184),
                                );
                                badge(
                                    ui,
                                    format!("{:?}", run.status),
                                    match run.status {
                                        WorkerRunStatus::Succeeded => {
                                            Color32::from_rgb(52, 211, 153)
                                        }
                                        WorkerRunStatus::Failed
                                        | WorkerRunStatus::TimedOut
                                        | WorkerRunStatus::Cancelled => {
                                            Color32::from_rgb(248, 113, 113)
                                        }
                                        _ => Color32::from_rgb(56, 189, 248),
                                    },
                                );
                                if let Some(sid) = &run.cli_session_id {
                                    ui.label(RichText::new(format!("session:{sid}")).small());
                                }
                                if ui.small_button("Terminal").clicked() {
                                    self.ctrl.attach_worker_terminal(run.id.clone(), 100, 24);
                                }
                                if matches!(
                                    run.status,
                                    WorkerRunStatus::Queued | WorkerRunStatus::Running
                                ) && ui.small_button("Cancel").clicked()
                                {
                                    self.ctrl.cancel_worker_run(run.id.clone());
                                }
                            });
                        }
                    }

                    // Read-only Worker Run terminal drawer (input/resize ignored).
                    if let Some(attached_id) = self.ctrl.attached_run_id.clone()
                        && let Some(term) = self.ctrl.worker_terminals.get_mut(&attached_id)
                    {
                        ui.separator();
                        ui.horizontal(|ui| {
                            badge(
                                ui,
                                format!("Read-Only Worker Terminal: {attached_id}"),
                                Color32::from_rgb(56, 189, 248),
                            );
                            if ui.small_button("Close").clicked() {
                                self.ctrl.attached_run_id = None;
                            }
                        });
                        let _ignored = render_terminal_canvas(ui, term, 12.0);
                    }

                    // Daemon Ratchet badges from pow_evidence_json.
                    if let Some(t) = &task_meta
                        && let Some(raw_pow) = &t.pow_evidence_json
                        && let Ok(pow) = serde_json::from_str::<PowEvidence>(raw_pow)
                        && !pow.ratchets.is_empty()
                    {
                        ui.separator();
                        ui.label(RichText::new("Ratchets").strong());
                        for r in &pow.ratchets {
                            let ok = r.exit_code == 0 && !r.timed_out;
                            ui.horizontal_wrapped(|ui| {
                                badge(
                                    ui,
                                    format!(
                                        "{}: {}",
                                        r.ratchet_id,
                                        if ok { "PASS" } else { "FAIL" }
                                    ),
                                    if ok {
                                        Color32::from_rgb(52, 211, 153)
                                    } else {
                                        Color32::from_rgb(248, 113, 113)
                                    },
                                );
                                ui.label(RichText::new(&r.summary).small());
                            });
                        }
                    }

                    // Structured BLOCKER (with Accept/Drop) vs collapsible NIT review findings.
                    if let Some(t) = &task_meta
                        && !t.review_reports.is_empty()
                    {
                        ui.separator();
                        for report in &t.review_reports {
                            let blockers: Vec<(usize, &ReviewFinding)> = report
                                .findings
                                .iter()
                                .enumerate()
                                .filter(|(_, f)| f.severity == ReviewSeverity::Blocker)
                                .collect();
                            let nits: Vec<&ReviewFinding> = report
                                .findings
                                .iter()
                                .filter(|f| f.severity == ReviewSeverity::Nit)
                                .collect();
                            ui.label(
                                RichText::new(format!(
                                    "Review Round {} ({})",
                                    report.round, report.summary
                                ))
                                .strong(),
                            );
                            for (idx, f) in blockers {
                                ui.horizontal_wrapped(|ui| {
                                    badge(ui, "BLOCKER", Color32::from_rgb(248, 113, 113));
                                    let loc_txt = match (&f.file, f.line) {
                                        (Some(file), Some(line)) => format!("{file}:{line}"),
                                        (Some(file), None) => file.clone(),
                                        _ => String::new(),
                                    };
                                    ui.label(
                                        RichText::new(format!("{loc_txt} — {}", f.rationale))
                                            .small(),
                                    );
                                    if let Some(adj) = f.adjudication {
                                        badge(
                                            ui,
                                            format!("{adj:?}"),
                                            Color32::from_rgb(148, 163, 184),
                                        );
                                    }
                                    if ui.small_button("Accept").clicked() {
                                        self.ctrl.adjudicate_finding(
                                            tid.clone(),
                                            report.round,
                                            idx,
                                            FindingAdjudication::Accept,
                                            None,
                                        );
                                    }
                                    if ui.small_button("Drop").clicked() {
                                        self.ctrl.adjudicate_finding(
                                            tid.clone(),
                                            report.round,
                                            idx,
                                            FindingAdjudication::Drop,
                                            None,
                                        );
                                    }
                                });
                            }
                            if !nits.is_empty() {
                                egui::CollapsingHeader::new(format!("NITs ({})", nits.len()))
                                    .id_salt(format!("nits_{tid}_{}", report.round))
                                    .default_open(false)
                                    .show(ui, |ui| {
                                        for nit in nits {
                                            ui.label(RichText::new(&nit.rationale).small());
                                        }
                                    });
                            }
                        }
                    }

                    egui::CollapsingHeader::new(core_i18n::t(loc, "ui.advanced"))
                        .id_salt(format!("task_adv_{tid}"))
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("File:");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.ctrl.drafts.review_blocker_file,
                                    )
                                    .desired_width(140.0)
                                    .hint_text("src/lib.rs"),
                                );
                                ui.label("Line:");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.ctrl.drafts.review_blocker_line,
                                    )
                                    .desired_width(48.0),
                                );
                                ui.label("Rationale:");
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.ctrl.drafts.review_findings,
                                    )
                                    .desired_width(220.0),
                                );
                                if ui
                                    .add(accent_button(core_i18n::t(loc, "action.approve")))
                                    .clicked()
                                {
                                    self.ctrl.submit_review(tid.clone(), None, "approved", vec![]);
                                }
                                if ui.button("Submit Blocker").clicked() {
                                    let line = self
                                        .ctrl
                                        .drafts
                                        .review_blocker_line
                                        .trim()
                                        .parse::<u32>()
                                        .unwrap_or(1)
                                        .max(1);
                                    let finding = ReviewFinding {
                                        severity: ReviewSeverity::Blocker,
                                        file: Some(
                                            self.ctrl.drafts.review_blocker_file.trim().to_string(),
                                        ),
                                        line: Some(line),
                                        rationale: self
                                            .ctrl
                                            .drafts
                                            .review_findings
                                            .trim()
                                            .to_string(),
                                        adjudication: None,
                                        adjudication_note: None,
                                    };
                                    self.ctrl.submit_review(
                                        tid.clone(),
                                        None,
                                        "rework requested",
                                        vec![finding],
                                    );
                                }
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.label("PoW cmd:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.ctrl.drafts.pow_cmd)
                                        .desired_width(140.0),
                                );
                                ui.label("Summary:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.ctrl.drafts.pow_summary)
                                        .desired_width(160.0),
                                );
                                ui.label("Diff stat:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.ctrl.drafts.pow_diff)
                                        .desired_width(140.0),
                                );
                                if ui.button("Submit PoW").clicked() {
                                    self.ctrl.submit_task_pow(
                                        tid.clone(),
                                        PowEvidence {
                                            commands: vec![PowCommandResult {
                                                command: self.ctrl.drafts.pow_cmd.clone(),
                                                exit_code: 0,
                                                summary: self.ctrl.drafts.pow_summary.clone(),
                                            }],
                                            diff_stat: self.ctrl.drafts.pow_diff.clone(),
                                            notes: None,
                                            ratchets: vec![],
                                        },
                                    );
                                }
                            });
                        });
                });
            }
        } else {
            // Blackboard & Memory Search sub-tab.
            egui::ScrollArea::vertical().show(ui, |ui| {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Memory Search:").strong());
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.bb_search_query)
                                .desired_width(300.0)
                                .hint_text("Search decisions, specs, history..."),
                        );
                        if ui.add(accent_button("Search")).clicked()
                            && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
                        {
                            self.ctrl.bb_search(
                                pid,
                                self.ctrl.drafts.bb_search_query.clone(),
                                Some("warm"),
                                15,
                            );
                        }
                        if ui.button("Archive").clicked()
                            && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
                        {
                            self.ctrl.bb_search(
                                pid,
                                self.ctrl.drafts.bb_search_query.clone(),
                                Some("cold"),
                                15,
                            );
                        }
                    });
                    if !self.ctrl.search_hits.is_empty() {
                        ui.separator();
                        for hit in &self.ctrl.search_hits {
                            ui.horizontal(|ui| {
                                badge(
                                    ui,
                                    format!("{:?}", hit.tier),
                                    Color32::from_rgb(56, 189, 248),
                                );
                                ui.label(RichText::new(&hit.ref_key).strong().monospace());
                            });
                            ui.label(
                                RichText::new(&hit.snippet)
                                    .small()
                                    .color(Color32::from_rgb(180, 192, 206)),
                            );
                            ui.add_space(4.0);
                        }
                    }
                });

                ui.add_space(8.0);
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Shared Notes (Blackboard)").strong());
                        ui.label("Key:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.bb_key)
                                .desired_width(160.0)
                                .hint_text("e.g. architecture"),
                        );
                        if ui.button(core_i18n::t(loc, "status.refresh")).clicked() {
                            let ns = self.ctrl.drafts.bb_namespace.clone();
                            self.ctrl.list_bb(ns);
                        }
                    });

                    if !self.ctrl.bb_entries.is_empty() {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for entry in self.ctrl.bb_entries.clone() {
                                let sel = self.ctrl.drafts.bb_key == entry.key;
                                if ui
                                    .selectable_label(
                                        sel,
                                        format!("{} (v{})", entry.key, entry.version),
                                    )
                                    .clicked()
                                {
                                    self.ctrl.drafts.bb_namespace = entry.namespace;
                                    self.ctrl.drafts.bb_key = entry.key;
                                    self.ctrl.drafts.bb_version = entry.version.to_string();
                                    self.ctrl.drafts.bb_value = entry.value_json;
                                }
                            }
                        });
                    }

                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut self.ctrl.drafts.bb_value)
                            .code_editor()
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
                    ui.horizontal(|ui| {
                        let can_save = !self.ctrl.drafts.bb_key.trim().is_empty();
                        if ui
                            .add_enabled(
                                can_save,
                                accent_button_if(core_i18n::t(loc, "action.save"), can_save),
                            )
                            .clicked()
                        {
                            let ver = self.ctrl.drafts.bb_version.parse::<u64>().unwrap_or(0);
                            self.ctrl.bb_cas_set(
                                self.ctrl.drafts.bb_namespace.clone(),
                                self.ctrl.drafts.bb_key.trim().to_string(),
                                ver,
                                self.ctrl.drafts.bb_value.clone(),
                                "human",
                            );
                        }
                    });

                    egui::CollapsingHeader::new(core_i18n::t(loc, "ui.advanced"))
                        .id_salt("bb_advanced_ns")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Namespace:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.ctrl.drafts.bb_namespace)
                                        .desired_width(240.0),
                                );
                                ui.label("CAS Version:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.ctrl.drafts.bb_version)
                                        .desired_width(48.0),
                                );
                                if ui.button("Get").clicked() {
                                    self.ctrl.bb_get(
                                        self.ctrl.drafts.bb_namespace.clone(),
                                        self.ctrl.drafts.bb_key.clone(),
                                    );
                                }
                            });
                        });
                });
            });
        }
    }

    fn render_capabilities_panel(&mut self, ui: &mut egui::Ui) {
        crate::capabilities_view::render_capabilities_panel(&mut self.ctrl, ui);
    }

    fn render_quota_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.add(accent_button(core_i18n::t(loc, "action.probe"))).clicked() {
                    self.ctrl.probe_quota_now();
                }
                if ui.button(core_i18n::t(loc, "action.sleepytoken_tick")).clicked()
                    && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
                {
                    self.ctrl.tick_sleepytoken(pid);
                }
            });
            ui.add_space(6.0);

            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if self.ctrl.snapshot.quota.windows.is_empty() {
                    ui.label(
                        RichText::new("No quota snapshots yet. Click 'Probe Quota' to inspect local CLI windows.")
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                } else {
                    for w in &self.ctrl.snapshot.quota.windows {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(engine_display(w.engine)).strong());
                            ui.label(format!("[{}]", w.window));
                            let frac = (w.remaining_pct / 100.0).clamp(0.0, 1.0);
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(180.0)
                                    .text(format!("{:.0}%", w.remaining_pct)),
                            );
                            if w.rate_limited {
                                badge(ui, "LIMITED", Color32::from_rgb(248, 113, 113));
                            }
                        });
                    }
                }
                ui.separator();
                let ledger = &self.ctrl.snapshot.ledger;
                ui.label(
                    RichText::new(format!(
                        "Turns: {}   ·   Duration: {} ms   ·   Breaker Trips: {}",
                        ledger.total_turns, ledger.total_duration_ms, ledger.breaker_trips
                    ))
                    .small()
                    .color(Color32::from_rgb(148, 163, 184)),
                );
            });

            ui.add_space(8.0);
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("Sleepytoken Auto-Utilization").strong());
                let mut sleepytoken = self.ctrl.snapshot.config.sleepytoken.clone();
                let mut changed = false;
                changed |= ui.checkbox(&mut sleepytoken.enabled, "Enable Sleepytoken").changed();
                if sleepytoken.enabled {
                    changed |= ui
                        .checkbox(&mut sleepytoken.tier1_only, "Tier-1 sandbox engines only")
                        .changed();
                    changed |= ui
                        .checkbox(&mut sleepytoken.sources.repo_docs, "Repo TODO/ROADMAP/IDEAS.md")
                        .changed();
                    changed |= ui
                        .checkbox(&mut sleepytoken.sources.gh_issues, "gh Issues")
                        .changed();
                }
                if changed {
                    self.ctrl.update_config(ConfigPatch {
                        sleepytoken: Some(sleepytoken),
                        ..ConfigPatch::default()
                    });
                }
            });

            ui.add_space(8.0);
            egui::CollapsingHeader::new(format!(
                "{} (Custom LLM API & Reset-Card Hooks)",
                core_i18n::t(loc, "ui.advanced")
            ))
            .id_salt("quota_advanced")
            .default_open(false)
            .show(ui, |ui| {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new("Optional Custom OpenAI-Compatible API").strong());
                    ui.horizontal_wrapped(|ui| {
                        ui.label("URL:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.api_base_url)
                                .desired_width(220.0),
                        );
                        ui.label("Model:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.api_model)
                                .desired_width(140.0),
                        );
                        ui.label("Key env:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.api_key_env)
                                .desired_width(120.0),
                        );
                        if ui.button(core_i18n::t(loc, "action.save")).clicked() {
                            let api = if self.ctrl.drafts.api_base_url.trim().is_empty() {
                                None
                            } else {
                                Some(CustomLlmApiConfig {
                                    base_url: self.ctrl.drafts.api_base_url.trim().to_string(),
                                    model: self.ctrl.drafts.api_model.trim().to_string(),
                                    api_key_env: (!self.ctrl.drafts.api_key_env.trim().is_empty())
                                        .then(|| self.ctrl.drafts.api_key_env.trim().to_string()),
                                })
                            };
                            self.ctrl.update_config(ConfigPatch {
                                custom_llm_api: Some(api),
                                ..ConfigPatch::default()
                            });
                        }
                    });
                });

                ui.add_space(6.0);
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new("Reset-Card Hook").strong());
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_cmd)
                                .desired_width(140.0)
                                .hint_text("command"),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_args)
                                .desired_width(140.0)
                                .hint_text("args"),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_pct)
                                .desired_width(48.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_window)
                                .desired_width(56.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_cooldown)
                                .desired_width(56.0),
                        );
                        if ui.button("Add Hook").clicked()
                            && !self.ctrl.drafts.hook_cmd.trim().is_empty()
                        {
                            let mut hooks = self.ctrl.snapshot.config.reset_card_hooks.clone();
                            hooks.push(ResetCardHookConfig {
                                engine: EngineKind::Codex,
                                account_profile: None,
                                command: self.ctrl.drafts.hook_cmd.trim().to_string(),
                                args: self
                                    .ctrl
                                    .drafts
                                    .hook_args
                                    .split_whitespace()
                                    .map(ToString::to_string)
                                    .collect(),
                                trigger_remaining_pct: self
                                    .ctrl
                                    .drafts
                                    .hook_pct
                                    .parse()
                                    .unwrap_or(10.0),
                                trigger_window: self.ctrl.drafts.hook_window.clone(),
                                cooldown_secs: self
                                    .ctrl
                                    .drafts
                                    .hook_cooldown
                                    .parse()
                                    .unwrap_or(300),
                            });
                            self.ctrl.update_config(ConfigPatch {
                                reset_card_hooks: Some(hooks),
                                ..ConfigPatch::default()
                            });
                        }
                    });
                });
            });
        });
    }

    fn render_remote_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        let r = self.ctrl.snapshot.remote.clone();
        card_frame(r.enabled).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label("Status:");
                if r.enabled {
                    badge(ui, "ONLINE", Color32::from_rgb(52, 211, 153));
                } else {
                    badge(ui, "OFFLINE", Color32::from_rgb(100, 116, 139));
                }
            });
            if let Some(url) = &r.lan_url {
                ui.horizontal(|ui| {
                    ui.label("LAN URL:");
                    ui.monospace(url);
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(url.clone());
                    }
                });
            }
            if let Some(url) = &r.tunnel_url {
                ui.horizontal(|ui| {
                    ui.label("Tunnel URL:");
                    ui.monospace(url);
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(url.clone());
                    }
                });
            }
            if let Some(err) = &r.last_error {
                ui.label(
                    RichText::new(format!("Notice: {err}"))
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Password:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.ctrl.drafts.remote_password)
                        .password(true)
                        .desired_width(260.0)
                        .hint_text("Set password before enabling"),
                );
                let btn_label = if r.enabled {
                    core_i18n::t(loc, "remote.disable")
                } else {
                    core_i18n::t(loc, "remote.enable")
                };
                if ui.add(accent_button(btn_label)).clicked() {
                    let pw = (!self.ctrl.drafts.remote_password.is_empty())
                        .then(|| self.ctrl.drafts.remote_password.clone());
                    self.ctrl.toggle_remote(!r.enabled, pw);
                }
            });
        });
    }

    fn render_settings_general(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.checkbox(
                    &mut self.ctrl.keep_daemon_resident_on_close,
                    core_i18n::t(loc, "settings.keep_resident"),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Language:");
                    if ui.button(core_i18n::t(loc, "lang.toggle")).clicked() {
                        self.ctrl.toggle_locale();
                    }
                });
                let mut mode = self.ctrl.snapshot.config.default_safety_mode;
                ui.horizontal(|ui| {
                    ui.label("Default Safety:");
                    if ui.selectable_value(&mut mode, SafetyMode::Tiered, "Tiered").changed()
                        || ui.selectable_value(&mut mode, SafetyMode::Yolo, "Yolo").changed()
                    {
                        self.ctrl.update_config(ConfigPatch {
                            default_safety_mode: Some(mode),
                            ..ConfigPatch::default()
                        });
                    }
                });
            });

            ui.add_space(8.0);
            egui::CollapsingHeader::new(format!(
                "{} (4-Slot Model Tiering)",
                core_i18n::t(loc, "ui.advanced")
            ))
            .id_salt("settings_model_tiering")
            .default_open(false)
            .show(ui, |ui| {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let mut tiering = self.ctrl.snapshot.config.model_tiering.clone();
                    ui.label(
                        RichText::new("Leave blank to let each CLI (Codex / Claude / AGY) use its own default model.")
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add_space(4.0);
                    let mut changed = false;
                    egui::Grid::new("tiering_grid")
                        .num_columns(2)
                        .spacing([10.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("Planner:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut tiering.planner.model)
                                        .desired_width(240.0)
                                        .hint_text("CLI default"),
                                )
                                .changed();
                            ui.end_row();
                            ui.label("Coder:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut tiering.coder.model)
                                        .desired_width(240.0)
                                        .hint_text("CLI default"),
                                )
                                .changed();
                            ui.end_row();
                            ui.label("Reviewer:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut tiering.reviewer.model)
                                        .desired_width(240.0)
                                        .hint_text("CLI default"),
                                )
                                .changed();
                            ui.end_row();
                            ui.label("Summarizer:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(
                                        &mut tiering.automation_summarizer.model,
                                    )
                                    .desired_width(240.0)
                                    .hint_text("CLI default"),
                                )
                                .changed();
                            ui.end_row();
                        });
                    if changed {
                        self.ctrl.update_config(ConfigPatch {
                            model_tiering: Some(tiering),
                            ..ConfigPatch::default()
                        });
                    }
                });
            });
        });
    }

    fn render_settings_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.settings"));
            ui.separator();
            for sub in SettingsSubTab::ALL {
                let sel = self.ctrl.settings_subtab == sub;
                if ui.selectable_label(sel, sub.label(loc)).clicked() {
                    self.ctrl.on_settings_subtab(sub);
                }
            }
        });
        ui.separator();

        match self.ctrl.settings_subtab {
            SettingsSubTab::General => self.render_settings_general(ui),
            SettingsSubTab::Capabilities => self.render_capabilities_panel(ui),
            SettingsSubTab::Quota => self.render_quota_panel(ui),
            SettingsSubTab::Remote => self.render_remote_panel(ui),
        }
    }
}

impl eframe::App for SwarmooGuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_bridge();

        let now = ctx.input(|i| i.time);
        let fast_scene = self.ctrl.show_scene && self.ctrl.active_tab == NavTab::Bots;
        let step_secs = if fast_scene { 0.18 } else { 0.60 };
        if now - self.last_anim_step > step_secs {
            self.ctrl.anim_tick = self.ctrl.anim_tick.wrapping_add(1);
            self.last_anim_step = now;
        }
        ctx.request_repaint_after(Duration::from_millis(if fast_scene { 180 } else { 600 }));

        // Handle daemon-resident window close policy.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close_once {
            let action = self.ctrl.handle_close_request();
            if action == CloseAction::StopDaemonAndExit {
                let _ = self.ctrl.drain_requests();
                let _ = self.bridge.stop_daemon_sync();
            } else {
                self.flush_requests();
                self.allow_close_once = true;
            }
        }

        let loc = self.ctrl.locale;
        let is_connected = self.ctrl.connection_status == "connected";
        let active_proj = self.ctrl.active_project().cloned();

        Panel::top("swarmoo_top")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(20, 25, 35))
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(core_i18n::t(loc, "app.title"))
                            .strong()
                            .size(16.0)
                            .color(Color32::from_rgb(240, 246, 252)),
                    );
                    ui.separator();
                    let dot_col = if is_connected {
                        Color32::from_rgb(52, 211, 153)
                    } else {
                        Color32::from_rgb(248, 113, 113)
                    };
                    let status_text = if is_connected {
                        core_i18n::t(loc, "status.connected").to_string()
                    } else {
                        self.ctrl.connection_status.clone()
                    };
                    ui.label(RichText::new(format!("● {status_text}")).color(dot_col));
                    if let Some(proj) = &active_proj {
                        ui.separator();
                        ui.label(
                            RichText::new(format!(
                                "{}  ({})",
                                proj.name,
                                proj.primary_repo_path.display()
                            ))
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(core_i18n::t(loc, "status.stop_daemon")).clicked() {
                            let _ = self.ctrl.stop_daemon_and_quit();
                            let _ = self.ctrl.drain_requests();
                            let _ = self.bridge.stop_daemon_sync();
                            self.allow_close_once = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button(core_i18n::t(loc, "lang.toggle")).clicked() {
                            self.ctrl.toggle_locale();
                        }
                        if ui.button(core_i18n::t(loc, "status.refresh")).clicked() {
                            self.ctrl.refresh_snapshot();
                        }
                    });
                });
            });

        Panel::bottom("swarmoo_status")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(20, 25, 35))
                    .inner_margin(Margin::symmetric(12, 5)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let bots = self.ctrl.active_project_bots();
                    let active_cnt = bots
                        .iter()
                        .filter(|b| !matches!(b.state, BotState::Done | BotState::Error))
                        .count();
                    let pending_inbox = self
                        .ctrl
                        .visible_user_inbox()
                        .iter()
                        .filter(|i| i.status == InboxStatus::Pending)
                        .count();
                    ui.label(
                        RichText::new(format!(
                            "Bots: {} ({} active)  |  Inbox: {}  |  {}",
                            bots.len(),
                            active_cnt,
                            pending_inbox,
                            core_i18n::t(loc, "status.keep_daemon")
                        ))
                        .small()
                        .color(Color32::from_rgb(148, 163, 184)),
                    );
                    if let Some(banner) = &self.ctrl.status_banner {
                        ui.separator();
                        ui.label(
                            RichText::new(banner)
                                .small()
                                .color(Color32::from_rgb(125, 211, 252)),
                        );
                    }
                });
            });

        Panel::left("swarmoo_nav")
            .default_size(204.0)
            .min_size(170.0)
            .resizable(true)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(22, 27, 36))
                    .inner_margin(Margin::symmetric(10, 10)),
            )
            .show(ui, |ui| {
                // 1. PROJECTS (Top-level container; clicking selects the Active Project).
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(core_i18n::t(loc, "sidebar.projects"))
                            .small()
                            .strong()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let is_mgmt = self.ctrl.active_tab == NavTab::Projects;
                        if ui
                            .selectable_label(
                                is_mgmt,
                                RichText::new(format!("+ {}", core_i18n::t(loc, "projects.manage")))
                                    .small(),
                            )
                            .clicked()
                        {
                            self.ctrl.on_tab_selected(NavTab::Projects);
                        }
                    });
                });
                ui.add_space(2.0);
                let projects = self.ctrl.snapshot.projects.clone();
                if projects.is_empty() {
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            accent_button(format!("+ {}", core_i18n::t(loc, "projects.new"))),
                        )
                        .clicked()
                    {
                        self.ctrl.on_tab_selected(NavTab::Projects);
                    }
                } else {
                    for proj in projects {
                        let is_cur = active_proj.as_ref().is_some_and(|p| p.id == proj.id);
                        let bcnt = self
                            .ctrl
                            .snapshot
                            .bots
                            .iter()
                            .filter(|b| b.project_id == proj.id)
                            .count();
                        let lbl = format!("{} ({bcnt})", proj.name);
                        if ui
                            .add_sized(
                                [ui.available_width(), 26.0],
                                egui::Button::selectable(is_cur, lbl),
                            )
                            .clicked()
                        {
                            self.ctrl.select_project(proj.id);
                            if self.ctrl.active_tab == NavTab::Projects {
                                self.ctrl.on_tab_selected(NavTab::Bots);
                            }
                        }
                    }
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                // 2. WORKSPACE (Strictly scoped to the Active Project).
                let ws_header = active_proj
                    .as_ref()
                    .map(|p| p.name.to_uppercase())
                    .unwrap_or_else(|| core_i18n::t(loc, "sidebar.workspace").to_string());
                ui.label(
                    RichText::new(ws_header)
                        .small()
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(2.0);

                let bots_count = self.ctrl.active_project_bots().len();
                let inbox_pending = self
                    .ctrl
                    .visible_user_inbox()
                    .iter()
                    .filter(|i| i.status == InboxStatus::Pending)
                    .count();
                let tasks_count = self
                    .ctrl
                    .snapshot
                    .tasks
                    .iter()
                    .filter(|t| {
                        active_proj
                            .as_ref()
                            .is_none_or(|p| t.project_id == p.id)
                    })
                    .count();

                for tab in NavTab::PROJECT_TABS {
                    let selected = self.ctrl.active_tab == tab;
                    let base = core_i18n::t(loc, tab.i18n_key());
                    let label = match tab {
                        NavTab::Bots if bots_count > 0 => format!("{base} ({bots_count})"),
                        NavTab::Kanban if tasks_count > 0 => format!("{base} ({tasks_count})"),
                        _ => base.to_string(),
                    };
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::selectable(selected, label),
                        )
                        .clicked()
                    {
                        self.ctrl.on_tab_selected(tab);
                    }
                }

                // Quick-switch Bots belonging to the Active Project.
                let sidebar_bots = self.ctrl.active_project_bots();
                if !sidebar_bots.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(core_i18n::t(loc, "sidebar.bots"))
                            .small()
                            .color(Color32::from_rgb(120, 134, 152)),
                    );
                    for bot in sidebar_bots {
                        let is_sel = self.ctrl.active_tab == NavTab::Bots
                            && self.ctrl.selected_bot_id.as_deref() == Some(bot.id.as_str());
                        let text = format!("● {} · {}", bot.nickname, engine_short(bot.engine));
                        if ui
                            .selectable_label(
                                is_sel,
                                RichText::new(text).color(if is_sel {
                                    Color32::WHITE
                                } else {
                                    state_color(bot.state)
                                }),
                            )
                            .clicked()
                        {
                            self.ctrl.selected_bot_id = Some(bot.id.clone());
                            self.ctrl.active_tab = NavTab::Bots;
                            self.ctrl.enqueue(IpcRequest::PtyAttach {
                                bot_id: bot.id,
                                cols: 100,
                                rows: 30,
                            });
                        }
                    }
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                // 3. GLOBAL (Workspace-wide Inbox + unified Settings containing Capabilities/Quota/Remote).
                ui.label(
                    RichText::new(core_i18n::t(loc, "sidebar.global"))
                        .small()
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(2.0);
                for tab in NavTab::GLOBAL_TABS {
                    let selected = self.ctrl.active_tab == tab;
                    let base = core_i18n::t(loc, tab.i18n_key());
                    let label = match tab {
                        NavTab::Inbox if inbox_pending > 0 => format!("{base} ({inbox_pending})"),
                        _ => base.to_string(),
                    };
                    if ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::selectable(selected, label),
                        )
                        .clicked()
                    {
                        self.ctrl.on_tab_selected(tab);
                    }
                }
            });

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(15, 19, 26))
                    .inner_margin(Margin::same(12)),
            )
            .show(ui, |ui| match self.ctrl.active_tab {
                NavTab::Projects => self.render_projects_panel(ui),
                NavTab::Bots => self.render_bots_panel(ui),
                NavTab::Chat => self.render_chat_panel(ui),
                NavTab::Kanban => self.render_kanban_panel(ui),
                NavTab::Inbox => self.render_inbox_panel(ui),
                NavTab::Settings => self.render_settings_panel(ui),
            });

        crate::capabilities_view::render_preview_modal(&mut self.ctrl, &ctx);
        self.flush_requests();
    }
}

pub(crate) fn card_frame(highlighted: bool) -> Frame {
    Frame::new()
        .fill(Color32::from_rgb(24, 30, 41))
        .stroke(Stroke::new(
            1.0,
            if highlighted {
                Color32::from_rgb(59, 130, 246)
            } else {
                Color32::from_rgb(43, 53, 72)
            },
        ))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
}

pub(crate) fn accent_button(text: impl Into<String>) -> egui::Button<'static> {
    accent_button_if(text, true)
}

pub(crate) fn accent_button_if(text: impl Into<String>, enabled: bool) -> egui::Button<'static> {
    if enabled {
        egui::Button::new(RichText::new(text.into()).color(Color32::WHITE).strong())
            .fill(Color32::from_rgb(37, 99, 235))
    } else {
        egui::Button::new(
            RichText::new(text.into()).color(Color32::from_rgb(100, 116, 139)),
        )
        .fill(Color32::from_rgb(34, 42, 58))
    }
}

pub(crate) fn badge(ui: &mut egui::Ui, text: impl Into<String>, color: Color32) {
    Frame::new()
        .fill(color.linear_multiply(0.18))
        .stroke(Stroke::new(1.0, color.linear_multiply(0.55)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text.into()).small().color(color));
        });
}

fn engine_display(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::ClaudeCode => "Claude Code",
        EngineKind::Codex => "Codex",
        EngineKind::Agy => "AGY",
        EngineKind::OpenCode => "OpenCode",
        EngineKind::Pi => "Pi",
        EngineKind::DshTui => "dsh-tui",
    }
}

fn engine_short(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::ClaudeCode => "Claude",
        EngineKind::Codex => "Codex",
        EngineKind::Agy => "AGY",
        EngineKind::OpenCode => "OpenCode",
        EngineKind::Pi => "Pi",
        EngineKind::DshTui => "dsh",
    }
}

fn engine_color(engine: EngineKind) -> Color32 {
    match engine {
        EngineKind::Codex => Color32::from_rgb(52, 211, 153),
        EngineKind::ClaudeCode => Color32::from_rgb(245, 158, 11),
        EngineKind::Agy => Color32::from_rgb(56, 189, 248),
        EngineKind::OpenCode => Color32::from_rgb(167, 139, 250),
        EngineKind::Pi => Color32::from_rgb(244, 114, 182),
        EngineKind::DshTui => Color32::from_rgb(148, 163, 184),
    }
}

fn state_color(state: BotState) -> Color32 {
    match state {
        BotState::Idle => Color32::from_rgb(52, 211, 153),
        BotState::Thinking | BotState::WaitingHuman => Color32::from_rgb(250, 204, 21),
        BotState::Coding | BotState::Running | BotState::Communicating => {
            Color32::from_rgb(56, 189, 248)
        }
        BotState::Reviewing => Color32::from_rgb(167, 139, 250),
        BotState::Done => Color32::from_rgb(148, 163, 184),
        BotState::Error => Color32::from_rgb(248, 113, 113),
        BotState::Sleeping => Color32::from_rgb(129, 140, 248),
    }
}

fn append_mention(input: &mut String, mention: &str) {
    if !input.is_empty() && !input.ends_with(' ') {
        input.push(' ');
    }
    input.push_str(mention);
    input.push(' ');
}

fn format_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string())
}

fn format_bot_count(loc: Locale, count: usize) -> String {
    match loc {
        Locale::Zh => format!("{count} 个 Bot"),
        Locale::En => {
            if count == 1 {
                "1 bot".to_string()
            } else {
                format!("{count} bots")
            }
        }
    }
}

fn theme_short(loc: Locale, theme: JrpgTheme) -> &'static str {
    match (loc, theme) {
        (Locale::En, JrpgTheme::HeroesDemonLord) => "Heroes",
        (Locale::Zh, JrpgTheme::HeroesDemonLord) => "勇者",
        (Locale::En, JrpgTheme::Office) => "Office",
        (Locale::Zh, JrpgTheme::Office) => "办公室",
        (Locale::En, JrpgTheme::Classroom) => "Classroom",
        (Locale::Zh, JrpgTheme::Classroom) => "教室",
    }
}

fn format_inbox_summary(item: &InboxItem, bots: &[Bot]) -> (String, Option<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&item.payload_json) else {
        return (item.payload_json.clone(), item.target_bot_id.clone());
    };
    let bot_id = val
        .get("bot_id")
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| item.target_bot_id.clone());
    let bot_label = bot_id.as_deref().map(|id| {
        bots.iter()
            .find(|b| b.id == id)
            .map(|b| format!("{} [{}]", b.nickname, engine_short(b.engine)))
            .unwrap_or_else(|| id.to_string())
    });

    let reason = val.get("reason").and_then(|v| v.as_str()).unwrap_or("");
    let program = val.get("program").and_then(|v| v.as_str());
    let headline = if let Some(prog) = program {
        let sub = val
            .get("args")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .filter_map(|a| a.as_str())
                    .find(|a| !a.starts_with('-'))
            })
            .unwrap_or("");
        let cmd = if sub.is_empty() {
            prog.to_string()
        } else {
            format!("{prog} {sub}")
        };
        match (&bot_label, reason.is_empty()) {
            (Some(b), false) => format!("{b} wants to run {cmd} — {reason}"),
            (Some(b), true) => format!("{b} wants to run {cmd}"),
            (None, false) => format!("Command {cmd} needs approval — {reason}"),
            (None, true) => format!("Command {cmd} needs approval"),
        }
    } else if reason == "session_stalled" {
        match &bot_label {
            Some(b) => format!("{b} stopped responding — restart recommended"),
            None => "A bot session stopped responding — restart recommended".to_string(),
        }
    } else if !reason.is_empty() {
        match &bot_label {
            Some(b) => format!("{b}: {reason}"),
            None => reason.to_string(),
        }
    } else if let Some(msg) = val
        .get("message")
        .or_else(|| val.get("summary"))
        .or_else(|| val.get("title"))
        .and_then(|v| v.as_str())
    {
        match &bot_label {
            Some(b) => format!("{b}: {msg}"),
            None => msg.to_string(),
        }
    } else {
        item.payload_json.chars().take(120).collect()
    };
    (headline, bot_id)
}

fn pretty_json_or_raw(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| raw.to_string())
}

fn apply_swarmoo_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.window_fill = Color32::from_rgb(15, 19, 26);
    visuals.panel_fill = Color32::from_rgb(22, 27, 36);
    visuals.faint_bg_color = Color32::from_rgb(24, 30, 41);
    visuals.extreme_bg_color = Color32::from_rgb(12, 15, 22);
    visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
    visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(147, 197, 253));
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(24, 30, 41);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, Color32::from_rgb(226, 232, 240));
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 38, 52);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(71, 85, 105));
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, Color32::from_rgb(226, 232, 240));
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(42, 53, 73);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(100, 116, 139));
    visuals.widgets.active.bg_fill = Color32::from_rgb(51, 65, 85);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals);

    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}

fn load_system_cjk_font() -> Option<Vec<u8>> {
    let candidates: &[&str] = &[
        // macOS
        "/Library/Fonts/Arial Unicode.ttf",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        // Windows
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        // Linux
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    ];
    for path in candidates {
        if Path::new(path).is_file()
            && let Ok(bytes) = std::fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

fn load_system_symbol_font() -> Option<Vec<u8>> {
    let candidates: &[&str] = &[
        "/System/Library/Fonts/Apple Symbols.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in candidates {
        if Path::new(path).is_file()
            && let Ok(bytes) = std::fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

pub fn install_embedded_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "jetbrains_regular".into(),
        Arc::new(FontData::from_static(JETBRAINS_MONO_REGULAR)),
    );
    fonts.font_data.insert(
        "jetbrains_bold".into(),
        Arc::new(FontData::from_static(JETBRAINS_MONO_BOLD)),
    );
    let has_cjk = if let Some(cjk_bytes) = load_system_cjk_font() {
        fonts
            .font_data
            .insert("system_cjk".into(), Arc::new(FontData::from_owned(cjk_bytes)));
        true
    } else {
        false
    };
    let has_symbols = if let Some(sym_bytes) = load_system_symbol_font() {
        fonts.font_data.insert(
            "system_symbols".into(),
            Arc::new(FontData::from_owned(sym_bytes)),
        );
        true
    } else {
        false
    };
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "jetbrains_regular".into());
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "jetbrains_regular".into());
    let mut idx = 1;
    if has_cjk {
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(idx, "system_cjk".into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(idx, "system_cjk".into());
        idx += 1;
    }
    if has_symbols {
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(idx, "system_symbols".into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(idx, "system_symbols".into());
    }
    let mut bold_chain = vec!["jetbrains_bold".into(), "jetbrains_regular".into()];
    if has_cjk {
        bold_chain.push("system_cjk".into());
    }
    if has_symbols {
        bold_chain.push("system_symbols".into());
    }
    if let Some(mono) = fonts.families.get(&FontFamily::Monospace) {
        for f in mono {
            if !bold_chain.contains(f) {
                bold_chain.push(f.clone());
            }
        }
    }
    fonts
        .families
        .insert(FontFamily::Name("jetbrains_bold".into()), bold_chain);
    ctx.set_fonts(fonts);
}

pub fn run_gui(paths: SwarmooPaths) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Swarmoo")
            .with_inner_size([1340.0, 860.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "Swarmoo",
        options,
        Box::new(move |cc| {
            let app = SwarmooGuiApp::new(cc, paths.clone()).map_err(|e| {
                Box::new(std::io::Error::other(e.to_string()))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))
}
