use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use swarmoo_core::{
    BindingScope, BotRole, BotState, EngineKind, IpcRequest, JrpgTheme, Locale, ModelSlot, i18n,
};

use crate::assets::SpriteAtlas;
use crate::controller::{FocusTarget, GuiController, NavTab};
use crate::jrpg::{MapRect, SpriteTextureCache, build_map_layout, render_jrpg_map};
use crate::terminal::{DEFAULT_MAX_SCROLLBACK, TerminalCanvasState, render_terminal_canvas};
use crate::theme::{
    BG_ELEVATED, BORDER_SUBTLE, DANGER, PURPLE, SKY, SUCCESS, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, card_frame, confirm_danger_button, primary_cta,
    segmented_control,
};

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

fn state_color(state: BotState) -> Color32 {
    match state {
        BotState::Idle => SUCCESS,
        BotState::Thinking | BotState::WaitingHuman => WARNING,
        BotState::Coding | BotState::Running | BotState::Communicating => SKY,
        BotState::Reviewing => PURPLE,
        BotState::Done => TEXT_MUTED,
        BotState::Error => DANGER,
        BotState::Sleeping => Color32::from_rgb(129, 140, 248),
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

/// Interactive Bots & Live PTY Terminal workspace with clear v2 Dual-Track onboarding,
/// 1-click quick launch (Claude / Codex / AGY), styled JRPG scene switcher, and safe lifecycle controls.
pub fn render_bots_panel(
    ctrl: &mut GuiController,
    atlas: &SpriteAtlas,
    textures: &mut SpriteTextureCache,
    ui: &mut egui::Ui,
) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let active_proj = ctrl.active_project().cloned();
    let bots = ctrl.active_project_bots();

    // Header row with styled segmented theme selector & scene toggle
    ui.horizontal(|ui| {
        ui.heading(i18n::t(loc, "nav.bots"));
        if !bots.is_empty() {
            badge(ui, bots.len().to_string(), SUCCESS);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let toggle_lbl = if ctrl.show_scene {
                i18n::t(loc, "bots.scene_hide")
            } else {
                i18n::t(loc, "bots.scene_show")
            };
            if ui.button(toggle_lbl).clicked() {
                ctrl.show_scene = !ctrl.show_scene;
            }
            if ctrl.show_scene {
                let mut cur_theme = ctrl.active_theme();
                if segmented_control(
                    ui,
                    &mut cur_theme,
                    &[
                        (
                            JrpgTheme::HeroesDemonLord,
                            theme_short(loc, JrpgTheme::HeroesDemonLord),
                        ),
                        (JrpgTheme::Office, theme_short(loc, JrpgTheme::Office)),
                        (JrpgTheme::Classroom, theme_short(loc, JrpgTheme::Classroom)),
                    ],
                ) {
                    ctrl.set_project_theme(cur_theme);
                }
            }
        });
    });
    ui.add_space(6.0);

    // Collapsible JRPG collaboration scene (compact height when 0 bots so quick-launch stays prominent)
    if ctrl.show_scene {
        let map_w = ui.available_width().max(260.0);
        let map_h = if bots.is_empty() { 156.0 } else { 196.0 };
        let (map_rect_egui, _) =
            ui.allocate_exact_size(egui::Vec2::new(map_w, map_h), egui::Sense::hover());
        let bubbles = ctrl.bubble_messages();
        let layout = build_map_layout(
            ctrl.active_theme(),
            MapRect {
                x: map_rect_egui.min.x,
                y: map_rect_egui.min.y,
                w: map_rect_egui.width(),
                h: map_rect_egui.height(),
            },
            &bots,
            &bubbles,
            ctrl.selected_bot_id.as_deref(),
            ctrl.anim_tick,
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(map_rect_egui));
        if let Some(hit) = render_jrpg_map(&mut child, atlas, textures, &layout, loc) {
            ctrl.apply_map_hit(hit);
        }
        ui.add_space(6.0);
    }

    // Spawn Bot toolbar (supports Enter to spawn immediately)
    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let mut engine_val = *ctrl.drafts.bot_engine.get_or_insert(EngineKind::Codex);
        let mut role_val = *ctrl.drafts.bot_role.get_or_insert(BotRole::Worker);
        let prev_role = role_val;
        let mut slot_val = *ctrl
            .drafts
            .bot_slot
            .get_or_insert(role_val.default_model_slot());
        let mut spawn_now = false;

        ui.horizontal_wrapped(|ui| {
            let nick_resp = ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.bot_nickname)
                    .desired_width(148.0)
                    .min_size(egui::vec2(148.0, 28.0))
                    .hint_text(i18n::t(loc, "bots.nickname")),
            );
            if ctrl.focus_next == Some(FocusTarget::BotNickname) {
                nick_resp.request_focus();
                ctrl.focus_next = None;
            }
            if nick_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                spawn_now = true;
            }

            egui::ComboBox::from_id_salt("bot_engine")
                .width(126.0)
                .selected_text(engine_display(engine_val))
                .show_ui(ui, |ui| {
                    for e in [
                        EngineKind::ClaudeCode,
                        EngineKind::Codex,
                        EngineKind::Agy,
                        EngineKind::OpenCode,
                        EngineKind::Pi,
                        EngineKind::DshTui,
                    ] {
                        ui.selectable_value(&mut engine_val, e, engine_display(e));
                    }
                });

            egui::ComboBox::from_id_salt("bot_role")
                .width(104.0)
                .selected_text(i18n::bot_role_label(loc, role_val))
                .show_ui(ui, |ui| {
                    for r in [
                        BotRole::Worker,
                        BotRole::Planner,
                        BotRole::Reviewer,
                        BotRole::Admin,
                    ] {
                        ui.selectable_value(&mut role_val, r, i18n::bot_role_label(loc, r));
                    }
                });

            if role_val != prev_role {
                slot_val = role_val.default_model_slot();
                ctrl.drafts.bot_bare_profile = role_val.default_bare_profile();
            }

            let has_proj = active_proj.is_some();
            if primary_cta(
                ui,
                format!("+ {}", i18n::t(loc, "action.spawn")),
                has_proj,
                if is_zh {
                    "请先创建或选择一个项目"
                } else {
                    "Create or select a project first"
                },
            )
            .clicked()
            {
                spawn_now = true;
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let adv_lbl = if ctrl.drafts.bot_show_advanced {
                    format!("▾ {}", i18n::t(loc, "ui.advanced"))
                } else {
                    format!("▸ {}", i18n::t(loc, "ui.advanced"))
                };
                if ui.selectable_label(ctrl.drafts.bot_show_advanced, adv_lbl).clicked() {
                    ctrl.drafts.bot_show_advanced = !ctrl.drafts.bot_show_advanced;
                }
            });
        });

        if spawn_now && let Some(pid) = active_proj.as_ref().map(|p| p.id.clone()) {
            ctrl.quick_spawn_bot(pid, engine_val, role_val, slot_val);
        }

        if ctrl.drafts.bot_show_advanced {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(if is_zh { "模型槽位:" } else { "Slot:" })
                        .small()
                        .color(TEXT_MUTED),
                );
                egui::ComboBox::from_id_salt("bot_slot")
                    .width(120.0)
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
                ui.checkbox(&mut ctrl.drafts.bot_bare_profile, i18n::t(loc, "bots.bare_profile"));
                ui.checkbox(&mut ctrl.drafts.bot_mcp, i18n::t(loc, "bots.mcp"));
                if let Some(pid) = active_proj.as_ref().map(|p| p.id.clone())
                    && ui.small_button(i18n::t(loc, "cap.preview_ctx")).clicked()
                {
                    ctrl.preview_capabilities(pid, role_val, ctrl.selected_bot_id.clone(), None);
                }
            });
            if let Some(pid) = active_proj.as_ref().map(|p| p.id.clone()) {
                ui.add_space(4.0);
                crate::capabilities_view::render_binding_chips_bar(
                    ctrl,
                    ui,
                    BindingScope::Role(role_val),
                    &pid,
                );
            }
        }

        ctrl.drafts.bot_engine = Some(engine_val);
        ctrl.drafts.bot_role = Some(role_val);
        ctrl.drafts.bot_slot = Some(slot_val);
    });

    ui.add_space(6.0);

    // If 0 bots exist, show crisp v2 Dual-Track guidance + 1-click engine launch buttons!
    if bots.is_empty() {
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(
                    RichText::new(i18n::t(loc, "bots.empty_title"))
                        .strong()
                        .size(15.0)
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(i18n::t(loc, "bots.empty_subtitle")).color(TEXT_SECONDARY),
                );
                ui.add_space(10.0);
                if let Some(pid) = active_proj.as_ref().map(|p| p.id.clone()) {
                    ui.horizontal_wrapped(|ui| {
                        for (eng, label, col) in [
                            (EngineKind::ClaudeCode, "Claude Code", WARNING),
                            (EngineKind::Codex, "Codex", SUCCESS),
                            (EngineKind::Agy, "AGY", SKY),
                        ] {
                            let btn_txt = format!("+ {} {}", i18n::t(loc, "bots.quick_launch"), label);
                            let btn = egui::Button::new(
                                RichText::new(btn_txt).strong().color(Color32::WHITE),
                            )
                            .fill(BG_ELEVATED)
                            .stroke(Stroke::new(1.2, col.linear_multiply(0.85)))
                            .corner_radius(CornerRadius::same(6));
                            if ui.add(btn).clicked() {
                                ctrl.quick_spawn_bot(
                                    pid.clone(),
                                    eng,
                                    BotRole::Worker,
                                    BotRole::Worker.default_model_slot(),
                                );
                            }
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!("{} →", i18n::t(loc, "chat.create_task_cta")))
                                        .color(TEXT_SECONDARY),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            ctrl.drafts.bb_subtab = 0;
                            ctrl.on_tab_selected(NavTab::Kanban);
                            ctrl.focus_next = Some(FocusTarget::TaskTitle);
                        }
                    });
                }
            });
        });
        return;
    }

    // Bot selector tabs + lifecycle controls
    let selected_bot = ctrl
        .selected_bot_id
        .as_deref()
        .and_then(|id| bots.iter().find(|b| b.id == id))
        .cloned();

    ui.horizontal_wrapped(|ui| {
        for bot in &bots {
            let is_sel = ctrl.selected_bot_id.as_deref() == Some(bot.id.as_str());
            let dot_color = state_color(bot.state);
            let expr_tex = textures.get_or_load(
                ui.ctx(),
                atlas,
                atlas.expression_icon(bot.state),
            );
            let label = format!(
                "{} [{} · {}]",
                bot.nickname,
                engine_short(bot.engine),
                i18n::bot_state_label(loc, bot.state)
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
                ctrl.selected_bot_id = Some(bot.id.clone());
                ctrl.enqueue(IpcRequest::PtyAttach {
                    bot_id: bot.id.clone(),
                    cols: 100,
                    rows: 30,
                });
            }
        }

        if let Some(bot) = &selected_bot {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let del_key = format!("del_bot:{}", bot.id);
                if confirm_danger_button(ui, &mut ctrl.confirm_delete_key, &del_key, loc) {
                    ctrl.delete_bot(bot.id.clone());
                }
                if ui.button(i18n::t(loc, "action.teardown")).clicked() {
                    ctrl.teardown_bot(bot.id.clone());
                }
                if ui.button(i18n::t(loc, "action.ctrl_c")).clicked() {
                    ctrl.enqueue(IpcRequest::PtyInput {
                        bot_id: bot.id.clone(),
                        bytes: vec![0x03],
                    });
                }
                if ui
                    .button(RichText::new(i18n::t(loc, "action.restart")).color(SKY))
                    .clicked()
                {
                    ctrl.restart_bot(bot.id.clone());
                }
            });
        }
    });

    // Actionable stopped/error banner (fully localized)
    if let Some(bot) = &selected_bot
        && matches!(bot.state, BotState::Done | BotState::Error)
    {
        ui.add_space(4.0);
        Frame::new()
            .fill(Color32::from_rgb(56, 36, 22))
            .stroke(Stroke::new(1.0, WARNING.linear_multiply(0.6)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let msg = if is_zh {
                        format!(
                            "机器人「{}」（{}）当前为「{}」状态。",
                            bot.nickname,
                            engine_display(bot.engine),
                            i18n::bot_state_label(loc, bot.state)
                        )
                    } else {
                        format!(
                            "Bot '{}' ({}) is currently {}.",
                            bot.nickname,
                            engine_display(bot.engine),
                            i18n::bot_state_label(loc, bot.state)
                        )
                    };
                    ui.label(RichText::new(msg).color(Color32::from_rgb(253, 224, 71)));
                    if ui.small_button(i18n::t(loc, "action.restart")).clicked() {
                        ctrl.restart_bot(bot.id.clone());
                    }
                });
            });
    }

    ui.add_space(6.0);

    if let Some(bot_id) = ctrl.selected_bot_id.clone() {
        let term = ctrl
            .terminals
            .entry(bot_id.clone())
            .or_insert_with(|| TerminalCanvasState::new(100, 30, DEFAULT_MAX_SCROLLBACK));
        let out = render_terminal_canvas(ui, term, 13.5);
        if let Some((cols, rows)) = out.resized {
            ctrl.enqueue(IpcRequest::PtyResize {
                bot_id: bot_id.clone(),
                cols,
                rows,
            });
        }
        if !out.bytes_to_send.is_empty() {
            ctrl.enqueue(IpcRequest::PtyInput {
                bot_id,
                bytes: out.bytes_to_send,
            });
        }
    }
    let _ = BORDER_SUBTLE;
}
