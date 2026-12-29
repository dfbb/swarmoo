use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use swarmoo_core::{
    BlackboardTask, Bot, InboxCategory, InboxItem, InboxStatus, Locale, Project, i18n,
};

use crate::controller::GuiController;
use crate::theme::{
    ACCENT, ACCENT_FILL, BG_APP, BORDER_SUBTLE, DANGER, SKY, SUCCESS, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, WARNING, accent_button, accent_card, badge, card_frame, engine_short,
    format_ts,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInboxCard {
    pub headline: String,
    pub command_preview: Option<String>,
    pub working_subdir: Option<String>,
    pub decision_options: Vec<String>,
    pub project_name: Option<String>,
    pub bot_id: Option<String>,
    pub bot_label: Option<String>,
    pub task_ref: Option<(String, String)>,
    pub orchestration_run_id: Option<String>,
    pub branch_name: Option<String>,
    pub landing_fallback_reason: Option<String>,
}

fn humanize_machine_code(code: &str, is_zh: bool) -> Option<&'static str> {
    match (code.trim(), is_zh) {
        ("worker_run_failed", false) => Some("Worker run failed"),
        ("worker_run_failed", true) => Some("Worker 执行失败"),
        ("ratchet_failed", false) => Some("Automated check (Ratchet) failed"),
        ("ratchet_failed", true) => Some("自动校验（Ratchet）失败"),
        ("reviewer_missing_verdict", false) => Some("Reviewer exited without submitting a verdict"),
        ("reviewer_missing_verdict", true) => Some("审校未提交评审结论"),
        ("untrusted_skill_script", false) => Some("Untrusted skill script requires approval"),
        ("untrusted_skill_script", true) => Some("未受信任的技能脚本等待审批"),
        ("merge_conflict", false) => Some("Git merge conflict — manual resolution needed"),
        ("merge_conflict", true) => Some("Git 合并冲突，需手动处理"),
        _ => None,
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

    let orchestration_run_id = parsed
        .as_ref()
        .and_then(|v| v.get("run_id").and_then(|r| r.as_str()).map(String::from));
    let branch_name = parsed
        .as_ref()
        .and_then(|v| v.get("branch").and_then(|b| b.as_str()).map(String::from));
    let landing_fallback_reason = parsed
        .as_ref()
        .and_then(|v| v.get("landing_status"))
        .filter(|ls| ls.get("status").and_then(|s| s.as_str()) == Some("fallback_keep_branch"))
        .and_then(|ls| ls.get("reason").and_then(|r| r.as_str()).map(String::from));

    let ratchet_obj = parsed.as_ref().and_then(|v| v.get("ratchet"));
    let working_subdir = parsed
        .as_ref()
        .and_then(|v| v.get("working_subdir").or_else(|| v.get("cwd")))
        .or_else(|| ratchet_obj.and_then(|r| r.get("working_subdir")))
        .and_then(|s| s.as_str())
        .map(String::from);

    let command_preview = parsed.as_ref().and_then(|v| {
        if let Some(cmd) = v.get("command").and_then(|c| c.as_str()) {
            return Some(cmd.to_string());
        }
        if let Some(r) = ratchet_obj
            && let Some(cmd) = r.get("command").and_then(|c| c.as_str())
        {
            let args: Vec<&str> = r
                .get("args")
                .and_then(|a| a.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            return Some(if args.is_empty() {
                cmd.to_string()
            } else {
                format!("{cmd} {}", args.join(" "))
            });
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
        let raw_kind = v.get("kind").and_then(|s| s.as_str());
        let orch_headline = match raw_kind {
            Some("orchestration_plan_approval" | "plan_approval") => {
                let lbl = i18n::t(locale, "inbox.plan_approval");
                let detail = v
                    .get("summary")
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                Some(match detail {
                    Some(d) => format!("{lbl} · {d}"),
                    None => lbl.to_string(),
                })
            }
            Some("proposed_ratchet_approval") => {
                let lbl = i18n::t(locale, "inbox.proposed_ratchet_approval");
                let detail = v
                    .get("rationale")
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                Some(match detail {
                    Some(d) => format!("{lbl} · {d}"),
                    None => lbl.to_string(),
                })
            }
            Some(
                "orchestration_escalation"
                | "milestone_audit_escalated"
                | "boost_stopped_by_limit"
                | "swarm_task_escalated"
                | "stall_dead_end_dag",
            ) => {
                let lbl = i18n::t(locale, "inbox.orchestration_escalation");
                let detail = v
                    .get("detail")
                    .or_else(|| v.get("summary"))
                    .or_else(|| v.get("stop_reason"))
                    .or_else(|| v.get("milestone_id"))
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                Some(match detail {
                    Some(d) => format!("{lbl} · {d}"),
                    None => lbl.to_string(),
                })
            }
            Some("orchestration_deliverable") => {
                let lbl = i18n::t(locale, "inbox.orchestration_deliverable");
                let mode = v
                    .get("entry_alias")
                    .or_else(|| v.get("strategy"))
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty());
                Some(match (mode, branch_name.as_deref()) {
                    (Some(m), Some(b)) => format!("{lbl} · {m} ({b})"),
                    (Some(m), None) => format!("{lbl} · {m}"),
                    (None, Some(b)) => format!("{lbl} · {b}"),
                    (None, None) => lbl.to_string(),
                })
            }
            _ => None,
        };
        let machine_kind = v
            .get("kind")
            .or_else(|| v.get("reason"))
            .or_else(|| v.get("blocker"))
            .and_then(|s| s.as_str())
            .and_then(|code| humanize_machine_code(code, is_zh));
        let detail_txt = v
            .get("summary")
            .or_else(|| v.get("error"))
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(h) = orch_headline {
            h
        } else if let Some(human_kind) = machine_kind {
            if let Some(detail) = detail_txt {
                if detail == human_kind {
                    human_kind.to_string()
                } else {
                    format!("{human_kind} · {detail}")
                }
            } else if let Some(cmd) = &command_preview {
                format!("{human_kind} · {cmd}")
            } else {
                human_kind.to_string()
            }
        } else if let Some(q) = v
            .get("question")
            .and_then(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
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
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            humanize_machine_code(err, is_zh)
                .map(String::from)
                .unwrap_or_else(|| err.to_string())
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
        working_subdir,
        decision_options,
        project_name,
        bot_id,
        bot_label,
        task_ref,
        orchestration_run_id,
        branch_name,
        landing_fallback_reason,
    }
}

/// Applies keyboard-first Inbox triage (`j`/`k`, `1..9`, `a`, `r`, `o`/`Enter`, `u`).
pub fn apply_inbox_key_action(
    ctrl: &mut GuiController,
    pending: &[InboxItem],
    projects: &[Project],
    bots: &[Bot],
    tasks: &[BlackboardTask],
    key: egui::Key,
) -> bool {
    if key == egui::Key::U {
        if let Some(id) = ctrl.last_resolved_inbox_id.clone() {
            ctrl.reopen_inbox(id);
            return true;
        }
        return false;
    }
    if pending.is_empty() {
        return false;
    }
    ctrl.inbox_cursor = ctrl.inbox_cursor.min(pending.len() - 1);
    match key {
        egui::Key::J | egui::Key::ArrowDown => {
            ctrl.inbox_cursor = (ctrl.inbox_cursor + 1) % pending.len();
            true
        }
        egui::Key::K | egui::Key::ArrowUp => {
            ctrl.inbox_cursor = if ctrl.inbox_cursor == 0 {
                pending.len() - 1
            } else {
                ctrl.inbox_cursor - 1
            };
            true
        }
        egui::Key::A => {
            let item = &pending[ctrl.inbox_cursor];
            let parsed = parse_inbox_card_localized(ctrl.locale, item, projects, bots, tasks);
            if item.category == InboxCategory::Decision && !parsed.decision_options.is_empty() {
                return false;
            }
            ctrl.per_item_inbox_notes.remove(&item.id);
            ctrl.resolve_inbox(&item.id, true, None);
            true
        }
        egui::Key::R => {
            let item = &pending[ctrl.inbox_cursor];
            if item.category != InboxCategory::Approval {
                return false;
            }
            ctrl.per_item_inbox_notes.remove(&item.id);
            ctrl.resolve_inbox(&item.id, false, None);
            true
        }
        egui::Key::O | egui::Key::Enter => {
            let item = &pending[ctrl.inbox_cursor];
            let parsed = parse_inbox_card_localized(ctrl.locale, item, projects, bots, tasks);
            if let Some((tid, _)) = parsed.task_ref {
                if let Some(pid) = &item.project_id {
                    ctrl.select_project(pid.clone());
                }
                ctrl.selected_task_id = Some(tid);
                ctrl.open_task_board();
                return true;
            }
            if let Some(rid) = parsed.orchestration_run_id {
                if let Some(pid) = &item.project_id {
                    ctrl.select_project(pid.clone());
                }
                ctrl.open_runs();
                ctrl.select_orchestration(rid);
                return true;
            }
            false
        }
        other => {
            let num_idx = match other {
                egui::Key::Num1 => Some(0),
                egui::Key::Num2 => Some(1),
                egui::Key::Num3 => Some(2),
                egui::Key::Num4 => Some(3),
                egui::Key::Num5 => Some(4),
                egui::Key::Num6 => Some(5),
                egui::Key::Num7 => Some(6),
                egui::Key::Num8 => Some(7),
                egui::Key::Num9 => Some(8),
                _ => None,
            };
            let Some(opt_idx) = num_idx else {
                return false;
            };
            let item = &pending[ctrl.inbox_cursor];
            let parsed = parse_inbox_card_localized(ctrl.locale, item, projects, bots, tasks);
            if item.category == InboxCategory::Decision
                && let Some(opt) = parsed.decision_options.get(opt_idx)
            {
                ctrl.per_item_inbox_notes.remove(&item.id);
                ctrl.resolve_inbox(&item.id, true, Some(format!("choice: {opt}")));
                return true;
            }
            false
        }
    }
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

        if !pending.is_empty() && ctrl.inbox_cursor >= pending.len() {
            ctrl.inbox_cursor = 0;
        }
        if !ui.ctx().egui_wants_keyboard_input()
            && !ctrl.show_palette
            && !ctrl.show_shortcuts_modal
            && !ctrl.show_quit_confirm
        {
            let mut key_pressed: Option<egui::Key> = None;
            ui.input_mut(|i| {
                if i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt {
                    return;
                }
                for k in [
                    egui::Key::J,
                    egui::Key::K,
                    egui::Key::ArrowDown,
                    egui::Key::ArrowUp,
                    egui::Key::A,
                    egui::Key::R,
                    egui::Key::O,
                    egui::Key::Enter,
                    egui::Key::U,
                    egui::Key::Num1,
                    egui::Key::Num2,
                    egui::Key::Num3,
                    egui::Key::Num4,
                    egui::Key::Num5,
                    egui::Key::Num6,
                    egui::Key::Num7,
                    egui::Key::Num8,
                    egui::Key::Num9,
                ] {
                    if i.consume_key(egui::Modifiers::NONE, k) {
                        key_pressed = Some(k);
                        break;
                    }
                }
            });
            if let Some(k) = key_pressed {
                apply_inbox_key_action(ctrl, &pending, &projects, &bots, &tasks, k);
            }
        }

        // Crisp 1-line Undo bar for reversible resolved Inbox actions
        if let Some(last_id) = ctrl.last_resolved_inbox_id.clone() {
            Frame::new()
                .fill(Color32::from_rgb(24, 38, 56))
                .stroke(Stroke::new(1.0, ACCENT.linear_multiply(0.6)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if is_zh {
                                "已处理上一条待办"
                            } else {
                                "Resolved previous item"
                            })
                            .small()
                            .color(TEXT_SECONDARY),
                        );
                        if ui
                            .small_button(format!("{} (u)", i18n::t(loc, "action.undo")))
                            .clicked()
                        {
                            ctrl.reopen_inbox(last_id);
                        }
                    });
                });
            ui.add_space(6.0);
        }

        if pending.is_empty() {
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("✓").strong().size(16.0).color(SUCCESS));
                    ui.label(RichText::new(i18n::t(loc, "inbox.empty")).color(SUCCESS));
                });
            });
        } else {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} ({})",
                        i18n::t(loc, "inbox.action_required"),
                        pending.len()
                    ))
                    .strong()
                    .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(if is_zh {
                        "j/k 移动 · 1-9 选择 · a 批准/忽略 · r 拒绝 · o 打开任务 · u 撤销"
                    } else {
                        "j/k move · 1-9 choose · a approve/dismiss · r reject · o open task · u undo"
                    })
                    .small()
                    .color(TEXT_MUTED),
                );
            });
            ui.add_space(4.0);

            for (idx, item) in pending.into_iter().enumerate() {
                let parsed = parse_inbox_card_localized(loc, &item, &projects, &bots, &tasks);
                let cat_col = category_color(item.category);
                let is_focused = idx == ctrl.inbox_cursor;
                let frame_accent = if is_focused { ACCENT } else { cat_col };

                accent_card(ui, frame_accent, |ui| {
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        // Row 1: Provenance metadata + single linked Task shortcut + timestamp
                        ui.horizontal_wrapped(|ui| {
                            badge(ui, i18n::inbox_category_label(loc, item.category), cat_col);
                            if let Some(pname) = &parsed.project_name {
                                badge(ui, pname, ACCENT);
                            }
                            if let Some(blbl) = &parsed.bot_label {
                                badge(ui, blbl, TEXT_SECONDARY);
                            }
                            if let Some((tid, ttitle)) = &parsed.task_ref
                                && ui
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
                                ctrl.open_task_board();
                            }
                            if let Some(rid) = &parsed.orchestration_run_id
                                && ui
                                    .small_button(format!(
                                        "{} · {}",
                                        i18n::t(loc, "kanban.runs"),
                                        rid
                                    ))
                                    .clicked()
                            {
                                if let Some(pid) = &item.project_id {
                                    ctrl.select_project(pid.clone());
                                }
                                ctrl.open_runs();
                                ctrl.select_orchestration(rid.clone());
                            }
                            if let Some(br) = &parsed.branch_name {
                                badge(ui, br, SKY);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format_ts(item.created_at))
                                        .small()
                                        .color(TEXT_MUTED),
                                );
                            });
                        });

                        ui.add_space(3.0);

                        // Row 2: Crisp human-readable headline (zero raw JSON/snake_case!)
                        ui.label(
                            RichText::new(&parsed.headline)
                                .strong()
                                .size(14.0)
                                .color(TEXT_PRIMARY),
                        );

                        // Optional monospace command preview box for Approvals
                        if let Some(cmd) = &parsed.command_preview {
                            ui.add_space(4.0);
                            Frame::new()
                                .fill(BG_APP)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(
                                        RichText::new(cmd)
                                            .monospace()
                                            .color(Color32::from_rgb(253, 224, 71)),
                                    );
                                    if let Some(cwd) = &parsed.working_subdir {
                                        ui.label(
                                            RichText::new(format!("cwd: {cwd}"))
                                                .monospace()
                                                .small()
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                });
                        }

                        // Fallback notice when fast_forward_base fell back to keep_branch
                        if let Some(reason) = &parsed.landing_fallback_reason {
                            ui.add_space(4.0);
                            Frame::new()
                                .fill(Color32::from_rgb(48, 36, 16))
                                .stroke(Stroke::new(1.0, WARNING.linear_multiply(0.75)))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!(
                                            "{} ({reason})",
                                            i18n::t(loc, "inbox.landing_fallback_notice")
                                        ))
                                        .small()
                                        .color(WARNING),
                                    );
                                });
                        }

                        ui.add_space(4.0);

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
                                    if ui.add(accent_button(action_lbl)).clicked() {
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
