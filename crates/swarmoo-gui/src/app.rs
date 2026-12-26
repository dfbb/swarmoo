use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, CentralPanel, FontData, FontDefinitions, FontFamily, Panel, RichText};
use swarmoo_core::{
    BotRole, ConfigPatch, CustomLlmApiConfig, EngineKind, IpcRequest, JrpgTheme, ModelSlot,
    PaseoMode, PowCommandResult, PowEvidence, ProjectSpec, ResetCardHookConfig, SafetyMode,
    SwarmooPaths, TaskSpec, TaskStatus, i18n as core_i18n,
};

use crate::assets::{JETBRAINS_MONO_BOLD, JETBRAINS_MONO_REGULAR, SpriteAtlas};
use crate::controller::{CloseAction, GuiController, NavTab};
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
        ui.heading(core_i18n::t(loc, "nav.projects"));
        ui.separator();

        for proj in self.ctrl.snapshot.projects.clone() {
            let selected = self.ctrl.selected_project_id.as_deref() == Some(proj.id.as_str());
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(selected, format!("{} ({})", proj.name, proj.id))
                    .clicked()
                {
                    self.ctrl.selected_project_id = Some(proj.id.clone());
                }
                ui.label(core_i18n::theme_label(loc, proj.jrpg_theme));
                ui.label(format!("{:?}", proj.safety_mode));
            });
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.proj_name);
        });
        ui.horizontal(|ui| {
            ui.label("Repo:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.proj_repo);
            if ui.button(core_i18n::t(loc, "action.browse")).clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                self.ctrl.drafts.proj_repo = dir.display().to_string();
            }
        });
        let theme_val = {
            let theme = self
                .ctrl
                .drafts
                .proj_theme
                .get_or_insert(JrpgTheme::HeroesDemonLord);
            ui.horizontal(|ui| {
                ui.label("Theme:");
                for t in [
                    JrpgTheme::HeroesDemonLord,
                    JrpgTheme::Office,
                    JrpgTheme::Classroom,
                ] {
                    ui.selectable_value(theme, t, core_i18n::theme_label(loc, t));
                }
            });
            *theme
        };
        let safety_val = {
            let safety = self
                .ctrl
                .drafts
                .proj_safety
                .get_or_insert(SafetyMode::Tiered);
            ui.horizontal(|ui| {
                ui.label("Safety:");
                ui.selectable_value(safety, SafetyMode::Tiered, "Tiered");
                ui.selectable_value(safety, SafetyMode::Yolo, "Yolo");
            });
            *safety
        };
        if ui.button(core_i18n::t(loc, "action.create")).clicked()
            && !self.ctrl.drafts.proj_name.is_empty()
        {
            let name = self.ctrl.drafts.proj_name.clone();
            let repo = PathBuf::from(&self.ctrl.drafts.proj_repo);
            self.ctrl.upsert_project(ProjectSpec {
                id: None,
                name,
                primary_repo_path: repo,
                readonly_repos: vec![],
                safety_mode: safety_val,
                jrpg_theme: theme_val,
                template_source: None,
                config_json: None,
            });
        }

        ui.separator();
        ui.label("Paseo Orchestration");
        let mode_val = {
            let mode = self
                .ctrl
                .drafts
                .paseo_mode
                .get_or_insert(PaseoMode::PlanAndDelegate);
            ui.horizontal(|ui| {
                ui.selectable_value(mode, PaseoMode::PlanAndDelegate, "Plan & Delegate");
                ui.selectable_value(mode, PaseoMode::LeadSidekick, "Lead + Sidekick");
                ui.selectable_value(mode, PaseoMode::ExecutorAdvisor, "Executor + Advisor");
            });
            *mode
        };
        ui.text_edit_singleline(&mut self.ctrl.drafts.paseo_goal);
        if ui.button("Start Paseo").clicked()
            && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
        {
            let goal = self.ctrl.drafts.paseo_goal.clone();
            self.ctrl.start_paseo(pid, mode_val, goal);
        }

        ui.separator();
        ui.label("Project Template ZIP");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.ctrl.drafts.template_path);
            if ui.button(core_i18n::t(loc, "action.browse")).clicked()
                && let Some(file) = rfd::FileDialog::new().pick_file()
            {
                self.ctrl.drafts.template_path = file.display().to_string();
            }
        });
        ui.horizontal(|ui| {
            if ui.button(core_i18n::t(loc, "action.export")).clicked()
                && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
            {
                self.ctrl
                    .export_template(pid, PathBuf::from(&self.ctrl.drafts.template_path));
            }
            ui.text_edit_singleline(&mut self.ctrl.drafts.template_repo);
            if ui.button(core_i18n::t(loc, "action.import")).clicked() {
                self.ctrl.import_template(
                    PathBuf::from(&self.ctrl.drafts.template_path),
                    PathBuf::from(&self.ctrl.drafts.template_repo),
                );
            }
        });
    }

    fn render_bots_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.bots"));
            if ui.button("Heroes").clicked() {
                self.ctrl.set_project_theme(JrpgTheme::HeroesDemonLord);
            }
            if ui.button("Office").clicked() {
                self.ctrl.set_project_theme(JrpgTheme::Office);
            }
            if ui.button("Classroom").clicked() {
                self.ctrl.set_project_theme(JrpgTheme::Classroom);
            }
        });

        let map_w = ui.available_width().max(260.0);
        let map_h = 180.0;
        let (map_rect_egui, _) = ui.allocate_exact_size(egui::Vec2::new(map_w, map_h), egui::Sense::hover());
        let bots = self.ctrl.active_project_bots();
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
        // Overlay interactive JRPG map directly over allocated slot.
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(map_rect_egui));
        if let Some(hit) = render_jrpg_map(&mut child, &self.atlas, &mut self.textures, &layout, loc)
        {
            self.ctrl.apply_map_hit(hit);
        }

        ui.horizontal(|ui| {
            let (engine_val, role_val, slot_val) = {
                let engine = self.ctrl.drafts.bot_engine.get_or_insert(EngineKind::Codex);
                let role = self.ctrl.drafts.bot_role.get_or_insert(BotRole::Worker);
                let slot = self.ctrl.drafts.bot_slot.get_or_insert(ModelSlot::Coder);
                egui::ComboBox::from_id_salt("bot_engine")
                    .selected_text(format!("{engine:?}"))
                    .show_ui(ui, |ui| {
                        for e in [
                            EngineKind::ClaudeCode,
                            EngineKind::Codex,
                            EngineKind::Agy,
                            EngineKind::OpenCode,
                            EngineKind::Pi,
                            EngineKind::DshTui,
                        ] {
                            ui.selectable_value(engine, e, format!("{e:?}"));
                        }
                    });
                egui::ComboBox::from_id_salt("bot_role")
                    .selected_text(format!("{role:?}"))
                    .show_ui(ui, |ui| {
                        for r in [BotRole::Admin, BotRole::Worker, BotRole::Reviewer] {
                            ui.selectable_value(role, r, format!("{r:?}"));
                        }
                    });
                egui::ComboBox::from_id_salt("bot_slot")
                    .selected_text(format!("{slot:?}"))
                    .show_ui(ui, |ui| {
                        for s in [
                            ModelSlot::Planner,
                            ModelSlot::Coder,
                            ModelSlot::Reviewer,
                            ModelSlot::AutomationSummarizer,
                        ] {
                            ui.selectable_value(slot, s, format!("{s:?}"));
                        }
                    });
                (*engine, *role, *slot)
            };
            if ui.button(core_i18n::t(loc, "action.spawn")).clicked()
                && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
            {
                self.ctrl
                    .quick_spawn_bot(pid, engine_val, role_val, slot_val);
            }
            if ui.button(core_i18n::t(loc, "action.ctrl_c")).clicked()
                && let Some(bot_id) = self.ctrl.selected_bot_id.clone()
            {
                self.ctrl.enqueue(IpcRequest::PtyInput {
                    bot_id,
                    bytes: vec![0x03],
                });
            }
        });

        ui.horizontal_wrapped(|ui| {
            for bot in &bots {
                let is_sel = self.ctrl.selected_bot_id.as_deref() == Some(bot.id.as_str());
                let text = format!(
                    "{} [{}]",
                    bot.nickname,
                    core_i18n::bot_state_label(loc, bot.state)
                );
                if ui.selectable_label(is_sel, text).clicked() {
                    self.ctrl.selected_bot_id = Some(bot.id.clone());
                    self.ctrl.enqueue(IpcRequest::PtyAttach {
                        bot_id: bot.id.clone(),
                        cols: 80,
                        rows: 24,
                    });
                }
            }
            if let Some(bot_id) = self.ctrl.selected_bot_id.clone()
                && ui.button(core_i18n::t(loc, "action.teardown")).clicked()
            {
                self.ctrl.teardown_bot(bot_id);
            }
        });

        if let Some(bot_id) = self.ctrl.selected_bot_id.clone() {
            let term = self
                .ctrl
                .terminals
                .entry(bot_id.clone())
                .or_insert_with(|| TerminalCanvasState::new(80, 24, DEFAULT_MAX_SCROLLBACK));
            let out = render_terminal_canvas(ui, term, 13.0);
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
            ui.label("Select or spawn a Bot to attach its live PTY canvas.");
        }
    }

    fn render_chat_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.heading(core_i18n::t(loc, "nav.chat"));
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.ctrl.selected_channel_id == "main", "main")
                .clicked()
            {
                self.ctrl.select_chat_channel("main");
            }
            for task in self.ctrl.snapshot.tasks.clone() {
                let ch = format!("swarm:{}", task.id);
                if ui
                    .selectable_label(self.ctrl.selected_channel_id == ch, &ch)
                    .clicked()
                {
                    self.ctrl.select_chat_channel(ch);
                }
            }
            ui.text_edit_singleline(&mut self.ctrl.drafts.channel_input);
            if ui.button("Switch").clicked() && !self.ctrl.drafts.channel_input.is_empty() {
                self.ctrl
                    .select_chat_channel(self.ctrl.drafts.channel_input.clone());
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                for msg in self
                    .ctrl
                    .chat_messages
                    .iter()
                    .filter(|m| m.channel_id == self.ctrl.selected_channel_id)
                {
                    ui.label(format!(
                        "[{}] {}: {}",
                        msg.priority, msg.sender_bot_id, msg.content
                    ));
                }
            });
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.ctrl.drafts.chat_input);
            if ui.button(core_i18n::t(loc, "action.send")).clicked()
                && !self.ctrl.drafts.chat_input.is_empty()
                && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
            {
                let content = std::mem::take(&mut self.ctrl.drafts.chat_input);
                self.ctrl.post_chat(pid, content);
            }
        });
    }

    fn render_inbox_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.heading(core_i18n::t(loc, "nav.inbox"));
        ui.label(format!(
            "{}: {}",
            core_i18n::t(loc, "inbox.folded"),
            self.ctrl.folded_inbox_count()
        ));
        ui.horizontal(|ui| {
            ui.label("Note:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.inbox_note);
        });
        ui.separator();
        let items: Vec<_> = self.ctrl.visible_user_inbox().into_iter().cloned().collect();
        let note = if self.ctrl.drafts.inbox_note.is_empty() {
            None
        } else {
            Some(self.ctrl.drafts.inbox_note.clone())
        };
        for item in items {
            ui.group(|ui| {
                ui.label(RichText::new(format!("{:?} · {} · {:?}", item.category, item.id, item.status)).strong());
                ui.label(&item.payload_json);
                if let Some(pow) = &item.pow_evidence_json {
                    ui.monospace(pow);
                }
                ui.horizontal(|ui| {
                    if ui.button(core_i18n::t(loc, "action.approve")).clicked() {
                        self.ctrl.resolve_inbox(&item.id, true, note.clone());
                    }
                    if ui.button(core_i18n::t(loc, "action.reject")).clicked() {
                        self.ctrl.resolve_inbox(&item.id, false, note.clone());
                    }
                    if ui.button(core_i18n::t(loc, "action.resolve")).clicked() {
                        self.ctrl.resolve_inbox(&item.id, true, note.clone());
                    }
                });
            });
        }
    }

    fn render_kanban_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.heading(core_i18n::t(loc, "nav.kanban"));
        let counts = {
            let cols = self.ctrl.kanban_columns();
            [
                ("Pending", cols.pending.into_iter().cloned().collect::<Vec<_>>()),
                ("InProgress", cols.in_progress.into_iter().cloned().collect()),
                ("Review", cols.ready_for_review.into_iter().cloned().collect()),
                ("Rework", cols.rework.into_iter().cloned().collect()),
                ("Done", cols.done.into_iter().cloned().collect()),
                ("Blocked", cols.blocked.into_iter().cloned().collect()),
                ("Escalated", cols.escalated.into_iter().cloned().collect()),
            ]
        };
        egui::ScrollArea::horizontal().show(ui, |ui| {
            ui.horizontal_top(|ui| {
                for (name, tasks) in counts {
                    ui.vertical(|ui| {
                        ui.set_min_width(140.0);
                        ui.label(RichText::new(format!("{name} ({})", tasks.len())).strong());
                        for t in tasks {
                            ui.group(|ui| {
                                ui.label(&t.title);
                                ui.small(format!("id: {} · reviews: {}", t.id, t.review_rounds));
                            });
                        }
                    });
                }
            });
        });

        ui.separator();
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.ctrl.drafts.task_title);
            if ui.button("Add Task").clicked()
                && !self.ctrl.drafts.task_title.is_empty()
                && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
            {
                let title = std::mem::take(&mut self.ctrl.drafts.task_title);
                self.ctrl.upsert_task(TaskSpec {
                    id: None,
                    project_id: pid,
                    swarm_id: None,
                    title,
                    deps: vec![],
                    assignee_bot_id: None,
                    reviewer_bot_id: None,
                    branch: None,
                    status: Some(TaskStatus::Pending),
                });
            }
        });
        ui.horizontal(|ui| {
            ui.label("PoW cmd:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.pow_cmd);
            ui.label("Summary:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.pow_summary);
            ui.label("Diff stat:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.pow_diff);
            if ui.button("Submit PoW").clicked()
                && let Some(tid) = self.ctrl.snapshot.tasks.first().map(|t| t.id.clone())
            {
                self.ctrl.submit_task_pow(
                    tid,
                    PowEvidence {
                        commands: vec![PowCommandResult {
                            command: self.ctrl.drafts.pow_cmd.clone(),
                            exit_code: 0,
                            summary: self.ctrl.drafts.pow_summary.clone(),
                        }],
                        diff_stat: self.ctrl.drafts.pow_diff.clone(),
                        notes: None,
                    },
                );
            }
        });

        ui.separator();
        ui.horizontal(|ui| {
            ui.label("CAS ns:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.bb_namespace);
            ui.label("key:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.bb_key);
            ui.label("ver:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.bb_version);
            if ui.button("Get").clicked() {
                self.ctrl
                    .bb_get(self.ctrl.drafts.bb_namespace.clone(), self.ctrl.drafts.bb_key.clone());
            }
        });
        ui.text_edit_multiline(&mut self.ctrl.drafts.bb_value);
        if ui.button("CAS Set").clicked() {
            let ver = self.ctrl.drafts.bb_version.parse::<u64>().unwrap_or(0);
            self.ctrl.bb_cas_set(
                self.ctrl.drafts.bb_namespace.clone(),
                self.ctrl.drafts.bb_key.clone(),
                ver,
                self.ctrl.drafts.bb_value.clone(),
                "human",
            );
        }
        ui.horizontal(|ui| {
            ui.label("Warm FTS5:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.bb_search_query);
            if ui.button("Search").clicked()
                && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
            {
                self.ctrl
                    .bb_search(pid, self.ctrl.drafts.bb_search_query.clone(), Some("warm"), 10);
            }
        });
    }

    fn render_prompts_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.prompts"));
            if ui.button(core_i18n::t(loc, "status.refresh")).clicked() {
                self.ctrl.list_prompts();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Role:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.prompt_role);
            if ui.button(core_i18n::t(loc, "action.save")).clicked() {
                self.ctrl.save_prompt(
                    self.ctrl.drafts.prompt_role.clone(),
                    self.ctrl.drafts.prompt_content.clone(),
                );
            }
            if ui.button(core_i18n::t(loc, "action.reset")).clicked() {
                self.ctrl.reset_prompt(self.ctrl.drafts.prompt_role.clone());
            }
        });
        ui.text_edit_multiline(&mut self.ctrl.drafts.prompt_content);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("prompts.zip:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.prompt_zip_path);
            if ui.button(core_i18n::t(loc, "action.export")).clicked() {
                self.ctrl
                    .export_prompts_zip(PathBuf::from(&self.ctrl.drafts.prompt_zip_path));
            }
            if ui.button(core_i18n::t(loc, "action.import")).clicked() {
                self.ctrl
                    .import_prompts_zip(PathBuf::from(&self.ctrl.drafts.prompt_zip_path));
            }
        });
        ui.horizontal(|ui| {
            ui.label("Backup:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.prompt_backup_name);
            if ui.button(core_i18n::t(loc, "action.rollback")).clicked() {
                self.ctrl
                    .rollback_prompts(self.ctrl.drafts.prompt_backup_name.clone());
            }
        });
    }

    fn render_quota_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.horizontal(|ui| {
            ui.heading(core_i18n::t(loc, "nav.quota"));
            if ui.button(core_i18n::t(loc, "action.probe")).clicked() {
                self.ctrl.probe_quota_now();
            }
            if ui.button(core_i18n::t(loc, "action.sleepytoken_tick")).clicked()
                && let Some(pid) = self.ctrl.active_project().map(|p| p.id.clone())
            {
                self.ctrl.tick_sleepytoken(pid);
            }
        });
        for w in &self.ctrl.snapshot.quota.windows {
            ui.label(format!(
                "{:?} [{}] {:.1}% limited={} ({})",
                w.engine, w.window, w.remaining_pct, w.rate_limited, w.source
            ));
        }
        let ledger = &self.ctrl.snapshot.ledger;
        ui.label(format!(
            "Turns={} Duration={}ms BreakerTrips={}",
            ledger.total_turns, ledger.total_duration_ms, ledger.breaker_trips
        ));

        ui.separator();
        let mut sleepytoken = self.ctrl.snapshot.config.sleepytoken.clone();
        let mut changed = false;
        changed |= ui.checkbox(&mut sleepytoken.enabled, "Enable Sleepytoken").changed();
        changed |= ui
            .checkbox(&mut sleepytoken.tier1_only, "Tier-1 sandbox engines only")
            .changed();
        changed |= ui
            .checkbox(&mut sleepytoken.sources.repo_docs, "Repo TODO/ROADMAP/IDEAS.md")
            .changed();
        changed |= ui
            .checkbox(&mut sleepytoken.sources.gh_issues, "gh Issues")
            .changed();
        if changed {
            self.ctrl.update_config(ConfigPatch {
                sleepytoken: Some(sleepytoken),
                ..ConfigPatch::default()
            });
        }

        ui.separator();
        ui.label("Optional Custom OpenAI-Compatible API");
        ui.horizontal(|ui| {
            ui.label("URL:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.api_base_url);
            ui.label("Model:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.api_model);
            ui.label("Key env:");
            ui.text_edit_singleline(&mut self.ctrl.drafts.api_key_env);
            if ui.button(core_i18n::t(loc, "action.save")).clicked() {
                let api = if self.ctrl.drafts.api_base_url.is_empty() {
                    None
                } else {
                    Some(CustomLlmApiConfig {
                        base_url: self.ctrl.drafts.api_base_url.clone(),
                        model: self.ctrl.drafts.api_model.clone(),
                        api_key_env: (!self.ctrl.drafts.api_key_env.is_empty())
                            .then(|| self.ctrl.drafts.api_key_env.clone()),
                    })
                };
                self.ctrl.update_config(ConfigPatch {
                    custom_llm_api: Some(api),
                    ..ConfigPatch::default()
                });
            }
        });

        ui.separator();
        ui.label("Reset-Card Hook");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.ctrl.drafts.hook_cmd);
            ui.text_edit_singleline(&mut self.ctrl.drafts.hook_args);
            ui.text_edit_singleline(&mut self.ctrl.drafts.hook_pct);
            ui.text_edit_singleline(&mut self.ctrl.drafts.hook_window);
            ui.text_edit_singleline(&mut self.ctrl.drafts.hook_cooldown);
            if ui.button("Add Hook").clicked() && !self.ctrl.drafts.hook_cmd.is_empty() {
                let mut hooks = self.ctrl.snapshot.config.reset_card_hooks.clone();
                hooks.push(ResetCardHookConfig {
                    engine: EngineKind::Codex,
                    account_profile: None,
                    command: self.ctrl.drafts.hook_cmd.clone(),
                    args: self
                        .ctrl
                        .drafts
                        .hook_args
                        .split_whitespace()
                        .map(ToString::to_string)
                        .collect(),
                    trigger_remaining_pct: self.ctrl.drafts.hook_pct.parse().unwrap_or(10.0),
                    trigger_window: self.ctrl.drafts.hook_window.clone(),
                    cooldown_secs: self.ctrl.drafts.hook_cooldown.parse().unwrap_or(300),
                });
                self.ctrl.update_config(ConfigPatch {
                    reset_card_hooks: Some(hooks),
                    ..ConfigPatch::default()
                });
            }
        });
    }

    fn render_remote_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.heading(core_i18n::t(loc, "nav.remote"));
        let r = self.ctrl.snapshot.remote.clone();
        ui.label(format!("Enabled: {}", r.enabled));
        if let Some(url) = &r.lan_url {
            ui.label(format!("LAN: {url}"));
        }
        if let Some(url) = &r.tunnel_url {
            ui.label(format!("Tunnel: {url}"));
        }
        if let Some(err) = &r.last_error {
            ui.label(format!("Error: {err}"));
        }
        ui.horizontal(|ui| {
            ui.label("Password:");
            ui.add(egui::TextEdit::singleline(&mut self.ctrl.drafts.remote_password).password(true));
        });
        let btn_label = if r.enabled {
            core_i18n::t(loc, "remote.disable")
        } else {
            core_i18n::t(loc, "remote.enable")
        };
        if ui.button(btn_label).clicked() {
            let pw = (!self.ctrl.drafts.remote_password.is_empty())
                .then(|| self.ctrl.drafts.remote_password.clone());
            self.ctrl.toggle_remote(!r.enabled, pw);
        }
    }

    fn render_settings_panel(&mut self, ui: &mut egui::Ui) {
        let loc = self.ctrl.locale;
        ui.heading(core_i18n::t(loc, "nav.settings"));
        ui.checkbox(
            &mut self.ctrl.keep_daemon_resident_on_close,
            core_i18n::t(loc, "settings.keep_resident"),
        );
        if ui.button(core_i18n::t(loc, "lang.toggle")).clicked() {
            self.ctrl.toggle_locale();
        }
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
        let mut tiering = self.ctrl.snapshot.config.model_tiering.clone();
        ui.label("4-Slot Model Tiering");
        let mut changed = false;
        changed |= ui
            .horizontal(|ui| {
                ui.label("Planner:");
                ui.text_edit_singleline(&mut tiering.planner.model)
            })
            .inner
            .changed();
        changed |= ui
            .horizontal(|ui| {
                ui.label("Coder:");
                ui.text_edit_singleline(&mut tiering.coder.model)
            })
            .inner
            .changed();
        changed |= ui
            .horizontal(|ui| {
                ui.label("Reviewer:");
                ui.text_edit_singleline(&mut tiering.reviewer.model)
            })
            .inner
            .changed();
        changed |= ui
            .horizontal(|ui| {
                ui.label("Automation/Summarizer:");
                ui.text_edit_singleline(&mut tiering.automation_summarizer.model)
            })
            .inner
            .changed();
        if changed {
            self.ctrl.update_config(ConfigPatch {
                model_tiering: Some(tiering),
                ..ConfigPatch::default()
            });
        }
    }
}

impl eframe::App for SwarmooGuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_bridge();

        let now = ctx.input(|i| i.time);
        if now - self.last_anim_step > 0.6 {
            self.ctrl.anim_tick = self.ctrl.anim_tick.wrapping_add(1);
            self.last_anim_step = now;
        }
        ctx.request_repaint_after(Duration::from_millis(600));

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
        Panel::top("swarmoo_top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(core_i18n::t(loc, "app.title")).strong());
                ui.separator();
                ui.label(&self.ctrl.connection_status);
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

        Panel::bottom("swarmoo_status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(core_i18n::t(loc, "status.keep_daemon"));
                if let Some(banner) = &self.ctrl.status_banner {
                    ui.separator();
                    ui.label(banner);
                }
            });
        });

        Panel::left("swarmoo_nav")
            .default_size(144.0)
            .resizable(true)
            .show(ui, |ui| {
                for tab in NavTab::ALL {
                    let selected = self.ctrl.active_tab == tab;
                    if ui
                        .selectable_label(selected, core_i18n::t(loc, tab.i18n_key()))
                        .clicked()
                    {
                        self.ctrl.active_tab = tab;
                    }
                }
            });

        CentralPanel::default().show(ui, |ui| match self.ctrl.active_tab {
            NavTab::Projects => self.render_projects_panel(ui),
            NavTab::Bots => self.render_bots_panel(ui),
            NavTab::Chat => self.render_chat_panel(ui),
            NavTab::Inbox => self.render_inbox_panel(ui),
            NavTab::Kanban => self.render_kanban_panel(ui),
            NavTab::Prompts => self.render_prompts_panel(ui),
            NavTab::Quota => self.render_quota_panel(ui),
            NavTab::Remote => self.render_remote_panel(ui),
            NavTab::Settings => self.render_settings_panel(ui),
        });

        self.flush_requests();
    }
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
    let mut bold_chain = vec!["jetbrains_bold".into(), "jetbrains_regular".into()];
    if let Some(mono) = fonts.families.get(&FontFamily::Monospace) {
        bold_chain.extend(mono.iter().skip(1).cloned());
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
            .with_inner_size([1280.0, 800.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "Swarmoo",
        options,
        Box::new(move |cc| {
            let app = SwarmooGuiApp::new(cc, paths.clone())
                .map_err(|e| Box::new(std::io::Error::other(e.to_string())) as Box<dyn std::error::Error + Send + Sync>)?;
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))
}
