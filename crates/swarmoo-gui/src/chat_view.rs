use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use swarmoo_core::{Locale, i18n};

use crate::controller::{FocusTarget, GuiController, NavTab};
use crate::theme::{
    ACCENT, BG_ELEVATED, BG_SIDEBAR, BG_SURFACE, BORDER_SUBTLE, SKY, SUCCESS,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, accent_button, badge, engine_color,
    engine_short, format_ts, primary_cta, sidebar_nav_row, task_status_color,
};

/// Consumes a bare `Enter` key press (ignoring `Shift`, `Command`, `Ctrl`, and `Alt` chords)
/// so `Shift+Enter` remains available to `TextEdit::multiline` for inserting newlines.
pub fn consume_plain_enter(i: &mut egui::InputState) -> bool {
    let Some(idx) = i.events.iter().position(|ev| {
        matches!(
            ev,
            egui::Event::Key {
                key: egui::Key::Enter,
                pressed: true,
                modifiers,
                ..
            } if !modifiers.shift && !modifiers.command && !modifiers.ctrl && !modifiers.alt
        )
    }) else {
        return false;
    };
    i.events.remove(idx);
    true
}

fn append_mention(input: &mut String, mention: &str) {
    if !input.is_empty() && !input.ends_with(' ') {
        input.push(' ');
    }
    input.push_str(mention);
    input.push(' ');
}

/// Scalable 2-pane Project Chat: searchable left Channel Rail (#main + Task Threads)
/// + contextual right conversation pane with distinct System/Human/Bot message styles and 0-bot guidance.
pub fn render_chat_panel(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let bots = ctrl.active_project_bots();
    let active_proj = ctrl.active_project().cloned();
    let active_pid = active_proj.as_ref().map(|p| p.id.clone());

    let project_tasks: Vec<_> = ctrl
        .snapshot
        .tasks
        .iter()
        .filter(|t| active_pid.as_deref().is_none_or(|p| t.project_id == p))
        .cloned()
        .collect();

    let total_h = ui.available_height().max(260.0);
    let rail_w = 216.0_f32.min((ui.available_width() * 0.28).max(168.0));

    ui.horizontal_top(|ui| {
        // LEFT: Scalable Channel Rail
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(rail_w - 22.0);
                ui.set_min_height(total_h - 4.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(i18n::t(loc, "chat.channels"))
                            .small()
                            .strong()
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);

                    if project_tasks.len() >= 3 {
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.chat_channel_query)
                                .desired_width(f32::INFINITY)
                                .hint_text(if is_zh { "筛选频道..." } else { "Filter channels..." }),
                        );
                        ui.add_space(4.0);
                    }

                    // Pinned #main channel
                    if sidebar_nav_row(
                        ui,
                        "# main",
                        None,
                        ctrl.selected_channel_id == "main",
                        true,
                    )
                    .clicked()
                    {
                        ctrl.select_chat_channel("main");
                    }

                    if !project_tasks.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(if is_zh { "任务频道" } else { "TASK THREADS" })
                                .small()
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(3.0);

                        let q = ctrl.chat_channel_query.trim().to_ascii_lowercase();
                        egui::ScrollArea::vertical()
                            .id_salt("chat_channels_scroll")
                            .max_height((total_h - 110.0).max(120.0))
                            .show(ui, |ui| {
                                for task in &project_tasks {
                                    if !q.is_empty() && !task.title.to_ascii_lowercase().contains(&q)
                                    {
                                        continue;
                                    }
                                    let ch = format!("swarm:{}", task.id);
                                    let is_sel = ctrl.selected_channel_id == ch;
                                    let resp = sidebar_nav_row(
                                        ui,
                                        &format!("# {}", task.title),
                                        Some(("●".into(), task_status_color(task.status))),
                                        is_sel,
                                        true,
                                    )
                                    .on_hover_text(format!(
                                        "{} ({})",
                                        task.title,
                                        i18n::task_status_label(loc, task.status)
                                    ));
                                    if resp.clicked() {
                                        ctrl.select_chat_channel(ch);
                                    }
                                }
                            });
                    }
                });
            });

        ui.add_space(8.0);

        // RIGHT: Contextual Conversation Pane
        ui.vertical(|ui| {
            let right_w = ui.available_width().max(240.0);
            ui.set_width(right_w);

            // Pinned Channel Context Header
            let linked_task = ctrl
                .selected_channel_id
                .strip_prefix("swarm:")
                .and_then(|tid| project_tasks.iter().find(|t| t.id == tid));

            ui.horizontal(|ui| {
                if let Some(task) = linked_task {
                    ui.label(
                        RichText::new(format!("# {}", task.title))
                            .strong()
                            .size(15.0)
                            .color(TEXT_PRIMARY),
                    );
                    badge(
                        ui,
                        i18n::task_status_label(loc, task.status),
                        task_status_color(task.status),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button(i18n::t(loc, "inbox.open_task")).clicked() {
                            ctrl.selected_task_id = Some(task.id.clone());
                            ctrl.drafts.bb_subtab = 0;
                            ctrl.on_tab_selected(NavTab::Kanban);
                        }
                    });
                } else {
                    ui.label(
                        RichText::new("# main")
                            .strong()
                            .size(16.0)
                            .color(TEXT_PRIMARY),
                    );
                    if let Some(proj) = &active_proj {
                        badge(ui, &proj.name, ACCENT);
                    }
                    let bot_pill = if is_zh {
                        format!("{} 个在线 Bot", bots.len())
                    } else if bots.len() == 1 {
                        "1 Bot".into()
                    } else {
                        format!("{} Bots", bots.len())
                    };
                    badge(
                        ui,
                        bot_pill,
                        if bots.is_empty() { WARNING } else { SUCCESS },
                    );
                }
            });
            ui.add_space(4.0);
            ui.separator();

            // 0-Bot guidance banner (fixes R0 silent shouting into empty room!)
            let banner_reserve: f32 = if bots.is_empty() { 48.0 } else { 0.0 };
            if bots.is_empty() {
                ui.add_space(4.0);
                Frame::new()
                    .fill(Color32::from_rgb(44, 34, 18))
                    .stroke(Stroke::new(1.0, WARNING.linear_multiply(0.55)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(i18n::t(loc, "chat.no_bots_banner"))
                                    .small()
                                    .color(Color32::from_rgb(253, 224, 71)),
                            );
                            if ui
                                .small_button(i18n::t(loc, "chat.launch_bot_cta"))
                                .clicked()
                            {
                                ctrl.on_tab_selected(NavTab::Bots);
                            }
                            if ui
                                .small_button(i18n::t(loc, "chat.create_task_cta"))
                                .clicked()
                            {
                                ctrl.drafts.bb_subtab = 0;
                                ctrl.on_tab_selected(NavTab::Kanban);
                                ctrl.focus_next = Some(FocusTarget::TaskTitle);
                            }
                        });
                    });
            }

            // Message feed
            let feed_h = (ui.available_height() - 92.0 - banner_reserve.min(12.0)).max(160.0);
            let (_, feed_rect) = ui.allocate_space(egui::vec2(ui.available_width(), feed_h));
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(feed_rect)
                    .layout(Layout::top_down(Align::Min)),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("chat_feed_scroll")
                        .auto_shrink([false, false])
                        .max_height(feed_h)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let msgs: Vec<_> = ctrl
                                .chat_messages
                                .iter()
                                .filter(|m| {
                                    m.channel_id == ctrl.selected_channel_id
                                        && active_pid
                                            .as_deref()
                                            .is_none_or(|pid| m.project_id == pid)
                                })
                                .cloned()
                                .collect();

                            if msgs.is_empty() {
                                ui.add_space(16.0);
                                ui.label(
                                    RichText::new(i18n::t(loc, "chat.empty_channel"))
                                        .color(TEXT_MUTED),
                                );
                            } else {
                                ui.add_space(4.0);
                                for msg in msgs {
                                    if msg.sender_bot_id == "daemon"
                                        || msg.sender_bot_id == "system"
                                    {
                                        // Distinct muted inline system telemetry row (NEVER styled as Human!)
                                        Frame::new()
                                            .fill(Color32::from_rgb(18, 23, 33))
                                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::symmetric(10, 5))
                                            .show(ui, |ui| {
                                                ui.set_min_width(ui.available_width());
                                                ui.horizontal_wrapped(|ui| {
                                                    badge(ui, "Swarmoo", TEXT_MUTED);
                                                    ui.label(
                                                        RichText::new(&msg.content)
                                                            .small()
                                                            .color(TEXT_SECONDARY),
                                                    );
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(format_ts(
                                                                    msg.created_at,
                                                                ))
                                                                .small()
                                                                .color(TEXT_MUTED),
                                                            );
                                                        },
                                                    );
                                                });
                                            });
                                        ui.add_space(5.0);
                                    } else if msg.sender_bot_id == "human" {
                                        // Clean human bubble (subtle tint, NOT jarring glowing alert box!)
                                        Frame::new()
                                            .fill(Color32::from_rgb(26, 36, 56))
                                            .stroke(Stroke::new(
                                                1.0,
                                                ACCENT.linear_multiply(0.45),
                                            ))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::symmetric(12, 8))
                                            .show(ui, |ui| {
                                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(if is_zh {
                                                                "你"
                                                            } else {
                                                                "You"
                                                            })
                                                            .strong()
                                                            .color(Color32::from_rgb(147, 197, 253)),
                                                        );
                                                        ui.label(
                                                            RichText::new(format_ts(msg.created_at))
                                                                .small()
                                                                .color(TEXT_MUTED),
                                                        );
                                                    });
                                                    ui.label(
                                                        RichText::new(&msg.content)
                                                            .color(TEXT_PRIMARY),
                                                    );
                                                });
                                            });
                                        ui.add_space(6.0);
                                    } else {
                                        // Bot message card with engine accent
                                        let (sender_name, sender_color) = if let Some(b) =
                                            bots.iter().find(|b| b.id == msg.sender_bot_id)
                                        {
                                            (
                                                format!(
                                                    "{} [{}]",
                                                    b.nickname,
                                                    engine_short(b.engine)
                                                ),
                                                engine_color(b.engine),
                                            )
                                        } else {
                                            (msg.sender_bot_id.clone(), SKY)
                                        };
                                        Frame::new()
                                            .fill(BG_SURFACE)
                                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::symmetric(12, 8))
                                            .show(ui, |ui| {
                                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(sender_name)
                                                                .strong()
                                                                .color(sender_color),
                                                        );
                                                        ui.label(
                                                            RichText::new(format_ts(msg.created_at))
                                                                .small()
                                                                .color(TEXT_MUTED),
                                                        );
                                                    });
                                                    ui.label(
                                                        RichText::new(&msg.content)
                                                            .color(TEXT_PRIMARY),
                                                    );
                                                });
                                            });
                                        ui.add_space(6.0);
                                    }
                                }
                            }
                        });
                },
            );

            ui.separator();
            // Quick @mention chips (refocus input immediately on click!)
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(i18n::t(loc, "chat.mention_label"))
                        .small()
                        .color(TEXT_MUTED),
                );
                if ui.small_button("@all").clicked() {
                    append_mention(&mut ctrl.drafts.chat_input, "@all");
                    ctrl.focus_next = Some(FocusTarget::ChatInput);
                }
                for bot in &bots {
                    let chip = format!("@{}", bot.nickname);
                    if ui.small_button(&chip).clicked() {
                        append_mention(&mut ctrl.drafts.chat_input, &chip);
                        ctrl.focus_next = Some(FocusTarget::ChatInput);
                    }
                }
            });

            // Composer (Enter sends, Shift+Enter inserts newline)
            ui.horizontal(|ui| {
                let input_w = (ui.available_width() - 96.0).max(180.0);
                let input_id = ui.make_persistent_id("chat_composer_input");
                let is_focused = ui.memory(|m| m.has_focus(input_id));
                let enter_submit = is_focused && ui.input_mut(consume_plain_enter);
                let resp = ui.add(
                    egui::TextEdit::multiline(&mut ctrl.drafts.chat_input)
                        .id(input_id)
                        .desired_width(input_w)
                        .desired_rows(1)
                        .hint_text(i18n::t(loc, "chat.placeholder")),
                );
                if ctrl.focus_next == Some(FocusTarget::ChatInput) {
                    resp.request_focus();
                    ctrl.focus_next = None;
                }
                let can_send = !ctrl.drafts.chat_input.trim().is_empty() && active_pid.is_some();
                let send_clicked = primary_cta(
                    ui,
                    i18n::t(loc, "action.send"),
                    can_send,
                    if is_zh { "请输入消息内容" } else { "Type a message first" },
                )
                .clicked();
                if (enter_submit || send_clicked)
                    && !ctrl.drafts.chat_input.trim().is_empty()
                    && let Some(pid) = active_pid
                {
                    let content = std::mem::take(&mut ctrl.drafts.chat_input)
                        .trim()
                        .to_string();
                    ctrl.post_chat(pid, content);
                    resp.request_focus();
                }
            });
            let _ = (BG_ELEVATED, accent_button(""));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn shift_enter_and_cmd_enter_do_not_submit_chat_while_plain_enter_does() {
        let mut input = egui::InputState::default();
        input.events = vec![key_event(egui::Key::Enter, egui::Modifiers::SHIFT)];
        assert!(!consume_plain_enter(&mut input), "Shift+Enter must insert newline, not submit");
        assert_eq!(input.events.len(), 1, "Shift+Enter event must remain for TextEdit");

        input.events = vec![key_event(egui::Key::Enter, egui::Modifiers::COMMAND)];
        assert!(!consume_plain_enter(&mut input), "Cmd+Enter must not submit chat");

        input.events = vec![key_event(egui::Key::Enter, egui::Modifiers::NONE)];
        assert!(consume_plain_enter(&mut input), "plain Enter must submit chat");
        assert!(input.events.is_empty(), "consumed Enter event must be removed");
    }
}
