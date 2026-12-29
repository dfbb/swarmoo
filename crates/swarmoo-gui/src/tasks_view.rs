use eframe::egui::{self, Align, Color32, Layout, RichText};
use swarmoo_core::{
    BotRole, FindingAdjudication, InboxCategory, InboxStatus, Locale, PowCommandResult,
    PowEvidence, ReviewFinding, ReviewSeverity, RiskLane, TaskExecutionMode, TaskSpec, TaskStatus,
    WorkerRunStatus, i18n,
};

use crate::controller::{FocusTarget, GuiController, NavTab, ToastLevel, parse_csv};
use crate::inbox_view::parse_inbox_card_localized;
use crate::theme::{
    ACCENT, ACCENT_FILL, BG_ELEVATED, BG_SURFACE, BORDER_SUBTLE, DANGER, PURPLE, SKY, SUCCESS,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, accent_button, accent_card, badge,
    card_frame, confirm_danger_action_button, engine_short, primary_cta, segmented_control,
    subtle_card_frame, task_status_color,
};

/// Pre-validates `write_allowlist` and `deps` before writing an auto-generated `Full` lane spec note.
pub fn validate_task_composer_inputs(
    project_id: &str,
    allowlist: &[String],
    deps: &[String],
    tasks: &[swarmoo_core::BlackboardTask],
    is_zh: bool,
) -> Result<(), String> {
    for raw in allowlist {
        let normalized = raw.trim().replace('\\', "/");
        if normalized.is_empty() {
            continue;
        }
        if normalized.starts_with('/') {
            return Err(if is_zh {
                format!("写入白名单必须为相对路径：{raw}")
            } else {
                format!("Write allowlist entry must be relative: {raw}")
            });
        }
        if std::path::Path::new(&normalized)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(if is_zh {
                format!("写入白名单不能包含 '..'：{raw}")
            } else {
                format!("Write allowlist entry must not contain '..': {raw}")
            });
        }
    }
    for dep in deps {
        let dep = dep.trim();
        if !dep.is_empty()
            && !tasks
                .iter()
                .any(|t| t.project_id == project_id && t.id == dep)
        {
            return Err(if is_zh {
                format!("前置任务不存在：{dep}")
            } else {
                format!("Unknown dependency task ID: {dep}")
            });
        }
    }
    Ok(())
}

/// Returns `true` when `path` is a Git repository (or worktree) with a resolvable `HEAD` commit,
/// which is required by Daemon `Race` worktree branching.
pub fn repo_supports_race(path: &std::path::Path) -> bool {
    let dot_git = path.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let Ok(raw) = std::fs::read_to_string(&dot_git) else {
            return false;
        };
        let Some(rel) = raw.trim().strip_prefix("gitdir:") else {
            return false;
        };
        let target = std::path::PathBuf::from(rel.trim());
        if target.is_absolute() {
            target
        } else {
            path.join(target)
        }
    } else {
        return false;
    };
    let Ok(head) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return false;
    };
    let head = head.trim();
    if let Some(ref_name) = head.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        if git_dir.join(ref_name).is_file() {
            return true;
        }
        return std::fs::read_to_string(git_dir.join("packed-refs"))
            .is_ok_and(|packed| packed.lines().any(|l| l.ends_with(&format!(" {ref_name}"))));
    }
    head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit())
}

/// Handles non-text-input keyboard navigation for the Kanban task board.
pub fn apply_tasks_key_nav(
    ctrl: &mut GuiController,
    visible_ids: &[String],
    key: egui::Key,
) -> bool {
    match key {
        egui::Key::J | egui::Key::ArrowDown => {
            if visible_ids.is_empty() {
                return false;
            }
            let next_idx = ctrl
                .selected_task_id
                .as_deref()
                .and_then(|id| visible_ids.iter().position(|x| x == id))
                .map_or(0, |i| (i + 1) % visible_ids.len());
            ctrl.selected_task_id = Some(visible_ids[next_idx].clone());
            true
        }
        egui::Key::K | egui::Key::ArrowUp => {
            if visible_ids.is_empty() {
                return false;
            }
            let prev_idx = ctrl
                .selected_task_id
                .as_deref()
                .and_then(|id| visible_ids.iter().position(|x| x == id))
                .map_or(visible_ids.len() - 1, |i| {
                    if i == 0 {
                        visible_ids.len() - 1
                    } else {
                        i - 1
                    }
                });
            ctrl.selected_task_id = Some(visible_ids[prev_idx].clone());
            true
        }
        egui::Key::Enter => {
            if ctrl.selected_task_id.is_none() && let Some(first) = visible_ids.first() {
                ctrl.selected_task_id = Some(first.clone());
                return true;
            }
            false
        }
        egui::Key::C => {
            ctrl.focus_next = Some(FocusTarget::TaskTitle);
            true
        }
        egui::Key::Escape => {
            if ctrl.selected_task_id.take().is_some() {
                return true;
            }
            false
        }
        _ => false,
    }
}

pub fn slugify_spec_key(title: &str) -> Option<String> {
    let mut slug = String::new();
    let mut prev_dash = false;
    let mut chars = 0usize;
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                slug.push(lc);
            }
            prev_dash = false;
            chars += 1;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
            chars += 1;
        }
        if chars >= 32 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    (!trimmed.is_empty()).then(|| format!("spec/{trimmed}"))
}

pub fn unique_auto_spec_key(title: &str, existing_keys: &[&str]) -> String {
    let base = slugify_spec_key(title).unwrap_or_else(|| "spec/task".into());
    if !existing_keys.contains(&base.as_str()) {
        return base;
    }
    for n in 2..=9999 {
        let candidate = format!("{base}-{n}");
        if !existing_keys.contains(&candidate.as_str()) {
            return candidate;
        }
    }
    format!("{base}-next")
}

fn lane_color(lane: RiskLane) -> Color32 {
    match lane {
        RiskLane::Fast => SUCCESS,
        RiskLane::Standard => SKY,
        RiskLane::Full => PURPLE,
    }
}

/// First-principles Task Command Center (Board + persistent Quick Composer + Inspector)
/// and Blackboard & Memory Search sub-tab.
pub fn render_tasks_panel(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;

    // Top Header + Styled Segmented Sub-Tab Switcher
    ui.horizontal(|ui| {
        ui.heading(i18n::t(loc, "nav.kanban"));
        ui.add_space(8.0);
        let prev = ctrl.drafts.bb_subtab;
        if segmented_control(
            ui,
            &mut ctrl.drafts.bb_subtab,
            &[
                (0u8, i18n::t(loc, "kanban.board")),
                (2u8, i18n::t(loc, "kanban.runs")),
                (1u8, i18n::t(loc, "kanban.blackboard")),
            ],
        ) {
            if ctrl.drafts.bb_subtab == 1 && prev != 1 {
                let ns = ctrl.drafts.bb_namespace.clone();
                if !ns.is_empty() {
                    ctrl.list_bb(ns);
                }
            } else if ctrl.drafts.bb_subtab == 2 && prev != 2 {
                let pid = ctrl.active_project().map(|p| p.id.clone());
                ctrl.list_orchestrations(pid, None, None, None);
            }
        }

        if ctrl.drafts.bb_subtab == 0 {
            let search_id = ui.make_persistent_id("tasks_search_filter_input");
            let focus_flag_id = ui.make_persistent_id("tasks_search_focus_flag");
            let want_focus = ui.data_mut(|d| {
                let v = d.get_temp::<bool>(focus_flag_id).unwrap_or(false);
                if v {
                    d.insert_temp(focus_flag_id, false);
                }
                v
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut ctrl.task_search_query)
                        .id(search_id)
                        .desired_width(180.0)
                        .hint_text(i18n::t(loc, "tasks.search_hint")),
                );
                if want_focus {
                    resp.request_focus();
                }
                let mut lane_opt = ctrl.kanban_lane_filter;
                if segmented_control(
                    ui,
                    &mut lane_opt,
                    &[
                        (None, i18n::t(loc, "tasks.all_lanes")),
                        (
                            Some(RiskLane::Fast),
                            i18n::risk_lane_label(loc, RiskLane::Fast),
                        ),
                        (
                            Some(RiskLane::Standard),
                            i18n::risk_lane_label(loc, RiskLane::Standard),
                        ),
                        (
                            Some(RiskLane::Full),
                            i18n::risk_lane_label(loc, RiskLane::Full),
                        ),
                    ],
                ) {
                    ctrl.kanban_lane_filter = lane_opt;
                }
                ui.label(
                    RichText::new(i18n::t(loc, "tasks.lane_label"))
                        .small()
                        .color(TEXT_MUTED),
                );
            });
        }
    });
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(6.0);

    if ctrl.drafts.bb_subtab == 0 {
        render_task_board_and_inspector(ctrl, ui, loc, is_zh);
    } else if ctrl.drafts.bb_subtab == 2 {
        crate::runs_view::render_runs_subtab(ctrl, ui, loc, is_zh);
    } else {
        render_blackboard_subtab(ctrl, ui, loc, is_zh);
    }
}

fn render_task_board_and_inspector(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
) {
    // 1. Persistent Top Quick-Task Composer (never jumps vertically as columns grow!)
    render_quick_task_composer(ctrl, ui, loc, is_zh);
    ui.add_space(8.0);

    // Filter tasks by search query + lane filter
    let query = ctrl.task_search_query.trim().to_ascii_lowercase();
    let matches_query = |t: &swarmoo_core::BlackboardTask| -> bool {
        if query.is_empty() {
            return true;
        }
        t.title.to_ascii_lowercase().contains(&query)
            || t.description.to_ascii_lowercase().contains(&query)
    };

    let (todo, in_prog, review, done) = {
        let cols = ctrl.kanban_columns();
        let mut todo: Vec<_> = cols
            .pending
            .into_iter()
            .chain(cols.blocked)
            .chain(cols.escalated)
            .filter(|t| matches_query(t))
            .cloned()
            .collect();
        let in_prog: Vec<_> = cols
            .in_progress
            .into_iter()
            .chain(cols.ratcheting)
            .filter(|t| matches_query(t))
            .cloned()
            .collect();
        let review: Vec<_> = cols
            .ready_for_review
            .into_iter()
            .chain(cols.reviewing)
            .chain(cols.race_judging)
            .chain(cols.rework)
            .filter(|t| matches_query(t))
            .cloned()
            .collect();
        let done: Vec<_> = cols
            .done
            .into_iter()
            .filter(|t| matches_query(t))
            .cloned()
            .collect();
        // Surface escalated & blocked at top of To Do for immediate visibility.
        todo.sort_by_key(|t| match t.status {
            TaskStatus::Escalated => 0,
            TaskStatus::Blocked => 1,
            _ => 2,
        });
        (todo, in_prog, review, done)
    };

    // Wire keyboard-first Kanban navigation when no text field or modal holds focus
    let visible_ids: Vec<String> = todo
        .iter()
        .chain(in_prog.iter())
        .chain(review.iter())
        .chain(done.iter())
        .map(|t| t.id.clone())
        .collect();
    if !ui.ctx().egui_wants_keyboard_input()
        && !ctrl.show_palette
        && !ctrl.show_shortcuts_modal
        && !ctrl.show_quit_confirm
    {
        let mut pressed: Option<egui::Key> = None;
        let mut focus_search = false;
        ui.input_mut(|i| {
            if i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt {
                return;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Slash) {
                focus_search = true;
                return;
            }
            for k in [
                egui::Key::J,
                egui::Key::K,
                egui::Key::ArrowDown,
                egui::Key::ArrowUp,
                egui::Key::Enter,
                egui::Key::C,
                egui::Key::Escape,
            ] {
                if i.consume_key(egui::Modifiers::NONE, k) {
                    pressed = Some(k);
                    break;
                }
            }
        });
        if focus_search {
            let focus_flag_id = ui.make_persistent_id("tasks_search_focus_flag");
            ui.data_mut(|d| d.insert_temp(focus_flag_id, true));
        }
        if let Some(k) = pressed {
            apply_tasks_key_nav(ctrl, &visible_ids, k);
        }
    }

    let total_shown = todo.len() + in_prog.len() + review.len() + done.len();
    if total_shown == 0 && query.is_empty() && ctrl.kanban_lane_filter.is_none() {
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(i18n::t(loc, "tasks.empty_board")).color(TEXT_SECONDARY),
            );
        });
        ui.add_space(8.0);
    }

    // 2. Responsive 4-column Task Board (preserves >=320px height even with Inspector open!)
    let has_selection = ctrl.selected_task_id.is_some();
    let avail_h = ui.available_height();
    let board_h = if has_selection {
        (avail_h * 0.56).clamp(240.0, 400.0)
    } else {
        (avail_h - 12.0).max(260.0)
    };

    let avail_w = ui.available_width();
    let gap = 8.0;
    let col_outer_w = ((avail_w - 3.0 * gap) / 4.0).max(170.0);

    let columns = [
        (i18n::t(loc, "tasks.col_todo"), TEXT_MUTED, todo),
        (i18n::t(loc, "tasks.col_in_progress"), SKY, in_prog),
        (i18n::t(loc, "tasks.col_review"), PURPLE, review),
        (i18n::t(loc, "tasks.col_done"), SUCCESS, done),
    ];

    egui::ScrollArea::horizontal()
        .id_salt("tasks_board_hscroll")
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (col_idx, (col_name, col_accent, tasks)) in columns.into_iter().enumerate() {
                    egui::Frame::new()
                        .fill(BG_SURFACE)
                        .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            let inner_w = (col_outer_w - 22.0).max(148.0);
                            ui.set_width(inner_w);
                            ui.set_min_height(board_h);
                            ui.vertical(|ui| {
                                ui.set_width(inner_w);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("●").color(col_accent));
                                    ui.label(
                                        RichText::new(col_name).strong().color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            badge(ui, tasks.len().to_string(), col_accent);
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                                ui.separator();
                                ui.add_space(4.0);

                                egui::ScrollArea::vertical()
                                    .id_salt(("task_col_scroll", col_idx))
                                    .max_height((board_h - 46.0).max(120.0))
                                    .show(ui, |ui| {
                                        ui.set_width(inner_w);
                                        if tasks.is_empty() {
                                            ui.label(
                                                RichText::new(if is_zh { "暂无" } else { "Empty" })
                                                    .small()
                                                    .color(TEXT_MUTED),
                                            );
                                        }
                                        let mut saw_attention = false;
                                        let mut drew_pending_divider = false;
                                        for t in tasks {
                                            let is_attention = col_idx == 0
                                                && matches!(
                                                    t.status,
                                                    TaskStatus::Escalated | TaskStatus::Blocked
                                                );
                                            if is_attention && !saw_attention {
                                                saw_attention = true;
                                                ui.label(
                                                    RichText::new(if is_zh {
                                                        "⚠ 需处理 / 阻塞"
                                                    } else {
                                                        "⚠ Needs Human / Blocked"
                                                    })
                                                    .small()
                                                    .strong()
                                                    .color(DANGER),
                                                );
                                                ui.add_space(2.0);
                                            } else if col_idx == 0
                                                && saw_attention
                                                && !is_attention
                                                && !drew_pending_divider
                                            {
                                                drew_pending_divider = true;
                                                ui.add_space(2.0);
                                                ui.separator();
                                                ui.label(
                                                    RichText::new(if is_zh {
                                                        "待开始"
                                                    } else {
                                                        "Queued"
                                                    })
                                                    .small()
                                                    .color(TEXT_MUTED),
                                                );
                                            }
                                            let is_sel = ctrl.selected_task_id.as_deref()
                                                == Some(t.id.as_str());
                                            let card_frame_style = if is_attention && !is_sel {
                                                egui::Frame::new()
                                                    .fill(Color32::from_rgb(38, 22, 26))
                                                    .stroke(egui::Stroke::new(
                                                        1.2,
                                                        DANGER.linear_multiply(0.65),
                                                    ))
                                                    .corner_radius(egui::CornerRadius::same(7))
                                                    .inner_margin(egui::Margin::same(9))
                                            } else {
                                                subtle_card_frame(is_sel)
                                            };
                                            let card_resp = card_frame_style
                                                .show(ui, |ui| {
                                                    ui.with_layout(
                                                        Layout::top_down(Align::Min),
                                                        |ui| {
                                                            ui.set_width((inner_w - 20.0).max(120.0));
                                                            // Line 1: Crisp full-width title (never squeezed by badges!)
                                                            ui.label(
                                                                RichText::new(&t.title)
                                                                    .strong()
                                                                    .color(if is_sel {
                                                                        Color32::WHITE
                                                                    } else {
                                                                        TEXT_PRIMARY
                                                                    }),
                                                            );
                                                            // Line 2: Optional compact description snippet
                                                            if !t.description.trim().is_empty() {
                                                                let preview: String = t
                                                                    .description
                                                                    .trim()
                                                                    .chars()
                                                                    .take(64)
                                                                    .collect();
                                                                let suffix =
                                                                    if t.description.chars().count()
                                                                        > 64
                                                                    {
                                                                        "…"
                                                                    } else {
                                                                        ""
                                                                    };
                                                                ui.label(
                                                                    RichText::new(format!(
                                                                        "{preview}{suffix}"
                                                                    ))
                                                                    .small()
                                                                    .color(TEXT_MUTED),
                                                                );
                                                            }
                                                            ui.add_space(4.0);
                                                            // Line 3: Dedicated non-wrapping pill row (NEVER crushes vertically!)
                                                            ui.horizontal_wrapped(|ui| {
                                                                ui.spacing_mut().item_spacing =
                                                                    egui::vec2(5.0, 4.0);
                                                                badge(
                                                                    ui,
                                                                    i18n::risk_lane_label(
                                                                        loc, t.lane,
                                                                    ),
                                                                    lane_color(t.lane),
                                                                );
                                                                if t.execution_mode
                                                                    == TaskExecutionMode::Race
                                                                {
                                                                    badge(
                                                                        ui,
                                                                        if is_zh {
                                                                            "竞速"
                                                                        } else {
                                                                            "Race"
                                                                        },
                                                                        Color32::from_rgb(
                                                                            244, 114, 182,
                                                                        ),
                                                                    );
                                                                }
                                                                if !matches!(
                                                                    t.status,
                                                                    TaskStatus::Pending
                                                                        | TaskStatus::Done
                                                                ) {
                                                                    badge(
                                                                        ui,
                                                                        i18n::task_status_label(
                                                                            loc, t.status,
                                                                        ),
                                                                        task_status_color(t.status),
                                                                    );
                                                                }
                                                                if !t.deps.is_empty() {
                                                                    let dep_lbl = if is_zh {
                                                                        format!(
                                                                            "依赖 {}",
                                                                            t.deps.len()
                                                                        )
                                                                    } else {
                                                                        format!(
                                                                            "{} dep",
                                                                            t.deps.len()
                                                                        )
                                                                    };
                                                                    badge(ui, dep_lbl, TEXT_MUTED);
                                                                }
                                                                // Show active worker engine if currently running
                                                                if let Some(run) = ctrl
                                                                    .snapshot
                                                                    .active_runs
                                                                    .iter()
                                                                    .find(|r| {
                                                                        r.task_id == t.id
                                                                            && matches!(
                                                                                r.status,
                                                                                WorkerRunStatus::Running
                                                                                    | WorkerRunStatus::Queued
                                                                            )
                                                                    })
                                                                {
                                                                    badge(
                                                                        ui,
                                                                        engine_short(run.engine),
                                                                        SUCCESS,
                                                                    );
                                                                }
                                                            });
                                                        },
                                                    );
                                                })
                                                .response
                                                .interact(egui::Sense::click());
                                            if card_resp.clicked() {
                                                ctrl.selected_task_id = Some(t.id.clone());
                                            }
                                            ui.add_space(6.0);
                                        }
                                    });
                            });
                        });
                }
            });
        });

    // 3. Clean Task Inspector Drawer (below board, filling remaining space)
    if let Some(tid) = ctrl.selected_task_id.clone() {
        ui.add_space(8.0);
        render_task_inspector(ctrl, ui, &tid, loc, is_zh);
    }
}

fn render_quick_task_composer(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
) {
    let mut submit_now = false;
    let compact = ctrl.selected_task_id.is_some();
    let race_ok = ctrl
        .active_project()
        .is_some_and(|p| repo_supports_race(&p.primary_repo_path));
    if !race_ok && ctrl.drafts.task_execution_mode == TaskExecutionMode::Race {
        ctrl.drafts.task_execution_mode = TaskExecutionMode::Single;
    }

    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());

        // Row 1: Title + Risk Lane selector + Race toggle (Git+HEAD guarded!) + Add CTA
        ui.horizontal(|ui| {
            let title_w = (ui.available_width() - 430.0).clamp(180.0, 560.0);
            let title_resp = ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.task_title)
                    .desired_width(title_w)
                    .min_size(egui::vec2(title_w, 28.0))
                    .hint_text(i18n::t(loc, "tasks.title_hint")),
            );
            if ctrl.focus_next == Some(FocusTarget::TaskTitle) {
                title_resp.request_focus();
                ctrl.focus_next = None;
            }
            if title_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit_now = true;
            }

            let prev_lane = ctrl.drafts.task_lane;
            segmented_control(
                ui,
                &mut ctrl.drafts.task_lane,
                &[
                    (RiskLane::Fast, i18n::risk_lane_label(loc, RiskLane::Fast)),
                    (
                        RiskLane::Standard,
                        i18n::risk_lane_label(loc, RiskLane::Standard),
                    ),
                    (RiskLane::Full, i18n::risk_lane_label(loc, RiskLane::Full)),
                ],
            );
            if ctrl.drafts.task_lane != RiskLane::Full {
                ctrl.drafts.task_execution_mode = TaskExecutionMode::Single;
            } else if prev_lane != RiskLane::Full
                && ctrl.drafts.task_spec_key.trim().is_empty()
                && !ctrl.drafts.task_title.trim().is_empty()
            {
                let existing: Vec<&str> = ctrl.bb_entries.iter().map(|e| e.key.as_str()).collect();
                ctrl.drafts.task_spec_key = unique_auto_spec_key(&ctrl.drafts.task_title, &existing);
            }

            if ctrl.drafts.task_lane == RiskLane::Full {
                let mut is_race =
                    race_ok && ctrl.drafts.task_execution_mode == TaskExecutionMode::Race;
                let cb_resp = ui
                    .add_enabled(
                        race_ok,
                        egui::Checkbox::new(&mut is_race, i18n::t(loc, "tasks.race_label")),
                    )
                    .on_disabled_hover_text(if is_zh {
                        "竞速模式需要已初始化并至少有一次提交的 Git 仓库"
                    } else {
                        "Race mode requires a Git repository with at least one commit (HEAD)"
                    });
                if race_ok && cb_resp.changed() {
                    ctrl.drafts.task_execution_mode = if is_race {
                        TaskExecutionMode::Race
                    } else {
                        TaskExecutionMode::Single
                    };
                }
            }

            let can_add =
                !ctrl.drafts.task_title.trim().is_empty() && ctrl.active_project().is_some();
            if primary_cta(
                ui,
                i18n::t(loc, "tasks.add_cta"),
                can_add,
                i18n::t(loc, "tasks.add_disabled_hint"),
            )
            .clicked()
            {
                submit_now = true;
            }
        });

        // Compact to 1 row when Inspector is open so Kanban columns retain >=320px height
        if !compact {
            ui.label(
                RichText::new(i18n::risk_lane_hint(loc, ctrl.drafts.task_lane))
                    .small()
                    .color(TEXT_MUTED),
            );
            ui.add_space(4.0);
            ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.task_description)
                    .desired_width(f32::INFINITY)
                    .min_size(egui::vec2(240.0, 26.0))
                    .hint_text(i18n::t(loc, "tasks.desc_hint")),
            );
        }

        // Auto-surface required Spec Key inline whenever Full lane is selected!
        if ctrl.drafts.task_lane == RiskLane::Full && !compact {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(i18n::t(loc, "tasks.spec_required_hint"))
                        .small()
                        .color(PURPLE),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.task_spec_key)
                        .desired_width(200.0)
                        .hint_text("spec/my-change"),
                );
                if !ctrl.bb_entries.is_empty() {
                    egui::ComboBox::from_id_salt("full_spec_picker")
                        .width(150.0)
                        .selected_text(if is_zh { "选择已有黑板" } else { "Pick existing..." })
                        .show_ui(ui, |ui| {
                            for entry in &ctrl.bb_entries {
                                if ui.selectable_label(
                                    ctrl.drafts.task_spec_key == entry.key,
                                    &entry.key,
                                ).clicked() {
                                    ctrl.drafts.task_spec_key = entry.key.clone();
                                }
                            }
                        });
                }
            });
        }

        if !compact {
            ui.add_space(2.0);
            egui::CollapsingHeader::new(i18n::t(loc, "ui.advanced"))
                .id_salt("task_composer_adv")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(if is_zh { "范围 (Scope):" } else { "Scope:" });
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.task_scope)
                                .desired_width(120.0)
                                .hint_text("repo-root"),
                        );
                        ui.label(if is_zh { "写入白名单:" } else { "Allowlist:" });
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.task_write_allowlist)
                                .desired_width(200.0)
                                .hint_text("src/**, docs/**"),
                        );
                        ui.label(if is_zh { "前置任务:" } else { "Deps:" });
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.task_deps)
                                .desired_width(140.0)
                                .hint_text("task-id-1, task-id-2"),
                        );
                        ui.label(if is_zh { "场景模板:" } else { "Scenarios:" });
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.task_scenarios)
                                .desired_width(150.0)
                                .hint_text("feature-standard"),
                        );
                    });
                });
        }

        // Submit handler: validate BEFORE writing spec/... and keep drafts intact until daemon confirms!
        if submit_now
            && !ctrl.drafts.task_title.trim().is_empty()
            && let Some(pid) = ctrl.active_project().map(|p| p.id.clone())
        {
            if ctrl.drafts.task_lane == RiskLane::Full
                && ctrl.drafts.task_execution_mode == TaskExecutionMode::Race
                && !race_ok
            {
                ctrl.push_toast(
                    ToastLevel::Warning,
                    if is_zh {
                        "竞速模式需要已初始化并有提交的 Git 仓库"
                    } else {
                        "Race mode requires a Git repository with at least one commit"
                    },
                );
                return;
            }
            let allowlist = parse_csv(&ctrl.drafts.task_write_allowlist);
            let deps = parse_csv(&ctrl.drafts.task_deps);
            if let Err(msg) =
                validate_task_composer_inputs(&pid, &allowlist, &deps, &ctrl.snapshot.tasks, is_zh)
            {
                ctrl.push_toast(ToastLevel::Warning, msg);
                return;
            }
            let title = ctrl.drafts.task_title.trim().to_string();
            let description = ctrl.drafts.task_description.trim().to_string();
            let scope_raw = ctrl.drafts.task_scope.trim().to_string();
            let spec_key = if ctrl.drafts.task_lane == RiskLane::Full {
                let raw = ctrl.drafts.task_spec_key.trim().to_string();
                let key = if raw.is_empty() {
                    let existing: Vec<&str> =
                        ctrl.bb_entries.iter().map(|e| e.key.as_str()).collect();
                    unique_auto_spec_key(&title, &existing)
                } else {
                    raw
                };
                if !ctrl.bb_entries.iter().any(|e| e.key == key) {
                    let spec_val = serde_json::json!({
                        "title": title,
                        "goal": if description.is_empty() { &title } else { &description },
                    });
                    ctrl.bb_cas_set(
                        format!("project:{pid}"),
                        key.clone(),
                        0,
                        spec_val.to_string(),
                        "human",
                    );
                }
                Some(key)
            } else {
                None
            };
            ctrl.upsert_task(TaskSpec {
                id: None,
                project_id: pid,
                swarm_id: None,
                title,
                description,
                deps,
                lane: ctrl.drafts.task_lane,
                execution_mode: ctrl.drafts.task_execution_mode,
                scope: (!scope_raw.is_empty()).then_some(scope_raw),
                write_allowlist: allowlist,
                scenarios: parse_csv(&ctrl.drafts.task_scenarios),
                prompt_override: None,
                skill_ops: vec![],
                ratchets: vec![],
                spec_key,
                race_engines: vec![],
                assignee_bot_id: None,
                actor_id: None,
                branch: None,
                status: Some(TaskStatus::Pending),
            });
            ctrl.focus_next = Some(FocusTarget::TaskTitle);
        }
    });
}

fn render_task_inspector(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    tid: &str,
    loc: Locale,
    is_zh: bool,
) {
    let task_meta = ctrl.snapshot.tasks.iter().find(|t| t.id == tid).cloned();
    let title = task_meta
        .as_ref()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| tid.to_string());

    egui::ScrollArea::vertical()
        .id_salt(("task_inspector_scroll", tid))
        .show(ui, |ui| {
            card_frame(true).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&title).strong().size(15.0).color(TEXT_PRIMARY));
                    if let Some(t) = &task_meta {
                        badge(
                            ui,
                            i18n::task_status_label(loc, t.status),
                            task_status_color(t.status),
                        );
                        badge(
                            ui,
                            i18n::risk_lane_label(loc, t.lane),
                            lane_color(t.lane),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").clicked() {
                            ctrl.selected_task_id = None;
                        }
                        if confirm_danger_action_button(
                            ui,
                            &mut ctrl.confirm_delete_key,
                            &format!("del-task-{tid}"),
                            i18n::t(loc, "tasks.delete_task"),
                            i18n::t(loc, "action.confirm_delete"),
                            true,
                            loc,
                        ) {
                            ctrl.delete_task(tid.to_string());
                            ctrl.selected_task_id = None;
                        }
                        if let Some(t) = &task_meta
                            && t.status != TaskStatus::Done
                            && !(t.status == TaskStatus::Escalated
                                && t.pow_status.as_deref() == Some("cancelled"))
                            && ui.small_button(i18n::t(loc, "tasks.cancel_task")).clicked()
                        {
                            ctrl.cancel_task(tid.to_string());
                        }
                        if ui
                            .small_button(if is_zh { "打开任务对话" } else { "Open Chat Thread" })
                            .clicked()
                        {
                            ctrl.select_chat_channel(format!("swarm:{tid}"));
                            ctrl.on_tab_selected(NavTab::Chat);
                        }
                        if let Some(t) = &task_meta
                            && ui.small_button(i18n::t(loc, "tasks.preview_context")).clicked()
                        {
                            let spec = TaskSpec {
                                id: Some(t.id.clone()),
                                project_id: t.project_id.clone(),
                                swarm_id: t.swarm_id.clone(),
                                title: t.title.clone(),
                                description: t.description.clone(),
                                deps: t.deps.clone(),
                                lane: t.lane,
                                execution_mode: t.execution_mode,
                                scope: Some(t.scope.clone()),
                                write_allowlist: t.write_allowlist.clone(),
                                scenarios: t.scenarios.clone(),
                                prompt_override: t.prompt_override.clone(),
                                skill_ops: t.skill_ops.clone(),
                                ratchets: t.ratchets.clone(),
                                spec_key: t.spec_key.clone(),
                                race_engines: t.race_engines.clone(),
                                assignee_bot_id: t.assignee_bot_id.clone(),
                                actor_id: None,
                                branch: t.branch.clone(),
                                status: Some(t.status),
                            };
                            ctrl.preview_capabilities(
                                t.project_id.clone(),
                                BotRole::Worker,
                                None,
                                Some(spec),
                            );
                        }
                        if ui.small_button(i18n::t(loc, "tasks.run_ratchets")).clicked() {
                            ctrl.run_task_ratchets(tid.to_string());
                        }
                    });
                });

                if let Some(t) = &task_meta
                    && !t.description.trim().is_empty()
                {
                    ui.add_space(4.0);
                    ui.label(RichText::new(&t.description).color(TEXT_SECONDARY));
                }

                // Inline pending Inbox triage directly inside Task Inspector (zero forced tab switch!)
                let pending_items: Vec<_> = ctrl
                    .visible_user_inbox()
                    .into_iter()
                    .filter(|item| {
                        item.status == InboxStatus::Pending && item.payload_json.contains(tid)
                    })
                    .cloned()
                    .collect();
                if !pending_items.is_empty() {
                    let projects = ctrl.snapshot.projects.clone();
                    let bots = ctrl.snapshot.bots.clone();
                    let all_tasks = ctrl.snapshot.tasks.clone();
                    ui.add_space(6.0);
                    for item in pending_items {
                        let parsed = parse_inbox_card_localized(
                            loc, &item, &projects, &bots, &all_tasks,
                        );
                        egui::Frame::new()
                            .fill(Color32::from_rgb(48, 34, 18))
                            .stroke(egui::Stroke::new(1.0, WARNING.linear_multiply(0.65)))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    badge(ui, i18n::inbox_category_label(loc, item.category), WARNING);
                                    ui.label(
                                        RichText::new(&parsed.headline)
                                            .small()
                                            .strong()
                                            .color(Color32::from_rgb(253, 224, 71)),
                                    );
                                    if item.category == InboxCategory::Decision
                                        && !parsed.decision_options.is_empty()
                                    {
                                        for (idx, opt) in parsed.decision_options.iter().enumerate() {
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new(format!("[{}] {}", idx + 1, opt))
                                                            .small()
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    )
                                                    .fill(ACCENT_FILL)
                                                    .stroke(egui::Stroke::new(1.0, ACCENT)),
                                                )
                                                .clicked()
                                            {
                                                ctrl.resolve_inbox(
                                                    &item.id,
                                                    true,
                                                    Some(format!("choice: {opt}")),
                                                );
                                            }
                                        }
                                    } else if item.category == InboxCategory::Approval {
                                        if ui.small_button(i18n::t(loc, "action.approve")).clicked() {
                                            ctrl.resolve_inbox(&item.id, true, None);
                                        }
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(i18n::t(loc, "action.reject"))
                                                        .small()
                                                        .color(DANGER),
                                                )
                                                .stroke(egui::Stroke::new(1.0, DANGER.linear_multiply(0.6))),
                                            )
                                            .clicked()
                                        {
                                            ctrl.resolve_inbox(&item.id, false, None);
                                        }
                                    } else if ui
                                        .small_button(if is_zh {
                                            "已知晓并关闭"
                                        } else {
                                            "Acknowledge & Dismiss"
                                        })
                                        .clicked()
                                    {
                                        ctrl.resolve_inbox(&item.id, true, None);
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(if is_zh {
                                                    "收件箱 ↗"
                                                } else {
                                                    "Open in Inbox ↗"
                                                })
                                                .small()
                                                .color(TEXT_MUTED),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        ctrl.selected_inbox_id = Some(item.id.clone());
                                        ctrl.on_tab_selected(NavTab::Inbox);
                                    }
                                });
                            });
                        ui.add_space(4.0);
                    }
                }

                // Human-readable DAG dependency chips (resolved to task titles!)
                if let Some(t) = &task_meta
                    && !t.deps.is_empty()
                {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(i18n::t(loc, "tasks.depends_on"))
                                .small()
                                .color(TEXT_MUTED),
                        );
                        for dep_id in &t.deps {
                            let dep_meta = ctrl.snapshot.tasks.iter().find(|x| &x.id == dep_id);
                            let dep_label = match dep_meta {
                                Some(d) => format!(
                                    "{} ({})",
                                    d.title,
                                    i18n::task_status_label(loc, d.status)
                                ),
                                None => dep_id.clone(),
                            };
                            if ui.small_button(dep_label).clicked() {
                                ctrl.selected_task_id = Some(dep_id.clone());
                            }
                        }
                    });
                }

                // Worker Runs
                let runs: Vec<_> = ctrl
                    .snapshot
                    .active_runs
                    .iter()
                    .filter(|r| r.task_id == tid)
                    .cloned()
                    .collect();
                if !runs.is_empty() {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.label(
                        RichText::new(format!("{} ({})", i18n::t(loc, "tasks.worker_runs"), runs.len()))
                            .strong(),
                    );
                    for run in runs {
                        ui.horizontal_wrapped(|ui| {
                            badge(ui, i18n::worker_run_role_label(loc, run.role), SKY);
                            badge(ui, engine_short(run.engine), TEXT_SECONDARY);
                            badge(
                                ui,
                                i18n::worker_run_status_label(loc, run.status),
                                match run.status {
                                    WorkerRunStatus::Succeeded => SUCCESS,
                                    WorkerRunStatus::Failed
                                    | WorkerRunStatus::TimedOut
                                    | WorkerRunStatus::Cancelled => DANGER,
                                    _ => SKY,
                                },
                            );
                            if ui.small_button(i18n::t(loc, "tasks.view_terminal")).clicked() {
                                ctrl.attach_worker_terminal(run.id.clone(), 100, 24);
                            }
                            if matches!(
                                run.status,
                                WorkerRunStatus::Queued | WorkerRunStatus::Running
                            ) && ui.small_button(i18n::t(loc, "action.cancel")).clicked()
                            {
                                ctrl.cancel_worker_run(run.id.clone());
                            }
                        });
                    }
                }

                // Read-only Worker Run terminal drawer
                if let Some(attached_id) = ctrl.attached_run_id.clone()
                    && let Some(term) = ctrl.worker_terminals.get_mut(&attached_id)
                {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        badge(
                            ui,
                            if is_zh {
                                "只读 Worker 日志终端"
                            } else {
                                "Read-Only Worker Log Terminal"
                            },
                            SKY,
                        );
                        if ui.small_button(i18n::t(loc, "action.close")).clicked() {
                            ctrl.attached_run_id = None;
                        }
                    });
                    let _ignored = crate::terminal::render_terminal_canvas(ui, term, 12.0);
                }

                // Automated Checks (Ratchets)
                if let Some(t) = &task_meta
                    && let Some(raw_pow) = &t.pow_evidence_json
                    && let Ok(pow) = serde_json::from_str::<PowEvidence>(raw_pow)
                    && !pow.ratchets.is_empty()
                {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.label(
                        RichText::new(if is_zh { "自动校验结果" } else { "Automated Checks" })
                            .strong(),
                    );
                    for r in &pow.ratchets {
                        let ok = r.exit_code == 0 && !r.timed_out;
                        ui.horizontal_wrapped(|ui| {
                            badge(
                                ui,
                                format!("{}: {}", r.ratchet_id, if ok { "PASS" } else { "FAIL" }),
                                if ok { SUCCESS } else { DANGER },
                            );
                            ui.label(RichText::new(&r.summary).small().color(TEXT_SECONDARY));
                        });
                    }
                }

                // Structured Review Findings (BLOCKER cards + collapsible NITs)
                if let Some(t) = &task_meta
                    && !t.review_reports.is_empty()
                {
                    ui.add_space(6.0);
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
                            RichText::new(if is_zh {
                                format!("第 {} 轮审校：{}", report.round, report.summary)
                            } else {
                                format!("Review Round {}: {}", report.round, report.summary)
                            })
                            .strong(),
                        );
                        for (idx, f) in blockers {
                            accent_card(ui, DANGER, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    badge(ui, "BLOCKER", DANGER);
                                    let loc_txt = match (&f.file, f.line) {
                                        (Some(file), Some(line)) => format!("{file}:{line}"),
                                        (Some(file), None) => file.clone(),
                                        _ => String::new(),
                                    };
                                    if !loc_txt.is_empty() {
                                        ui.label(
                                            RichText::new(loc_txt).monospace().strong().color(SKY),
                                        );
                                    }
                                    if let Some(adj) = f.adjudication {
                                        badge(ui, format!("{adj:?}"), TEXT_MUTED);
                                    }
                                });
                                ui.label(RichText::new(&f.rationale).color(TEXT_PRIMARY));
                                ui.horizontal(|ui| {
                                    if ui
                                        .small_button(if is_zh { "接受（需修复）" } else { "Accept" })
                                        .clicked()
                                    {
                                        ctrl.adjudicate_finding(
                                            tid.to_string(),
                                            report.round,
                                            idx,
                                            FindingAdjudication::Accept,
                                            None,
                                        );
                                    }
                                    if ui
                                        .small_button(if is_zh { "忽略（非阻塞）" } else { "Drop" })
                                        .clicked()
                                    {
                                        ctrl.adjudicate_finding(
                                            tid.to_string(),
                                            report.round,
                                            idx,
                                            FindingAdjudication::Drop,
                                            None,
                                        );
                                    }
                                });
                            });
                            ui.add_space(4.0);
                        }
                        if !nits.is_empty() {
                            egui::CollapsingHeader::new(format!("NITs ({})", nits.len()))
                                .id_salt(format!("nits_{tid}_{}", report.round))
                                .default_open(false)
                                .show(ui, |ui| {
                                    for nit in nits {
                                        ui.label(
                                            RichText::new(format!("• {}", nit.rationale))
                                                .small()
                                                .color(TEXT_SECONDARY),
                                        );
                                    }
                                });
                        }
                    }
                }

                // Manual Review / PoW tucked cleanly inside Advanced
                ui.add_space(6.0);
                egui::CollapsingHeader::new(i18n::t(loc, "ui.advanced"))
                    .id_salt(format!("task_adv_{tid}"))
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(if is_zh { "文件:" } else { "File:" });
                            ui.add(
                                egui::TextEdit::singleline(&mut ctrl.drafts.review_blocker_file)
                                    .desired_width(140.0)
                                    .hint_text("src/lib.rs"),
                            );
                            ui.label(if is_zh { "行号:" } else { "Line:" });
                            ui.add(
                                egui::TextEdit::singleline(&mut ctrl.drafts.review_blocker_line)
                                    .desired_width(48.0),
                            );
                            ui.label(if is_zh { "原因:" } else { "Rationale:" });
                            ui.add(
                                egui::TextEdit::singleline(&mut ctrl.drafts.review_findings)
                                    .desired_width(220.0),
                            );
                            if ui
                                .add(accent_button(i18n::t(loc, "action.approve")))
                                .clicked()
                            {
                                ctrl.submit_review(tid.to_string(), None, "approved", vec![]);
                            }
                            if ui
                                .button(if is_zh { "提交阻塞项" } else { "Submit Blocker" })
                                .clicked()
                            {
                                let line = ctrl
                                    .drafts
                                    .review_blocker_line
                                    .trim()
                                    .parse::<u32>()
                                    .unwrap_or(1)
                                    .max(1);
                                let finding = ReviewFinding {
                                    severity: ReviewSeverity::Blocker,
                                    file: Some(ctrl.drafts.review_blocker_file.trim().to_string()),
                                    line: Some(line),
                                    rationale: ctrl.drafts.review_findings.trim().to_string(),
                                    adjudication: None,
                                    adjudication_note: None,
                                };
                                ctrl.submit_review(
                                    tid.to_string(),
                                    None,
                                    "rework requested",
                                    vec![finding],
                                );
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("PoW cmd:");
                            ui.add(
                                egui::TextEdit::singleline(&mut ctrl.drafts.pow_cmd)
                                    .desired_width(140.0),
                            );
                            ui.label(if is_zh { "摘要:" } else { "Summary:" });
                            ui.add(
                                egui::TextEdit::singleline(&mut ctrl.drafts.pow_summary)
                                    .desired_width(160.0),
                            );
                            ui.label("Diff stat:");
                            ui.add(
                                egui::TextEdit::singleline(&mut ctrl.drafts.pow_diff)
                                    .desired_width(140.0),
                            );
                            if ui
                                .button(if is_zh { "提交验证证据" } else { "Submit PoW" })
                                .clicked()
                            {
                                ctrl.submit_task_pow(
                                    tid.to_string(),
                                    PowEvidence {
                                        commands: vec![PowCommandResult {
                                            command: ctrl.drafts.pow_cmd.clone(),
                                            exit_code: 0,
                                            summary: ctrl.drafts.pow_summary.clone(),
                                        }],
                                        diff_stat: ctrl.drafts.pow_diff.clone(),
                                        notes: None,
                                        ratchets: vec![],
                                    },
                                );
                            }
                        });
                    });
            });
        });
    let _ = (ACCENT, WARNING);
}

fn render_blackboard_subtab(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
) {
    egui::ScrollArea::vertical().show(ui, |ui| {
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let mut run_search = false;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if is_zh { "记忆检索:" } else { "Memory Search:" }).strong(),
                );
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.bb_search_query)
                        .desired_width(320.0)
                        .hint_text(if is_zh {
                            "搜索决策、规格说明、历史记录..."
                        } else {
                            "Search decisions, specs, history..."
                        }),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    run_search = true;
                }
                if ui
                    .add(accent_button(if is_zh { "搜索" } else { "Search" }))
                    .clicked()
                {
                    run_search = true;
                }
                if ui
                    .button(if is_zh { "查冷归档" } else { "Search Archive" })
                    .clicked()
                    && let Some(pid) = ctrl.active_project().map(|p| p.id.clone())
                {
                    ctrl.bb_search(pid, ctrl.drafts.bb_search_query.clone(), Some("cold"), 15);
                }
            });
            if run_search && let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                ctrl.bb_search(pid, ctrl.drafts.bb_search_query.clone(), Some("warm"), 15);
            }
            if !ctrl.search_hits.is_empty() {
                ui.separator();
                for hit in &ctrl.search_hits {
                    ui.horizontal(|ui| {
                        badge(ui, format!("{:?}", hit.tier), SKY);
                        ui.label(RichText::new(&hit.ref_key).strong().monospace());
                    });
                    ui.label(RichText::new(&hit.snippet).small().color(TEXT_SECONDARY));
                    ui.add_space(4.0);
                }
            }
        });

        ui.add_space(10.0);
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if is_zh {
                        "共享黑板笔记"
                    } else {
                        "Shared Notes (Blackboard)"
                    })
                    .strong(),
                );
                ui.label(if is_zh { "键名:" } else { "Key:" });
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.bb_key)
                        .desired_width(200.0)
                        .hint_text(i18n::t(loc, "bb.key_hint")),
                );
            });

            if !ctrl.bb_entries.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for entry in ctrl.bb_entries.clone() {
                        let sel = ctrl.drafts.bb_key == entry.key;
                        let pill = egui::Button::new(
                            RichText::new(format!("{} (v{})", entry.key, entry.version))
                                .small()
                                .strong()
                                .color(if sel { Color32::WHITE } else { TEXT_PRIMARY }),
                        )
                        .fill(if sel { ACCENT_FILL } else { BG_ELEVATED })
                        .stroke(egui::Stroke::new(
                            1.0,
                            if sel { ACCENT } else { BORDER_SUBTLE },
                        ))
                        .corner_radius(egui::CornerRadius::same(12));
                        if ui.add(pill).clicked() {
                            ctrl.drafts.bb_namespace = entry.namespace;
                            ctrl.drafts.bb_key = entry.key;
                            ctrl.drafts.bb_version = entry.version.to_string();
                            ctrl.drafts.bb_value = entry.value_json;
                        }
                    }
                });
            }

            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::multiline(&mut ctrl.drafts.bb_value)
                    .code_editor()
                    .desired_rows(8)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let can_save = !ctrl.drafts.bb_key.trim().is_empty();
                if primary_cta(
                    ui,
                    i18n::t(loc, "action.save"),
                    can_save,
                    if is_zh {
                        "请先填写或选择一个键名"
                    } else {
                        "Enter or select a key first"
                    },
                )
                .clicked()
                {
                    let ver = ctrl.drafts.bb_version.parse::<u64>().unwrap_or(0);
                    ctrl.bb_cas_set(
                        ctrl.drafts.bb_namespace.clone(),
                        ctrl.drafts.bb_key.trim().to_string(),
                        ver,
                        ctrl.drafts.bb_value.clone(),
                        "human",
                    );
                }
            });

            ui.add_space(4.0);
            egui::CollapsingHeader::new(i18n::t(loc, "ui.advanced"))
                .id_salt("bb_advanced_ns")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Namespace:");
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.bb_namespace)
                                .desired_width(240.0),
                        );
                        ui.label("CAS Version:");
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.bb_version)
                                .desired_width(48.0),
                        );
                        if ui.button("Get").clicked() {
                            ctrl.bb_get(
                                ctrl.drafts.bb_namespace.clone(),
                                ctrl.drafts.bb_key.clone(),
                            );
                        }
                    });
                });
        });
    });
}
