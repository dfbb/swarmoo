use std::time::Duration;

use eframe::egui::{
    self, CentralPanel, Color32, CornerRadius, Frame, Margin, Panel, RichText,
};
use swarmoo_core::{
    BotState, ConfigPatch, CustomLlmApiConfig, EngineKind, InboxStatus, IpcRequest, Locale,
    ResetCardHookConfig, SafetyMode, SwarmooPaths, TaskStatus, WorkerRunStatus,
    i18n as core_i18n,
};

use crate::assets::SpriteAtlas;
use crate::controller::{CloseAction, FocusTarget, GuiController, NavTab, SettingsSubTab, ToastLevel};
use crate::ipc_bridge::{BridgeMessage, IpcBridge};
use crate::jrpg::SpriteTextureCache;
use crate::theme::{
    ACCENT, BG_APP, BG_BAR, BG_SIDEBAR, DANGER, PURPLE, SKY, SUCCESS, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, WARNING, accent_button, apply_swarmoo_theme, badge, card_frame,
    engine_display, engine_short, install_embedded_fonts, render_toast_overlay, segmented_control,
    sidebar_nav_row, state_color,
};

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
                    self.ctrl.push_toast(ToastLevel::Error, err);
                }
                BridgeMessage::Event(ev) => self.ctrl.apply_event(ev),
                BridgeMessage::Response { request, response } => {
                    self.ctrl.apply_response(request, response);
                }
            }
        }
    }

    fn render_projects_panel(&mut self, ui: &mut egui::Ui) {
        crate::onboarding::render_projects_panel(&mut self.ctrl, ui);
    }

    fn render_bots_panel(&mut self, ui: &mut egui::Ui) {
        crate::bots_view::render_bots_panel(&mut self.ctrl, &self.atlas, &mut self.textures, ui);
    }

    fn render_chat_panel(&mut self, ui: &mut egui::Ui) {
        crate::chat_view::render_chat_panel(&mut self.ctrl, ui);
    }

    fn render_inbox_panel(&mut self, ui: &mut egui::Ui) {
        crate::inbox_view::render_inbox_panel(&mut self.ctrl, ui);
    }

    fn render_kanban_panel(&mut self, ui: &mut egui::Ui) {
        crate::tasks_view::render_tasks_panel(&mut self.ctrl, ui);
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
                        RichText::new(core_i18n::t(loc, "quota.empty"))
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
                                badge(
                                    ui,
                                    core_i18n::t(loc, "quota.limited"),
                                    Color32::from_rgb(248, 113, 113),
                                );
                            }
                        });
                    }
                }
                ui.separator();
                let ledger = &self.ctrl.snapshot.ledger;
                ui.label(
                    RichText::new(format!(
                        "{}: {}   ·   {}: {} ms   ·   {}: {}",
                        core_i18n::t(loc, "quota.turns"),
                        ledger.total_turns,
                        core_i18n::t(loc, "quota.duration"),
                        ledger.total_duration_ms,
                        core_i18n::t(loc, "quota.breaker_trips"),
                        ledger.breaker_trips
                    ))
                    .small()
                    .color(Color32::from_rgb(148, 163, 184)),
                );
            });

            ui.add_space(8.0);
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(core_i18n::t(loc, "quota.sleepytoken_title")).strong());
                let mut sleepytoken = self.ctrl.snapshot.config.sleepytoken.clone();
                let mut changed = false;
                changed |= ui
                    .checkbox(
                        &mut sleepytoken.enabled,
                        core_i18n::t(loc, "quota.sleepytoken_enable"),
                    )
                    .changed();
                if sleepytoken.enabled {
                    changed |= ui
                        .checkbox(
                            &mut sleepytoken.tier1_only,
                            core_i18n::t(loc, "quota.sleepytoken_tier1"),
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut sleepytoken.sources.repo_docs,
                            core_i18n::t(loc, "quota.sleepytoken_docs"),
                        )
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut sleepytoken.sources.gh_issues,
                            core_i18n::t(loc, "quota.sleepytoken_gh"),
                        )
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
                "{} ({})",
                core_i18n::t(loc, "ui.advanced"),
                core_i18n::t(loc, "quota.advanced_suffix")
            ))
            .id_salt("quota_advanced")
            .default_open(false)
            .show(ui, |ui| {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new(core_i18n::t(loc, "quota.custom_api_title")).strong());
                    ui.horizontal_wrapped(|ui| {
                        ui.label("URL:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.api_base_url)
                                .desired_width(220.0),
                        );
                        ui.label(core_i18n::t(loc, "quota.model_label"));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.api_model)
                                .desired_width(140.0),
                        );
                        ui.label(core_i18n::t(loc, "quota.key_env_label"));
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
                    ui.label(RichText::new(core_i18n::t(loc, "quota.hook_title")).strong());
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_cmd)
                                .desired_width(140.0)
                                .hint_text(core_i18n::t(loc, "quota.hook_cmd_hint")),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.drafts.hook_args)
                                .desired_width(140.0)
                                .hint_text(core_i18n::t(loc, "quota.hook_args_hint")),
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
                        if ui.button(core_i18n::t(loc, "quota.add_hook")).clicked()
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
                ui.label(core_i18n::t(loc, "remote.status_label"));
                if r.enabled {
                    badge(
                        ui,
                        core_i18n::t(loc, "remote.online"),
                        Color32::from_rgb(52, 211, 153),
                    );
                } else {
                    badge(
                        ui,
                        core_i18n::t(loc, "remote.offline"),
                        Color32::from_rgb(100, 116, 139),
                    );
                }
            });
            if let Some(url) = &r.lan_url {
                ui.horizontal(|ui| {
                    ui.label(core_i18n::t(loc, "remote.lan_url"));
                    ui.monospace(url);
                    if ui.small_button(core_i18n::t(loc, "remote.copy")).clicked() {
                        ui.ctx().copy_text(url.clone());
                    }
                });
            }
            if let Some(url) = &r.tunnel_url {
                ui.horizontal(|ui| {
                    ui.label(core_i18n::t(loc, "remote.tunnel_url"));
                    ui.monospace(url);
                    if ui.small_button(core_i18n::t(loc, "remote.copy")).clicked() {
                        ui.ctx().copy_text(url.clone());
                    }
                });
            }
            if let Some(err) = &r.last_error {
                ui.label(
                    RichText::new(format!("{} {err}", core_i18n::t(loc, "remote.notice_label")))
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(core_i18n::t(loc, "remote.password_label"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.ctrl.drafts.remote_password)
                        .password(true)
                        .desired_width(260.0)
                        .hint_text(core_i18n::t(loc, "remote.password_hint")),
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
        let is_zh = loc == Locale::Zh;
        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.checkbox(
                    &mut self.ctrl.keep_daemon_resident_on_close,
                    core_i18n::t(loc, "settings.keep_resident"),
                );
                ui.add_space(10.0);

                let mut chosen_locale = self.ctrl.locale;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(core_i18n::t(loc, "settings.language"))
                            .color(TEXT_SECONDARY),
                    );
                    if segmented_control(
                        ui,
                        &mut chosen_locale,
                        &[(Locale::En, "English"), (Locale::Zh, "中文")],
                    ) {
                        self.ctrl.set_locale(chosen_locale);
                    }
                });
                ui.add_space(10.0);

                let mut mode = self.ctrl.snapshot.config.default_safety_mode;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(core_i18n::t(loc, "settings.default_safety"))
                            .color(TEXT_SECONDARY),
                    );
                    if segmented_control(
                        ui,
                        &mut mode,
                        &[
                            (
                                SafetyMode::Tiered,
                                core_i18n::safety_mode_label(loc, SafetyMode::Tiered),
                            ),
                            (
                                SafetyMode::Yolo,
                                core_i18n::safety_mode_label(loc, SafetyMode::Yolo),
                            ),
                        ],
                    ) {
                        self.ctrl.update_config(ConfigPatch {
                            default_safety_mode: Some(mode),
                            ..ConfigPatch::default()
                        });
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(core_i18n::safety_mode_hint(loc, mode))
                        .small()
                        .color(if mode == SafetyMode::Yolo {
                            WARNING
                        } else {
                            TEXT_MUTED
                        }),
                );
            });

            ui.add_space(10.0);
            egui::CollapsingHeader::new(if is_zh {
                "高级选项（4 档模型槽位路由）"
            } else {
                "Advanced (4-Slot Model Tiering)"
            })
            .id_salt("settings_model_tiering")
            .default_open(false)
            .show(ui, |ui| {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let mut tiering = self.ctrl.snapshot.config.model_tiering.clone();
                    ui.label(
                        RichText::new(if is_zh {
                            "留空时将使用各 CLI（Codex / Claude / AGY）自身的默认模型。"
                        } else {
                            "Leave blank to let each CLI (Codex / Claude / AGY) use its own default model."
                        })
                        .small()
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(6.0);
                    let mut changed = false;
                    let hint = if is_zh { "CLI 默认" } else { "CLI default" };
                    egui::Grid::new("tiering_grid")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Planner:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut tiering.planner.model)
                                        .desired_width(260.0)
                                        .hint_text(hint),
                                )
                                .changed();
                            ui.end_row();
                            ui.label("Coder:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut tiering.coder.model)
                                        .desired_width(260.0)
                                        .hint_text(hint),
                                )
                                .changed();
                            ui.end_row();
                            ui.label("Reviewer:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut tiering.reviewer.model)
                                        .desired_width(260.0)
                                        .hint_text(hint),
                                )
                                .changed();
                            ui.end_row();
                            ui.label("Summarizer:");
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(
                                        &mut tiering.automation_summarizer.model,
                                    )
                                    .desired_width(260.0)
                                    .hint_text(hint),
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
            if self.ctrl.settings_subtab == SettingsSubTab::Capabilities {
                ui.heading(core_i18n::t(loc, "nav.capabilities"));
            } else {
                ui.heading(core_i18n::t(loc, "nav.settings"));
                ui.add_space(8.0);
                let mut sub = self.ctrl.settings_subtab;
                let opts = [
                    (SettingsSubTab::General, SettingsSubTab::General.label(loc)),
                    (SettingsSubTab::Quota, SettingsSubTab::Quota.label(loc)),
                    (SettingsSubTab::Remote, SettingsSubTab::Remote.label(loc)),
                ];
                if segmented_control(ui, &mut sub, &opts) {
                    self.ctrl.on_settings_subtab(sub);
                }
            }
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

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
        let now = ctx.input(|i| i.time);
        self.ctrl.now_secs = now;
        self.poll_bridge();

        // Global keyboard shortcuts (⌘K, ⌘B, ⌘1..5, ⌘N, ⌘S, ⌘R, ⌘,, ⌘/, Esc).
        crate::palette::handle_global_shortcuts(&mut self.ctrl, &ctx);

        // Finder drag-and-drop import (skill dirs/packs OR 1..N project repos / workspace folder).
        let (hovered_count, dropped_paths): (usize, Vec<std::path::PathBuf>) = ctx.input(|i| {
            let paths = i
                .raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect();
            (i.raw.hovered_files.len(), paths)
        });
        if !dropped_paths.is_empty() {
            crate::onboarding::handle_dropped_paths(&mut self.ctrl, &dropped_paths);
        }

        let fast_scene = self.ctrl.show_scene
            && self.ctrl.active_tab == NavTab::Bots
            && !self.ctrl.snapshot.projects.is_empty();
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
        let is_zh = loc == Locale::Zh;
        let is_connected = self.ctrl.connection_status == "connected";
        let active_proj = self.ctrl.active_project().cloned();
        let has_projects = !self.ctrl.snapshot.projects.is_empty();
        let pending_inbox = self
            .ctrl
            .visible_user_inbox()
            .iter()
            .filter(|i| i.status == InboxStatus::Pending)
            .count();
        let active_workers = self
            .ctrl
            .snapshot
            .active_runs
            .iter()
            .filter(|r| matches!(r.status, WorkerRunStatus::Queued | WorkerRunStatus::Running))
            .count();

        Panel::top("swarmoo_top")
            .frame(
                Frame::new()
                    .fill(BG_BAR)
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(core_i18n::t(loc, "app.title"))
                            .strong()
                            .size(16.0)
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    let dot_col = if is_connected { SUCCESS } else { DANGER };
                    let status_text = if is_connected {
                        core_i18n::t(loc, "status.connected").to_string()
                    } else if self.ctrl.connection_status == "connecting" {
                        core_i18n::t(loc, "status.connecting").to_string()
                    } else {
                        self.ctrl.connection_status.clone()
                    };
                    badge(ui, format!("● {status_text}"), dot_col);

                    if let Some(proj) = &active_proj {
                        let narrow_top = ui.ctx().content_rect().width() < 1120.0;
                        ui.separator();
                        let projects = self.ctrl.snapshot.projects.clone();
                        egui::ComboBox::from_id_salt("top_project_switcher")
                            .width(if narrow_top { 136.0 } else { 180.0 })
                            .selected_text(RichText::new(&proj.name).strong().color(TEXT_PRIMARY))
                            .show_ui(ui, |ui| {
                                for p in &projects {
                                    let is_cur = p.id == proj.id;
                                    if ui.selectable_label(is_cur, &p.name).clicked() {
                                        self.ctrl.select_project(p.id.clone());
                                    }
                                }
                                ui.separator();
                                if ui
                                    .button(format!("+ {}", core_i18n::t(loc, "projects.new")))
                                    .clicked()
                                {
                                    self.ctrl.show_new_project_form = true;
                                    self.ctrl.on_tab_selected(NavTab::Projects);
                                    self.ctrl.focus_next = Some(FocusTarget::ProjectRepoPath);
                                }
                            });
                        if !narrow_top {
                            ui.add_sized(
                                [200.0, 20.0],
                                egui::Label::new(
                                    RichText::new(proj.primary_repo_path.display().to_string())
                                        .monospace()
                                        .small()
                                        .color(TEXT_MUTED),
                                )
                                .truncate(),
                            )
                            .on_hover_text(proj.primary_repo_path.display().to_string());
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Safe Quit button isolated cleanly from Refresh (prevents misclick daemon exit).
                        if ui
                            .button(RichText::new(core_i18n::t(loc, "status.quit")).color(TEXT_MUTED))
                            .on_hover_text(core_i18n::t(loc, "status.stop_daemon"))
                            .clicked()
                        {
                            self.ctrl.show_quit_confirm = true;
                        }

                        ui.separator();

                        // Refresh
                        if ui
                            .button(core_i18n::t(loc, "status.refresh"))
                            .on_hover_text("⌘R")
                            .clicked()
                        {
                            self.ctrl.refresh_snapshot();
                        }

                        // Unambiguous EN | 中文 segmented language switcher
                        let mut cur_loc = self.ctrl.locale;
                        if segmented_control(
                            ui,
                            &mut cur_loc,
                            &[(Locale::En, "EN"), (Locale::Zh, "中文")],
                        ) {
                            self.ctrl.set_locale(cur_loc);
                        }

                        // Discoverable Command Palette pill (⌘K)
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(core_i18n::t(loc, "palette.button"))
                                        .small()
                                        .color(TEXT_SECONDARY),
                                )
                                .fill(Color32::from_rgb(24, 31, 44))
                                .stroke(egui::Stroke::new(1.0, Color32::from_rgb(56, 70, 94)))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            self.ctrl.show_palette = true;
                            self.ctrl.palette_query.clear();
                            self.ctrl.palette_index = 0;
                            self.ctrl.focus_next = Some(crate::controller::FocusTarget::PaletteInput);
                        }

                        // Live Global Attention pill whenever pending Inbox items exist!
                        if pending_inbox > 0 {
                            let attn_lbl = if is_zh {
                                format!("● {pending_inbox} 项待处理")
                            } else {
                                format!("● {pending_inbox} Need Attention")
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(attn_lbl)
                                            .small()
                                            .strong()
                                            .color(Color32::from_rgb(254, 243, 199)),
                                    )
                                    .fill(Color32::from_rgb(146, 64, 14))
                                    .stroke(egui::Stroke::new(1.0, WARNING))
                                    .corner_radius(CornerRadius::same(12)),
                                )
                                .on_hover_text("⌘4")
                                .clicked()
                            {
                                self.ctrl.on_tab_selected(NavTab::Inbox);
                            }
                        }
                    });
                });
            });

        Panel::bottom("swarmoo_status")
            .frame(
                Frame::new()
                    .fill(BG_BAR)
                    .inner_margin(Margin::symmetric(14, 5)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let bots = self.ctrl.active_project_bots();
                    let active_cnt = bots
                        .iter()
                        .filter(|b| !matches!(b.state, BotState::Done | BotState::Error))
                        .count();
                    let status_summary = if is_zh {
                        format!(
                            "后台执行: {active_workers}  ·  机器人: {} ({active_cnt} 运行中)  ·  待处理: {pending_inbox}",
                            bots.len()
                        )
                    } else {
                        format!(
                            "Workers: {active_workers} active  ·  Bots: {} ({active_cnt} active)  ·  Inbox: {pending_inbox}",
                            bots.len()
                        )
                    };
                    ui.label(RichText::new(status_summary).small().color(TEXT_MUTED));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(core_i18n::t(loc, "shortcuts.hint"))
                                        .small()
                                        .color(TEXT_MUTED),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            self.ctrl.show_shortcuts_modal = true;
                        }
                    });
                });
            });

        if self.ctrl.sidebar_collapsed {
            Panel::left("swarmoo_nav_rail")
                .exact_size(48.0)
                .frame(
                    Frame::new()
                        .fill(BG_SIDEBAR)
                        .inner_margin(Margin::symmetric(6, 10)),
                )
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        if ui
                            .small_button("»")
                            .on_hover_text(format!("{} (⌘B)", core_i18n::t(loc, "sidebar.expand")))
                            .clicked()
                        {
                            self.ctrl.toggle_sidebar();
                        }
                        ui.add_space(8.0);
                        for (lbl, tab, tip) in [
                            ("P", NavTab::Projects, "nav.projects"),
                            ("T", NavTab::Kanban, "nav.kanban"),
                            ("B", NavTab::Bots, "nav.bots"),
                            ("C", NavTab::Chat, "nav.chat"),
                            ("I", NavTab::Inbox, "nav.inbox"),
                        ] {
                            let enabled = has_projects
                                || !matches!(tab, NavTab::Kanban | NavTab::Bots | NavTab::Chat);
                            let active = collapsed_rail_tab_active(
                                self.ctrl.active_tab,
                                tab,
                                has_projects,
                            );
                            let resp = ui
                                .add_enabled(
                                    enabled,
                                    egui::Button::selectable(active, RichText::new(lbl).strong()),
                                )
                                .on_hover_text(core_i18n::t(loc, tip));
                            if enabled && resp.clicked() {
                                self.ctrl.on_tab_selected(tab);
                            }
                            ui.add_space(4.0);
                        }
                        let caps_active = self.ctrl.active_tab == NavTab::Settings
                            && self.ctrl.settings_subtab == SettingsSubTab::Capabilities;
                        if ui
                            .selectable_label(caps_active, RichText::new("K").strong())
                            .on_hover_text(core_i18n::t(loc, "nav.capabilities"))
                            .clicked()
                        {
                            self.ctrl.open_capabilities();
                        }
                        ui.add_space(4.0);
                        let set_active = self.ctrl.active_tab == NavTab::Settings
                            && self.ctrl.settings_subtab != SettingsSubTab::Capabilities;
                        if ui
                            .selectable_label(set_active, RichText::new("S").strong())
                            .on_hover_text(core_i18n::t(loc, "nav.settings"))
                            .clicked()
                        {
                            if self.ctrl.settings_subtab == SettingsSubTab::Capabilities {
                                self.ctrl.settings_subtab = SettingsSubTab::General;
                            }
                            self.ctrl.on_tab_selected(NavTab::Settings);
                        }
                    });
                });
        } else {
            Panel::left("swarmoo_nav")
                .default_size(214.0)
                .min_size(184.0)
                .resizable(true)
                .frame(
                    Frame::new()
                        .fill(BG_SIDEBAR)
                        .inner_margin(Margin::symmetric(10, 12)),
                )
                .show(ui, |ui| {
                // 1. PROJECTS (2-row non-overlapping header + dynamic budget + overflow cue)
                let total_projects = self.ctrl.snapshot.projects.len();
                let sidebar_bots = self.ctrl.active_project_bots();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} ({total_projects})",
                            core_i18n::t(loc, "sidebar.projects")
                        ))
                        .small()
                        .strong()
                        .color(TEXT_MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("«")
                            .on_hover_text(format!(
                                "{} (⌘B)",
                                core_i18n::t(loc, "sidebar.collapse")
                            ))
                            .clicked()
                        {
                            self.ctrl.toggle_sidebar();
                        }
                    });
                });
                if has_projects {
                    ui.horizontal(|ui| {
                        if ui
                            .small_button(if is_zh { "+ 新建" } else { "+ New" })
                            .on_hover_text(core_i18n::t(loc, "projects.new"))
                            .clicked()
                        {
                            self.ctrl.show_new_project_form = true;
                            self.ctrl.on_tab_selected(NavTab::Projects);
                            self.ctrl.focus_next = Some(FocusTarget::ProjectRepoPath);
                        }
                        let is_mgmt = self.ctrl.active_tab == NavTab::Projects;
                        if ui
                            .selectable_label(
                                is_mgmt,
                                RichText::new(core_i18n::t(loc, "projects.manage")).small(),
                            )
                            .clicked()
                        {
                            self.ctrl.on_tab_selected(NavTab::Projects);
                        }
                    });
                }
                ui.add_space(4.0);
                let all_projects = self.ctrl.snapshot.projects.clone();
                if all_projects.is_empty() {
                    if ui
                        .add_sized(
                            [ui.available_width(), 30.0],
                            accent_button(format!("+ {}", core_i18n::t(loc, "projects.new"))),
                        )
                        .clicked()
                    {
                        self.ctrl.show_new_project_form = true;
                        self.ctrl.on_tab_selected(NavTab::Projects);
                        self.ctrl.focus_next = Some(FocusTarget::ProjectRepoPath);
                    }
                } else {
                    if all_projects.len() > 6 {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ctrl.sidebar_project_filter)
                                .desired_width(f32::INFINITY)
                                .hint_text(if is_zh { "筛选项目..." } else { "Filter projects..." }),
                        );
                        ui.add_space(3.0);
                    }
                    let q = self.ctrl.sidebar_project_filter.trim().to_ascii_lowercase();
                    let projects: Vec<_> = all_projects
                        .into_iter()
                        .filter(|p| q.is_empty() || p.name.to_ascii_lowercase().contains(&q))
                        .collect();
                    let shown_total = projects.len();
                    let bots_section_h = if has_projects && !sidebar_bots.is_empty() {
                        28.0 + (sidebar_bots.len() as f32 * 30.0)
                    } else {
                        0.0
                    };
                    let lower_sections_h = 286.0 + bots_section_h;
                    let base_scroll_h =
                        sidebar_project_scroll_max_height(ui.available_height(), lower_sections_h);
                    let row_est_h = 28.0;
                    let approx_visible = (base_scroll_h / row_est_h).floor().max(1.0) as usize;
                    let overflows = shown_total > approx_visible;
                    let proj_scroll_h = if overflows {
                        (base_scroll_h - 18.0).max(72.0)
                    } else {
                        base_scroll_h
                    };
                    let sb_vis = if shown_total > approx_visible {
                        egui::scroll_area::ScrollBarVisibility::AlwaysVisible
                    } else {
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("sidebar_projects_scroll")
                        .scroll_bar_visibility(sb_vis)
                        .max_height(proj_scroll_h)
                        .show(ui, |ui| {
                            for proj in projects {
                                let is_cur = active_proj.as_ref().is_some_and(|p| p.id == proj.id)
                                    && self.ctrl.active_tab != NavTab::Projects;
                                let tcnt = self
                                    .ctrl
                                    .snapshot
                                    .tasks
                                    .iter()
                                    .filter(|t| {
                                        t.project_id == proj.id && t.status != TaskStatus::Done
                                    })
                                    .count();
                                let bcnt = self
                                    .ctrl
                                    .snapshot
                                    .bots
                                    .iter()
                                    .filter(|b| b.project_id == proj.id)
                                    .count();
                                let count_badge = if tcnt > 0 {
                                    Some((format!("{tcnt}"), SKY))
                                } else if bcnt > 0 {
                                    Some((format!("{bcnt}"), SUCCESS))
                                } else {
                                    None
                                };
                                if sidebar_nav_row(ui, &proj.name, count_badge, is_cur, true)
                                    .clicked()
                                {
                                    self.ctrl.select_project(proj.id);
                                    if self.ctrl.active_tab == NavTab::Projects {
                                        self.ctrl.on_tab_selected(NavTab::Kanban);
                                    }
                                }
                            }
                        });
                    if overflows {
                        let visible_now = (proj_scroll_h / row_est_h).floor().max(1.0) as usize;
                        let hidden = shown_total.saturating_sub(visible_now);
                        if hidden > 0 {
                            ui.label(
                                RichText::new(if is_zh {
                                    format!("↓ 还有 {hidden} 个项目 · 可滚动")
                                } else {
                                    format!("↓ {hidden} more · scroll list")
                                })
                                .small()
                                .color(TEXT_MUTED),
                            );
                        }
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 2. WORKSPACE (Scoped to Active Project; ordered Tasks -> Bots -> Chat)
                let ws_header = active_proj
                    .as_ref()
                    .map(|p| p.name.to_uppercase())
                    .unwrap_or_else(|| core_i18n::t(loc, "sidebar.workspace").to_string());
                ui.label(
                    RichText::new(ws_header)
                        .small()
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(4.0);

                let bots_count = self.ctrl.active_project_bots().len();
                let tasks_count = self
                    .ctrl
                    .snapshot
                    .tasks
                    .iter()
                    .filter(|t| {
                        t.orchestration_run_id.is_none()
                            && active_proj.as_ref().is_none_or(|p| t.project_id == p.id)
                            && t.status != TaskStatus::Done
                    })
                    .count();

                for tab in [NavTab::Kanban, NavTab::Bots, NavTab::Chat] {
                    let selected = has_projects && self.ctrl.active_tab == tab;
                    let base = core_i18n::t(loc, tab.i18n_key());
                    let badge_opt = match tab {
                        NavTab::Kanban if tasks_count > 0 => Some((tasks_count.to_string(), SKY)),
                        NavTab::Bots if bots_count > 0 => Some((bots_count.to_string(), SUCCESS)),
                        _ => None,
                    };
                    let shortcut_tip = match tab {
                        NavTab::Kanban => "⌘1",
                        NavTab::Bots => "⌘2",
                        NavTab::Chat => "⌘3",
                        _ => "",
                    };
                    let resp = sidebar_nav_row(ui, base, badge_opt, selected, has_projects)
                        .on_hover_text(shortcut_tip);
                    if has_projects && resp.clicked() {
                        self.ctrl.on_tab_selected(tab);
                    }
                }

                // Quick-switch Bots belonging to the Active Project.
                let sidebar_bots = self.ctrl.active_project_bots();
                if has_projects && !sidebar_bots.is_empty() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(core_i18n::t(loc, "sidebar.bots"))
                            .small()
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(2.0);
                    for bot in sidebar_bots {
                        let is_sel = self.ctrl.active_tab == NavTab::Bots
                            && self.ctrl.selected_bot_id.as_deref() == Some(bot.id.as_str());
                        let text = format!("● {} · {}", bot.nickname, engine_short(bot.engine));
                        if sidebar_nav_row(
                            ui,
                            &text,
                            Some((
                                core_i18n::bot_state_label(loc, bot.state).to_string(),
                                state_color(bot.state),
                            )),
                            is_sel,
                            true,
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

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // 3. GLOBAL (Inbox + direct 1-click Capabilities + Settings)
                ui.label(
                    RichText::new(core_i18n::t(loc, "sidebar.global"))
                        .small()
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(4.0);

                let inbox_badge = (pending_inbox > 0).then(|| (pending_inbox.to_string(), WARNING));
                if sidebar_nav_row(
                    ui,
                    core_i18n::t(loc, "nav.inbox"),
                    inbox_badge,
                    self.ctrl.active_tab == NavTab::Inbox,
                    true,
                )
                .on_hover_text("⌘4")
                .clicked()
                {
                    self.ctrl.on_tab_selected(NavTab::Inbox);
                }

                let caps_selected = self.ctrl.active_tab == NavTab::Settings
                    && self.ctrl.settings_subtab == SettingsSubTab::Capabilities;
                if sidebar_nav_row(
                    ui,
                    core_i18n::t(loc, "nav.capabilities"),
                    None,
                    caps_selected,
                    true,
                )
                .on_hover_text("⌘5")
                .clicked()
                {
                    self.ctrl.open_capabilities();
                }

                let settings_selected = self.ctrl.active_tab == NavTab::Settings
                    && self.ctrl.settings_subtab != SettingsSubTab::Capabilities;
                if sidebar_nav_row(
                    ui,
                    core_i18n::t(loc, "nav.settings"),
                    None,
                    settings_selected,
                    true,
                )
                .on_hover_text("⌘,")
                .clicked()
                {
                    if self.ctrl.settings_subtab == SettingsSubTab::Capabilities {
                        self.ctrl.settings_subtab = SettingsSubTab::General;
                    }
                    self.ctrl.on_tab_selected(NavTab::Settings);
                }
            });
        }

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG_APP)
                    .inner_margin(Margin::same(14)),
            )
            .show(ui, |ui| {
                // Cold-start zero-guidance Launchpad when no projects exist yet.
                if !has_projects
                    && matches!(
                        self.ctrl.active_tab,
                        NavTab::Projects | NavTab::Bots | NavTab::Chat | NavTab::Kanban
                    )
                {
                    crate::onboarding::render_welcome_launchpad(&mut self.ctrl, ui);
                    return;
                }
                match self.ctrl.active_tab {
                    NavTab::Projects => self.render_projects_panel(ui),
                    NavTab::Bots => self.render_bots_panel(ui),
                    NavTab::Chat => self.render_chat_panel(ui),
                    NavTab::Kanban => self.render_kanban_panel(ui),
                    NavTab::Inbox => self.render_inbox_panel(ui),
                    NavTab::Settings => self.render_settings_panel(ui),
                }
            });

        crate::capabilities_view::render_preview_modal(&mut self.ctrl, &ctx);
        crate::palette::render_command_palette(&mut self.ctrl, &ctx);
        crate::palette::render_shortcuts_modal(&mut self.ctrl, &ctx);
        if let Some(stop_daemon) = crate::palette::render_quit_confirm_modal(&mut self.ctrl, &ctx) {
            if stop_daemon {
                let _ = self.ctrl.stop_daemon_and_quit();
                let _ = self.ctrl.drain_requests();
                let _ = self.bridge.stop_daemon_sync();
            }
            self.allow_close_once = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if hovered_count > 0 {
            egui::Area::new(egui::Id::unique("swarmoo_drop_overlay"))
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .order(egui::Order::Foreground)
                .interactable(false)
                .show(&ctx, |ui| {
                    Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 232))
                        .stroke(egui::Stroke::new(2.0, ACCENT))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(36, 24))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(if is_zh {
                                    format!("释放以导入 {hovered_count} 个目录（自动识别项目或 SKILL.md 技能包）")
                                } else {
                                    format!("Drop to import {hovered_count} folder(s) — auto-detects Projects or SKILL.md packs")
                                })
                                .strong()
                                .size(16.0)
                                .color(Color32::WHITE),
                            );
                        });
                });
        }

        render_toast_overlay(&ctx, &mut self.ctrl.toast, now);
        self.flush_requests();
        let _ = (ACCENT, PURPLE);
    }
}

/// Keeps the sidebar project scroll bounded so `GLOBAL` (`Settings`) never clips at `1024x700`.
pub fn sidebar_project_scroll_max_height(avail_height: f32, lower_sections_height: f32) -> f32 {
    (avail_height - lower_sections_h_floor(lower_sections_height)).clamp(76.0, 230.0)
}

fn lower_sections_h_floor(lower_sections_height: f32) -> f32 {
    lower_sections_height.max(220.0)
}

/// Only highlights enabled tabs in the collapsed 48px sidebar rail.
pub fn collapsed_rail_tab_active(active_tab: NavTab, tab: NavTab, has_projects: bool) -> bool {
    if !has_projects && matches!(tab, NavTab::Kanban | NavTab::Bots | NavTab::Chat) {
        return false;
    }
    active_tab == tab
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
