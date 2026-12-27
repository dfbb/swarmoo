use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use swarmoo_core::{
    BlackboardTask, Bot, EngineKind, InboxCategory, InboxItem, InboxStatus, Locale, Project, i18n,
};

use crate::controller::{GuiController, NavTab};
use crate::theme::{
    ACCENT, ACCENT_FILL, BG_APP, BORDER_SUBTLE, DANGER, SKY, SUCCESS, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, WARNING, accent_button, accent_card, badge, card_frame,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInboxCard {
    pub headline: String,
    pub command_preview: Option<String>,
    pub decision_options: Vec<String>,
    pub project_name: Option<String>,
    pub bot_id: Option<String>,
    pub bot_label: Option<String>,
    pub task_ref: Option<(String, String)>,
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

/// Parses an InboxItem into 100% human-readable fields — NEVER dumps raw JSON or opaque UUIDs as primary headlines.
pub fn parse_inbox_card(
    item: &InboxItem,
    projects: &[Project],
    bots: &[Bot],
    tasks: &[BlackboardTask],
) -> ParsedInboxCard {
    parse_inbox_card_localized(Locale::En, item, projects, bots, tasks)
}

/// Locale-aware parser for Inbox cards so fallback/stalled/approval headlines match the active UI language.
pub fn parse_inbox_card_localized(
    locale: Locale,
    item: &InboxItem,
    projects: &[Project],
    bots: &[Bot],
    tasks: &[BlackboardTask],
) -> ParsedInboxCard {
    let is_zh = locale == Locale::Zh;
    let project_name = item
        .project_id
        .as_deref()
        .and_then(|pid| projects.iter().find(|p| p.id == pid))
        .map(|p| p.name.clone());

    let parsed = serde_json::from_str::<serde_json::Value>(&item.payload_json).ok();

    let bot_id = parsed
        .as_ref()
        .and_then(|v| v.get("bot_id").and_then(|b| b.as_str()).map(String::from))
        .or_else(|| item.target_bot_id.clone());
    let bot_label = bot_id
        .as_deref()
        .and_then(|id| {
            bots.iter()
                .find(|b| b.id == id)
                .map(|b| format!("{} [{}]", b.nickname, engine_short(b.engine)))
        })
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|v| v.get("bot").and_then(|b| b.as_str()).map(String::from))
        });

    let task_ref = parsed
        .as_ref()
        .and_then(|v| v.get("task_id").and_then(|t| t.as_str()))
        .map(|tid| {
            let title = tasks
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| tid.to_string());
            (tid.to_string(), title)
        });

    let decision_options: Vec<String> = parsed
        .as_ref()
        .and_then(|v| v.get("options").and_then(|o| o.as_array()))
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                .collect()
        })
        .unwrap_or_default();

    let command_preview = parsed.as_ref().and_then(|v| {
        if let Some(cmd) = v.get("command").and_then(|c| c.as_str()) {
            return Some(cmd.to_string());
        }
        v.get("program").and_then(|p| p.as_str()).map(|prog| {
            let args: Vec<&str> = v
                .get("args")
                .and_then(|a| a.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            if args.is_empty() {
                prog.to_string()
            } else {
                format!("{prog} {}", args.join(" "))
            }
        })
    });

    let headline = if let Some(v) = &parsed {
        if let Some(q) = v.get("question").and_then(|s| s.as_str()).filter(|s| !s.trim().is_empty())
        {
            q.trim().to_string()
        } else if let Some(blk) = v
            .get("blocker")
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            blk.trim().to_string()
        } else if let Some(sum) = v
            .get("summary")
            .or_else(|| v.get("message"))
            .or_else(|| v.get("title"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            sum.trim().to_string()
        } else if let Some(reason) = v
            .get("reason")
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            if reason == "session_stalled" {
                match (&bot_label, is_zh) {
                    (Some(b), true) => format!("{b} 无响应 — 建议重启"),
                    (None, true) => "机器人会话无响应 — 建议重启".into(),
                    (Some(b), false) => format!("{b} stopped responding — restart recommended"),
                    (None, false) => "A bot session stopped responding — restart recommended".into(),
                }
            } else if let Some(cmd) = &command_preview {
                format!("{cmd} — {reason}")
            } else {
                reason.to_string()
            }
        } else if let Some(err) = v
            .get("error")
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            err.trim().to_string()
        } else if let Some(cmd) = &command_preview {
            if is_zh {
                format!("审批命令: {cmd}")
            } else {
                format!("Approve command: {cmd}")
            }
        } else {
            // Last-resort humanization: never dump raw JSON braces if we can list key/value summary
            v.as_object()
                .and_then(|obj| {
                    obj.iter()
                        .find(|(k, val)| {
                            !k.ends_with("_id") && val.is_string() && !val.as_str().unwrap_or("").is_empty()
                        })
                        .and_then(|(_, val)| val.as_str().map(String::from))
                })
                .unwrap_or_else(|| {
                    let cat = i18n::inbox_category_label(locale, item.category);
                    if is_zh {
                        format!("{cat} 需要处理")
                    } else {
                        format!("{cat} item requires review")
                    }
                })
        }
    } else {
        item.payload_json.trim().to_string()
    };

    ParsedInboxCard {
        headline,
        command_preview,
        decision_options,
        project_name,
        bot_id,
        bot_label,
        task_ref,
    }
}

fn format_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string())
}

fn pretty_json_or_raw(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| raw.to_string())
}

fn category_color(cat: InboxCategory) -> Color32 {
    match cat {
        InboxCategory::Approval => WARNING,
        InboxCategory::Blocker | InboxCategory::Error => DANGER,
        InboxCategory::Decision => SKY,
        InboxCategory::Deliverable => SUCCESS,
        _ => TEXT_MUTED,
    }
}

/// Attention-First Global User Inbox with 1-click Decision option buttons, human-readable
/// Blocker/Approval cards, Project/Bot/Task provenance, and per-card notes.
pub fn render_inbox_panel(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let projects = ctrl.snapshot.projects.clone();
    let bots = ctrl.snapshot.bots.clone();
    let tasks = ctrl.snapshot.tasks.clone();

    let all_items_raw: Vec<_> = ctrl.visible_user_inbox().into_iter().cloned().collect();
    let active_proj = ctrl.active_project().cloned();
    let total_pending = all_items_raw
        .iter()
        .filter(|i| i.status == InboxStatus::Pending)
        .count();
    let active_proj_pending = active_proj
        .as_ref()
        .map(|p| {
            all_items_raw
                .iter()
                .filter(|i| {
                    i.status == InboxStatus::Pending
                        && i.project_id.as_deref() == Some(p.id.as_str())
                })
                .count()
        })
        .unwrap_or(0);

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading(i18n::t(loc, "nav.inbox"));
            if projects.len() >= 2
                && let Some(ap) = &active_proj
            {
                ui.add_space(8.0);
                let all_lbl = if is_zh {
                    format!("全部项目 ({total_pending})")
                } else {
                    format!("All Projects ({total_pending})")
                };
                let cur_lbl = format!("{} ({active_proj_pending})", ap.name);
                crate::theme::segmented_control(
                    ui,
                    &mut ctrl.inbox_active_project_only,
                    &[(false, all_lbl.as_str()), (true, cur_lbl.as_str())],
                );
            }
            let folded = ctrl.folded_inbox_count();
            if folded > 0 {
                badge(
                    ui,
                    format!("{}: {}", i18n::t(loc, "inbox.folded"), folded),
                    TEXT_MUTED,
                );
            }
        });
        ui.add_space(8.0);

        let all_items: Vec<_> = all_items_raw
            .into_iter()
            .filter(|i| {
                if !ctrl.inbox_active_project_only {
                    true
                } else {
                    active_proj
                        .as_ref()
                        .is_none_or(|p| i.project_id.as_deref() == Some(p.id.as_str()))
                }
            })
            .collect();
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
                ui.horizontal(|ui| {
                    ui.label(RichText::new("✓").strong().size(16.0).color(SUCCESS));
                    ui.label(RichText::new(i18n::t(loc, "inbox.empty")).color(SUCCESS));
                });
            });
        } else {
            ui.label(
                RichText::new(format!(
                    "{} ({})",
                    i18n::t(loc, "inbox.action_required"),
                    pending.len()
                ))
                .strong()
                .color(TEXT_PRIMARY),
            );
            ui.add_space(6.0);

            for item in pending {
                let parsed = parse_inbox_card_localized(loc, &item, &projects, &bots, &tasks);
                let cat_col = category_color(item.category);

                accent_card(ui, cat_col, |ui| {
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        // Row 1: Provenance metadata (Category + Project + Bot + Timestamp)
                        ui.horizontal_wrapped(|ui| {
                            badge(ui, i18n::inbox_category_label(loc, item.category), cat_col);
                            if let Some(pname) = &parsed.project_name {
                                badge(ui, pname, ACCENT);
                            }
                            if let Some(blbl) = &parsed.bot_label {
                                badge(ui, blbl, TEXT_SECONDARY);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format_ts(item.created_at))
                                        .small()
                                        .color(TEXT_MUTED),
                                );
                            });
                        });

                        ui.add_space(6.0);

                        // Row 2: Crisp, full-width human-readable headline (zero raw JSON!)
                        ui.label(
                            RichText::new(&parsed.headline)
                                .strong()
                                .size(14.5)
                                .color(TEXT_PRIMARY),
                        );

                        // Optional linked Task button (human-readable title, jumps directly to Task!)
                        if let Some((tid, ttitle)) = &parsed.task_ref {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(if is_zh { "关联任务:" } else { "Related Task:" })
                                        .small()
                                        .color(TEXT_MUTED),
                                );
                                if ui
                                    .small_button(format!(
                                        "{} · {}",
                                        ttitle,
                                        i18n::t(loc, "inbox.open_task")
                                    ))
                                    .clicked()
                                {
                                    if let Some(pid) = &item.project_id {
                                        ctrl.select_project(pid.clone());
                                    }
                                    ctrl.selected_task_id = Some(tid.clone());
                                    ctrl.drafts.bb_subtab = 0;
                                    ctrl.on_tab_selected(NavTab::Kanban);
                                }
                            });
                        }

                        // Optional monospace command preview box for Approvals
                        if let Some(cmd) = &parsed.command_preview {
                            ui.add_space(6.0);
                            Frame::new()
                                .fill(BG_APP)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(
                                        RichText::new(cmd)
                                            .monospace()
                                            .color(Color32::from_rgb(253, 224, 71)),
                                    );
                                });
                        }

                        ui.add_space(8.0);

                        // Per-card optional note + Action buttons
                        let has_options = item.category == InboxCategory::Decision
                            && !parsed.decision_options.is_empty();

                        if has_options {
                            ui.label(
                                RichText::new(i18n::t(loc, "inbox.choose_option"))
                                    .small()
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(4.0);
                            let note_entry = ctrl
                                .per_item_inbox_notes
                                .entry(item.id.clone())
                                .or_default();
                            ui.add(
                                egui::TextEdit::singleline(note_entry)
                                    .desired_width(320.0)
                                    .hint_text(i18n::t(loc, "inbox.note_placeholder")),
                            );
                            ui.add_space(6.0);
                            let user_note = (!note_entry.trim().is_empty())
                                .then(|| note_entry.trim().to_string());
                            let mut chosen_opt: Option<String> = None;
                            let mut custom_submit = false;
                            ui.horizontal_wrapped(|ui| {
                                for (idx, opt) in parsed.decision_options.iter().enumerate() {
                                    let btn = egui::Button::new(
                                        RichText::new(format!("[{}] {}", idx + 1, opt))
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT_FILL)
                                    .stroke(Stroke::new(1.0, ACCENT))
                                    .corner_radius(CornerRadius::same(6));
                                    if ui.add(btn).clicked() {
                                        chosen_opt = Some(opt.clone());
                                    }
                                }
                                let can_custom = user_note.is_some();
                                if ui
                                    .add_enabled(
                                        can_custom,
                                        egui::Button::new(if is_zh {
                                            "提交自定义回复"
                                        } else {
                                            "Send Custom Reply"
                                        }),
                                    )
                                    .on_disabled_hover_text(if is_zh {
                                        "填写备注后可发送自定义回复，或直接点击上方选项按钮"
                                    } else {
                                        "Type a note above to send a custom reply, or click an option button"
                                    })
                                    .clicked()
                                {
                                    custom_submit = true;
                                }
                            });
                            if let Some(choice) = chosen_opt {
                                let final_note = match &user_note {
                                    Some(n) => format!("choice: {choice} — {n}"),
                                    None => format!("choice: {choice}"),
                                };
                                ctrl.per_item_inbox_notes.remove(&item.id);
                                ctrl.resolve_inbox(&item.id, true, Some(final_note));
                            } else if custom_submit {
                                ctrl.per_item_inbox_notes.remove(&item.id);
                                ctrl.resolve_inbox(&item.id, true, user_note);
                            }
                        } else {
                            let note_buf = ctrl
                                .per_item_inbox_notes
                                .entry(item.id.clone())
                                .or_default();
                            let user_note = (!note_buf.trim().is_empty())
                                .then(|| note_buf.trim().to_string());

                            ui.horizontal_wrapped(|ui| {
                                if item.category == InboxCategory::Approval {
                                    if ui
                                        .add(accent_button(i18n::t(loc, "action.approve")))
                                        .clicked()
                                    {
                                        ctrl.per_item_inbox_notes.remove(&item.id);
                                        ctrl.resolve_inbox(&item.id, true, user_note.clone());
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(i18n::t(loc, "action.reject"))
                                                    .color(DANGER),
                                            )
                                            .stroke(Stroke::new(1.0, DANGER.linear_multiply(0.6))),
                                        )
                                        .clicked()
                                    {
                                        ctrl.per_item_inbox_notes.remove(&item.id);
                                        ctrl.resolve_inbox(&item.id, false, user_note.clone());
                                    }
                                } else {
                                    let action_lbl = match item.category {
                                        InboxCategory::Blocker => {
                                            if is_zh { "已知晓并关闭" } else { "Acknowledge & Dismiss" }
                                        }
                                        InboxCategory::Deliverable => {
                                            if is_zh { "确认验收" } else { "Acknowledge" }
                                        }
                                        _ => i18n::t(loc, "action.resolve"),
                                    };
                                    if let Some((tid, _)) = &parsed.task_ref
                                        && item.category == InboxCategory::Blocker
                                        && ui
                                            .add(accent_button(i18n::t(loc, "inbox.open_task")))
                                            .clicked()
                                    {
                                        if let Some(pid) = &item.project_id {
                                            ctrl.select_project(pid.clone());
                                        }
                                        ctrl.selected_task_id = Some(tid.clone());
                                        ctrl.drafts.bb_subtab = 0;
                                        ctrl.on_tab_selected(NavTab::Kanban);
                                    }
                                    let is_blocker_with_task =
                                        item.category == InboxCategory::Blocker
                                            && parsed.task_ref.is_some();
                                    let dismiss_clicked = if is_blocker_with_task {
                                        ui.button(action_lbl).clicked()
                                    } else {
                                        ui.add(accent_button(action_lbl)).clicked()
                                    };
                                    if dismiss_clicked {
                                        ctrl.per_item_inbox_notes.remove(&item.id);
                                        ctrl.resolve_inbox(&item.id, true, user_note.clone());
                                    }
                                    if let Some(bid) = &parsed.bot_id
                                        && ui.button(i18n::t(loc, "action.restart")).clicked()
                                    {
                                        ctrl.restart_bot(bid.clone());
                                        ctrl.per_item_inbox_notes.remove(&item.id);
                                        ctrl.resolve_inbox(&item.id, true, user_note.clone());
                                    }
                                }

                                let note_entry = ctrl
                                    .per_item_inbox_notes
                                    .entry(item.id.clone())
                                    .or_default();
                                ui.add(
                                    egui::TextEdit::singleline(note_entry)
                                        .desired_width(240.0)
                                        .hint_text(i18n::t(loc, "inbox.note_placeholder")),
                                );
                            });
                        }

                        ui.add_space(4.0);
                        egui::CollapsingHeader::new(i18n::t(loc, "inbox.technical_details"))
                            .id_salt(format!("inbox_detail_{}", item.id))
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(pretty_json_or_raw(&item.payload_json))
                                        .monospace()
                                        .small()
                                        .color(TEXT_MUTED),
                                );
                                if let Some(pow) = &item.pow_evidence_json {
                                    ui.separator();
                                    ui.label(
                                        RichText::new(pretty_json_or_raw(pow))
                                            .monospace()
                                            .small()
                                            .color(TEXT_MUTED),
                                    );
                                }
                            });
                    });
                });
                ui.add_space(8.0);
            }
        }

        if !resolved.is_empty() {
            ui.add_space(10.0);
            egui::CollapsingHeader::new(format!(
                "{} ({})",
                i18n::t(loc, "inbox.resolved_history"),
                resolved.len()
            ))
            .default_open(false)
            .show(ui, |ui| {
                for item in resolved {
                    let parsed = parse_inbox_card_localized(loc, &item, &projects, &bots, &tasks);
                    card_frame(false).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            badge(
                                ui,
                                i18n::inbox_category_label(loc, item.category),
                                TEXT_MUTED,
                            );
                            badge(
                                ui,
                                i18n::inbox_status_label(loc, item.status),
                                SUCCESS,
                            );
                            if let Some(pname) = &parsed.project_name {
                                badge(ui, pname, ACCENT);
                            }
                            ui.label(RichText::new(&parsed.headline).color(TEXT_SECONDARY));
                        });
                    });
                    ui.add_space(4.0);
                }
            });
        }
    });
}
