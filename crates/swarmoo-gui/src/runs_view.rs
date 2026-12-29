use std::collections::{BTreeMap, HashSet};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, ProgressBar, RichText, Stroke,
};
use swarmoo_core::{
    AuditLayer, AuditVerdict, BudgetTopUp, CompletionCriterion, DistillerStatus,
    FindingAdjudication, GenerationHandoff, LandingStatus, Locale, MergePolicy, MilestoneRecord,
    MilestoneStatus, OrchestrationConfig, OrchestrationRunDetail, OrchestrationRunStatus,
    OrchestrationRunSummary, OrchestrationStartSpec, OrchestrationStrategyInput, PauseReason,
    ProposedRatchetStatus, ReviewSeverity, RiskLane, SwarmBusKind, SwarmTaskSpec, WorkerRunStatus,
    i18n,
};

use crate::controller::{FormDrafts, GuiController, ToastLevel, parse_csv};
use crate::theme::{
    ACCENT, BG_APP, BORDER_SUBTLE, DANGER, PURPLE, SKY, SUCCESS, TEXT_DIM, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, accent_button, badge, card_frame,
    confirm_danger_action_button, engine_short, format_ts, segmented_control,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditBadgeState {
    Passed,
    Blocked,
    Pending,
}

fn parse_optional_u64(raw: &str, field: &str, is_zh: bool) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse::<u64>().map(Some).map_err(|_| {
        if is_zh {
            format!("{field} 必须是正整数")
        } else {
            format!("{field} must be a positive integer")
        }
    })
}

fn parse_u32_or_default(raw: &str, default: u32, field: &str, is_zh: bool) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default);
    }
    trimmed.parse::<u32>().map_err(|_| {
        if is_zh {
            format!("{field} 必须是正整数")
        } else {
            format!("{field} must be a positive integer")
        }
    })
}

/// Parses newline- or comma-separated human-friendly completion criteria lines.
/// Supported forms: `clean_git`, `file:<path>`, `ratchet:<id>`, `max_diff:<lines>`,
/// `bb:<key>`, `regex:<path>:<pattern>`.
pub fn parse_criteria_lines(raw: &str, is_zh: bool) -> Result<Vec<CompletionCriterion>, String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("clean_git") {
            out.push(CompletionCriterion::CleanGitStatus);
        } else if let Some(path) = trimmed.strip_prefix("file:") {
            let p = path.trim();
            if p.is_empty() {
                return Err(if is_zh {
                    "file: 后需填写相对路径".into()
                } else {
                    "file: requires a relative path".into()
                });
            }
            out.push(CompletionCriterion::FileExists {
                path: p.to_string(),
            });
        } else if let Some(id) = trimmed.strip_prefix("ratchet:") {
            let r = id.trim();
            if r.is_empty() {
                return Err(if is_zh {
                    "ratchet: 后需填写校验 ID".into()
                } else {
                    "ratchet: requires a ratchet ID".into()
                });
            }
            out.push(CompletionCriterion::RatchetPass {
                ratchet_id: r.to_string(),
            });
        } else if let Some(lines) = trimmed.strip_prefix("max_diff:") {
            let n = lines.trim().parse::<u32>().map_err(|_| -> String {
                if is_zh {
                    "max_diff: 后需填写整数行数".into()
                } else {
                    "max_diff: requires an integer line limit".into()
                }
            })?;
            out.push(CompletionCriterion::MaxDiffLines { max_lines: n });
        } else if let Some(key) = trimmed.strip_prefix("bb:") {
            let k = key.trim();
            if k.is_empty() {
                return Err(if is_zh {
                    "bb: 后需填写黑板键名".into()
                } else {
                    "bb: requires a blackboard key".into()
                });
            }
            out.push(CompletionCriterion::BlackboardKeyPresent {
                key: k.to_string(),
                min_version: None,
            });
        } else if let Some(rest) = trimmed.strip_prefix("regex:") {
            let Some((path, pattern)) = rest.split_once(':') else {
                return Err(if is_zh {
                    "regex: 格式应为 regex:<path>:<pattern>".into()
                } else {
                    "regex: format must be regex:<path>:<pattern>".into()
                });
            };
            out.push(CompletionCriterion::FileMatchesRegex {
                path: path.trim().to_string(),
                pattern: pattern.trim().to_string(),
                must_match: true,
            });
        } else {
            return Err(if is_zh {
                format!("无法识别的完成条件: {trimmed}")
            } else {
                format!("Unrecognized completion criterion: {trimmed}")
            });
        }
    }
    Ok(out)
}

/// Editable composer row for a standalone Swarm task DAG node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmTaskDraft {
    pub local_task_id: String,
    pub title: String,
    pub deps: String,
    pub write_allowlist: String,
    pub lane: RiskLane,
}

impl Default for SwarmTaskDraft {
    fn default() -> Self {
        Self {
            local_task_id: String::new(),
            title: String::new(),
            deps: String::new(),
            write_allowlist: String::new(),
            lane: RiskLane::Standard,
        }
    }
}

impl SwarmTaskDraft {
    fn is_blank(&self) -> bool {
        self.local_task_id.trim().is_empty()
            && self.title.trim().is_empty()
            && self.deps.trim().is_empty()
            && self.write_allowlist.trim().is_empty()
    }
}

/// Validates and converts non-blank Swarm composer rows into `SwarmTaskSpec` entries.
pub fn parse_swarm_task_drafts(
    rows: &[SwarmTaskDraft],
    is_zh: bool,
) -> Result<Vec<SwarmTaskSpec>, String> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for (idx, row) in rows.iter().enumerate() {
        if row.is_blank() {
            continue;
        }
        let n = idx + 1;
        let local_task_id = row.local_task_id.trim();
        if local_task_id.is_empty() {
            return Err(if is_zh {
                format!("Swarm 任务 #{n} 缺少 ID")
            } else {
                format!("Swarm task #{n} requires a task ID")
            });
        }
        if !seen_ids.insert(local_task_id) {
            return Err(if is_zh {
                format!("Swarm 任务 ID 重复: {local_task_id}")
            } else {
                format!("Duplicate Swarm task ID: {local_task_id}")
            });
        }
        let title = row.title.trim();
        if title.is_empty() {
            return Err(if is_zh {
                format!("Swarm 任务 {local_task_id} 缺少标题")
            } else {
                format!("Swarm task '{local_task_id}' requires a title")
            });
        }
        out.push(SwarmTaskSpec {
            local_task_id: local_task_id.to_string(),
            title: title.to_string(),
            description: String::new(),
            deps: parse_csv(&row.deps),
            scope: None,
            write_allowlist: parse_csv(&row.write_allowlist),
            lane: row.lane,
            ratchets: Vec::new(),
            criteria: Vec::new(),
        });
    }
    if out.is_empty() {
        return Err(if is_zh {
            "Swarm 模式至少需要一个任务".into()
        } else {
            "Swarm strategy requires at least one task".into()
        });
    }
    Ok(out)
}

/// Validates the New Run composer drafts and builds an `OrchestrationStartSpec`.
pub fn build_orchestration_start_spec(
    project_id: &str,
    drafts: &FormDrafts,
    is_zh: bool,
) -> Result<OrchestrationStartSpec, String> {
    build_orchestration_start_spec_with_swarm_tasks(project_id, drafts, Vec::new(), is_zh)
}

/// Validates the New Run composer drafts together with parsed Swarm DAG tasks.
pub fn build_orchestration_start_spec_with_swarm_tasks(
    project_id: &str,
    drafts: &FormDrafts,
    swarm_tasks: Vec<SwarmTaskSpec>,
    is_zh: bool,
) -> Result<OrchestrationStartSpec, String> {
    let objective = drafts.orch_objective.trim();
    if objective.is_empty() {
        return Err(if is_zh {
            "请填写运行目标".into()
        } else {
            "Objective is required".into()
        });
    }
    let criteria = parse_criteria_lines(&drafts.orch_criteria_text, is_zh)?;
    if drafts.orch_strategy == OrchestrationStrategyInput::Goal && criteria.is_empty() {
        return Err(if is_zh {
            "Goal 模式至少需要一条完成条件".into()
        } else {
            "Goal strategy requires at least one completion criterion".into()
        });
    }
    if drafts.orch_strategy == OrchestrationStrategyInput::Swarm && swarm_tasks.is_empty() {
        return Err(if is_zh {
            "Swarm 模式至少需要一个任务".into()
        } else {
            "Swarm strategy requires at least one task".into()
        });
    }

    let defaults = OrchestrationConfig::default();
    let explore_candidates = parse_u32_or_default(
        &drafts.orch_explore_candidates,
        defaults.explore_candidates,
        "explore_candidates",
        is_zh,
    )?;
    if !(1..=3).contains(&explore_candidates) {
        return Err(if is_zh {
            "explore_candidates 必须介于 1 到 3 之间".into()
        } else {
            "explore_candidates must be between 1 and 3".into()
        });
    }
    let max_rounds = parse_u32_or_default(
        &drafts.orch_max_rounds,
        defaults.max_rounds,
        "max_rounds",
        is_zh,
    )?;
    let max_generations = parse_u32_or_default(
        &drafts.orch_max_generations,
        defaults.max_generations,
        "max_generations",
        is_zh,
    )?;
    let max_parallel_workers = parse_u32_or_default(
        &drafts.orch_max_parallel,
        defaults.max_parallel_workers as u32,
        "max_parallel_workers",
        is_zh,
    )? as usize;
    let max_audit_attempts = parse_u32_or_default(
        &drafts.orch_max_audit_attempts,
        defaults.max_audit_attempts,
        "max_audit_attempts",
        is_zh,
    )?;
    let max_total_tokens =
        parse_optional_u64(&drafts.orch_max_total_tokens, "max_total_tokens", is_zh)?;
    let max_total_wall_clock_secs = parse_optional_u64(
        &drafts.orch_max_total_wall_clock_secs,
        "max_total_wall_clock_secs",
        is_zh,
    )?;

    Ok(OrchestrationStartSpec {
        project_id: project_id.to_string(),
        strategy: drafts.orch_strategy,
        objective: objective.to_string(),
        constraints: parse_csv(&drafts.orch_constraints),
        spec_key: None,
        criteria,
        inline_ratchets: Vec::new(),
        milestones: Vec::new(),
        swarm_tasks: if drafts.orch_strategy == OrchestrationStrategyInput::Swarm {
            swarm_tasks
        } else {
            Vec::new()
        },
        config: OrchestrationConfig {
            explore_candidates,
            max_rounds,
            max_parallel_workers,
            max_generations,
            max_audit_attempts,
            auto_decompose: drafts.orch_auto_decompose,
            require_plan_approval: drafts.orch_require_plan_approval,
            allow_test_modification: drafts.orch_allow_test_mod,
            protected_paths: parse_csv(&drafts.orch_protected_paths),
            write_allowlist: parse_csv(&drafts.orch_write_allowlist),
            merge_policy: drafts.orch_merge_policy,
            max_total_tokens,
            max_total_wall_clock_secs,
            ..defaults
        },
    })
}

/// Computes per-layer audit badge states for a Milestone, ignoring superseded verdicts.
pub fn milestone_audit_badges(
    ms: &MilestoneRecord,
    verdicts: &[AuditVerdict],
) -> Vec<(AuditLayer, AuditBadgeState)> {
    ms.required_audit_layers
        .iter()
        .map(|&layer| {
            let latest = verdicts
                .iter()
                .filter(|v| {
                    !v.superseded && v.milestone_scope == ms.id && v.layer == layer
                })
                .max_by_key(|v| (v.audit_attempt, v.created_at));
            let state = match latest {
                Some(v) if v.approved => AuditBadgeState::Passed,
                Some(_) => AuditBadgeState::Blocked,
                None => AuditBadgeState::Pending,
            };
            (layer, state)
        })
        .collect()
}

fn summary_audit_badge(
    detail: Option<&OrchestrationRunDetail>,
    run_id: &str,
) -> AuditBadgeState {
    let Some(detail) = detail.filter(|d| d.summary.id == run_id) else {
        return AuditBadgeState::Pending;
    };
    let active: Vec<&AuditVerdict> = detail
        .audit_verdicts
        .iter()
        .filter(|v| !v.superseded)
        .collect();
    if active.is_empty() {
        return AuditBadgeState::Pending;
    }
    if active.iter().any(|v| !v.approved) {
        AuditBadgeState::Blocked
    } else {
        AuditBadgeState::Passed
    }
}

fn run_status_color(status: OrchestrationRunStatus) -> Color32 {
    match status {
        OrchestrationRunStatus::Completed => SUCCESS,
        OrchestrationRunStatus::Running | OrchestrationRunStatus::Planning => SKY,
        OrchestrationRunStatus::Rotating | OrchestrationRunStatus::Auditing => PURPLE,
        OrchestrationRunStatus::Paused
        | OrchestrationRunStatus::AwaitingPlanApproval
        | OrchestrationRunStatus::StoppedByLimit => WARNING,
        OrchestrationRunStatus::Escalated | OrchestrationRunStatus::Cancelled => DANGER,
    }
}

fn milestone_status_color(status: MilestoneStatus) -> Color32 {
    match status {
        MilestoneStatus::Completed => SUCCESS,
        MilestoneStatus::Running => SKY,
        MilestoneStatus::Auditing => PURPLE,
        MilestoneStatus::BlockedByAudit | MilestoneStatus::Escalated | MilestoneStatus::Cancelled => {
            DANGER
        }
        MilestoneStatus::Blocked => WARNING,
        MilestoneStatus::Pending => TEXT_MUTED,
    }
}

fn audit_badge_meta(state: AuditBadgeState, is_zh: bool) -> (&'static str, Color32) {
    match (state, is_zh) {
        (AuditBadgeState::Passed, false) => ("Passed", SUCCESS),
        (AuditBadgeState::Passed, true) => ("已通过", SUCCESS),
        (AuditBadgeState::Blocked, false) => ("Blocked", DANGER),
        (AuditBadgeState::Blocked, true) => ("已阻塞", DANGER),
        (AuditBadgeState::Pending, false) => ("Pending", TEXT_MUTED),
        (AuditBadgeState::Pending, true) => ("待审计", TEXT_MUTED),
    }
}

fn audit_layer_short(layer: AuditLayer) -> &'static str {
    match layer {
        AuditLayer::DeterministicRatchet => "L1",
        AuditLayer::SpecConformance => "L2",
        AuditLayer::AdversarialAudit => "L3",
        AuditLayer::Challenge => "Chg",
    }
}

fn bus_kind_color(kind: SwarmBusKind) -> Color32 {
    match kind {
        SwarmBusKind::Assign => SKY,
        SwarmBusKind::Progress => TEXT_SECONDARY,
        SwarmBusKind::Done => SUCCESS,
        SwarmBusKind::Challenge => WARNING,
        SwarmBusKind::Handover => PURPLE,
        SwarmBusKind::StallAlert | SwarmBusKind::Escalation => DANGER,
    }
}

fn short_sha(sha: &str) -> &str {
    if sha.len() <= 10 { sha } else { &sha[..10] }
}

fn strategy_pill_color(strategy: OrchestrationStrategyInput) -> Color32 {
    match strategy {
        OrchestrationStrategyInput::Boost => SKY,
        OrchestrationStrategyInput::Swarm => PURPLE,
        OrchestrationStrategyInput::Teamwork => ACCENT,
        OrchestrationStrategyInput::Goal => SUCCESS,
    }
}

fn landing_status_label(status: &LandingStatus, loc: Locale) -> (String, Color32) {
    let is_zh = loc == Locale::Zh;
    match status {
        LandingStatus::KeepBranch { branch } => {
            let b = branch.as_deref().unwrap_or("-");
            (
                if is_zh {
                    format!("保留分支: {b}")
                } else {
                    format!("Keep branch: {b}")
                },
                TEXT_SECONDARY,
            )
        }
        LandingStatus::FastForwarded {
            branch,
            landed_commit_sha,
        } => (
            if is_zh {
                format!("已快进合并 {branch} ({})", short_sha(landed_commit_sha))
            } else {
                format!("Fast-forwarded {branch} ({})", short_sha(landed_commit_sha))
            },
            SUCCESS,
        ),
        LandingStatus::FallbackKeepBranch { branch, reason } => (
            if is_zh {
                format!("{} · {branch} ({reason})", i18n::t(loc, "inbox.landing_fallback_notice"))
            } else {
                format!("{} · {branch} ({reason})", i18n::t(loc, "inbox.landing_fallback_notice"))
            },
            WARNING,
        ),
    }
}

fn pause_reason_text(reason: &PauseReason, is_zh: bool) -> String {
    match reason {
        PauseReason::UserRequested => {
            if is_zh { "人工暂停".into() } else { "User requested".into() }
        }
        PauseReason::QuotaExhausted {
            resume_after_epoch_secs,
        } => match (is_zh, resume_after_epoch_secs) {
            (true, Some(ts)) => format!("配额耗尽（预计 {} 恢复）", format_ts(*ts)),
            (true, None) => "配额耗尽".into(),
            (false, Some(ts)) => format!("Quota exhausted (resume ~{})", format_ts(*ts)),
            (false, None) => "Quota exhausted".into(),
        },
        PauseReason::PendingRatchetApproval => {
            if is_zh {
                "等待审批提议校验命令".into()
            } else {
                "Pending proposed ratchet approval".into()
            }
        }
    }
}

pub fn render_runs_subtab(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
) {
    let active_pid = ctrl.active_project().map(|p| p.id.clone());

    // Action bar: New Run toggle + Refresh
    ui.horizontal(|ui| {
        let toggle_lbl = if ctrl.drafts.orch_show_new_run {
            i18n::t(loc, "action.close")
        } else {
            i18n::t(loc, "orch.new_run")
        };
        if ui
            .add(accent_button(format!("+ {toggle_lbl}")))
            .clicked()
        {
            ctrl.drafts.orch_show_new_run = !ctrl.drafts.orch_show_new_run;
        }
        if ui.button(if is_zh { "刷新" } else { "Refresh" }).clicked() {
            ctrl.list_orchestrations(active_pid.clone(), None, None, None);
            if let Some(sel) = ctrl.selected_orchestration_id.clone() {
                ctrl.select_orchestration(sel);
            }
        }
    });
    ui.add_space(6.0);

    // Progressive-disclosure New Run composer
    if ctrl.drafts.orch_show_new_run {
        render_new_run_composer(ctrl, ui, loc, is_zh, active_pid.as_deref());
        ui.add_space(8.0);
    }

    let runs: Vec<OrchestrationRunSummary> = ctrl
        .snapshot
        .orchestrations
        .iter()
        .filter(|r| active_pid.as_deref().is_none_or(|pid| r.project_id == pid))
        .cloned()
        .collect();

    if runs.is_empty() {
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(i18n::t(loc, "orch.empty_runs")).color(TEXT_MUTED));
        });
        return;
    }

    // Overview card list
    egui::ScrollArea::vertical()
        .id_salt("orch_runs_layout_scroll")
        .show(ui, |ui| {
            for run in &runs {
                let selected = ctrl.selected_orchestration_id.as_deref() == Some(run.id.as_str());
                render_run_overview_card(ctrl, ui, loc, is_zh, run, selected);
                ui.add_space(6.0);
            }

            if let Some(detail) = ctrl.selected_orchestration.clone() {
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                render_run_detail_drawer(ctrl, ui, loc, is_zh, &detail);
            }
        });
}

fn render_new_run_composer(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    active_pid: Option<&str>,
) {
    let swarm_drafts_id = ui.make_persistent_id("orch_swarm_tasks_draft");
    let mut swarm_rows = Vec::new();
    card_frame(true).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.label(RichText::new(i18n::t(loc, "orch.new_run")).strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(i18n::t(loc, "orch.strategy")).small().color(TEXT_MUTED));
            segmented_control(
                ui,
                &mut ctrl.drafts.orch_strategy,
                &[
                    (OrchestrationStrategyInput::Boost, "Boost"),
                    (OrchestrationStrategyInput::Swarm, "Swarm"),
                    (OrchestrationStrategyInput::Teamwork, "Teamwork"),
                    (OrchestrationStrategyInput::Goal, "Goal"),
                ],
            );
            badge(
                ui,
                format!("{:?}", ctrl.drafts.orch_strategy),
                strategy_pill_color(ctrl.drafts.orch_strategy),
            );
        });

        ui.label(RichText::new(i18n::t(loc, "orch.objective")).small().color(TEXT_MUTED));
        ui.add(
            egui::TextEdit::multiline(&mut ctrl.drafts.orch_objective)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text(if is_zh {
                    "描述需要完成的最终目标..."
                } else {
                    "Describe the end goal for this orchestration run..."
                }),
        );

        if ctrl.drafts.orch_strategy == OrchestrationStrategyInput::Swarm {
            swarm_rows = ui.data_mut(|d| {
                d.get_temp::<Vec<SwarmTaskDraft>>(swarm_drafts_id)
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![SwarmTaskDraft::default()])
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(if is_zh {
                    "Swarm 任务 (DAG)"
                } else {
                    "Swarm Tasks (DAG)"
                })
                .small()
                .strong()
                .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(if is_zh {
                    "每个任务填写唯一 ID 与标题；依赖填前置任务 ID（逗号分隔）。"
                } else {
                    "Each task needs a unique ID and title; deps take prior task IDs (comma-separated)."
                })
                .small()
                .color(TEXT_MUTED),
            );
            let mut remove_idx = None;
            let row_count = swarm_rows.len();
            for (idx, row) in swarm_rows.iter_mut().enumerate() {
                Frame::new()
                    .fill(BG_APP)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut row.local_task_id)
                                    .id(ui.make_persistent_id(("orch_swarm_id", idx)))
                                    .desired_width(96.0)
                                    .hint_text(format!("t{}", idx + 1)),
                            );
                            let title_w = (ui.available_width() - 32.0).max(120.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut row.title)
                                    .id(ui.make_persistent_id(("orch_swarm_title", idx)))
                                    .desired_width(title_w)
                                    .hint_text(if is_zh { "任务标题" } else { "Task title" }),
                            );
                            if row_count > 1 && ui.small_button("×").clicked() {
                                remove_idx = Some(idx);
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut row.deps)
                                    .id(ui.make_persistent_id(("orch_swarm_deps", idx)))
                                    .desired_width(120.0)
                                    .hint_text(if is_zh { "依赖: t1, t2" } else { "deps: t1, t2" }),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut row.write_allowlist)
                                    .id(ui.make_persistent_id(("orch_swarm_allow", idx)))
                                    .desired_width(190.0)
                                    .hint_text(if is_zh {
                                        "写入白名单: src/a.rs"
                                    } else {
                                        "allowlist: src/a.rs"
                                    }),
                            );
                            segmented_control(
                                ui,
                                &mut row.lane,
                                &[
                                    (RiskLane::Fast, i18n::risk_lane_label(loc, RiskLane::Fast)),
                                    (
                                        RiskLane::Standard,
                                        i18n::risk_lane_label(loc, RiskLane::Standard),
                                    ),
                                    (RiskLane::Full, i18n::risk_lane_label(loc, RiskLane::Full)),
                                ],
                            );
                        });
                    });
                ui.add_space(3.0);
            }
            if let Some(idx) = remove_idx {
                swarm_rows.remove(idx);
            }
            if ui
                .small_button(if is_zh { "+ 添加任务" } else { "+ Add task" })
                .clicked()
            {
                swarm_rows.push(SwarmTaskDraft::default());
            }
            ui.data_mut(|d| d.insert_temp(swarm_drafts_id, swarm_rows.clone()));
            ui.add_space(2.0);
        }

        ui.label(RichText::new(i18n::t(loc, "orch.criteria")).small().color(TEXT_MUTED));
        ui.add(
            egui::TextEdit::multiline(&mut ctrl.drafts.orch_criteria_text)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text("clean_git | file:path | ratchet:id | max_diff:200 | bb:key"),
        );

        egui::CollapsingHeader::new(i18n::t(loc, "orch.advanced"))
            .id_salt("orch_new_run_advanced")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(i18n::t(loc, "orch.constraints")).small().color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut ctrl.drafts.orch_constraints)
                            .desired_width(240.0)
                            .hint_text(if is_zh { "逗号分隔" } else { "comma-separated" }),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(i18n::t(loc, "orch.protect_paths")).small().color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut ctrl.drafts.orch_protected_paths)
                            .desired_width(220.0)
                            .hint_text("Cargo.lock, .github/**"),
                    );
                    ui.label(RichText::new(if is_zh { "写入白名单" } else { "Write allowlist" }).small().color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut ctrl.drafts.orch_write_allowlist)
                            .desired_width(180.0),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut ctrl.drafts.orch_allow_test_mod, i18n::t(loc, "orch.allow_test_mod"));
                    ui.checkbox(
                        &mut ctrl.drafts.orch_auto_decompose,
                        if is_zh { "自动拆解里程碑" } else { "Auto-decompose" },
                    );
                    ui.checkbox(
                        &mut ctrl.drafts.orch_require_plan_approval,
                        if is_zh { "计划需人工审批" } else { "Require plan approval" },
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(i18n::t(loc, "orch.explore_candidates")).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_explore_candidates).desired_width(36.0));
                    ui.label(RichText::new(if is_zh { "最大轮次" } else { "Max rounds" }).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_max_rounds).desired_width(42.0));
                    ui.label(RichText::new(if is_zh { "最大代际" } else { "Max gens" }).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_max_generations).desired_width(42.0));
                    ui.label(RichText::new(if is_zh { "最大并发" } else { "Parallel" }).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_max_parallel).desired_width(42.0));
                    ui.label(RichText::new(if is_zh { "审计重试" } else { "Audit tries" }).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_max_audit_attempts).desired_width(42.0));
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(if is_zh { "总 Token 上限" } else { "Token cap" }).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_max_total_tokens).desired_width(90.0));
                    ui.label(RichText::new(if is_zh { "总时长(秒)" } else { "Wall secs" }).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_max_total_wall_clock_secs).desired_width(80.0));
                    ui.label(RichText::new(i18n::t(loc, "orch.merge_policy")).small().color(TEXT_MUTED));
                    segmented_control(
                        ui,
                        &mut ctrl.drafts.orch_merge_policy,
                        &[
                            (MergePolicy::KeepBranch, if is_zh { "保留分支" } else { "Keep Branch" }),
                            (MergePolicy::FastForwardBase, if is_zh { "快进合并" } else { "Fast-Forward" }),
                        ],
                    );
                });
            });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let enabled = active_pid.is_some();
            if ui
                .add_enabled(enabled, accent_button(i18n::t(loc, "orch.start")))
                .clicked()
                && let Some(pid) = active_pid
            {
                let spec_res = if ctrl.drafts.orch_strategy == OrchestrationStrategyInput::Swarm {
                    parse_swarm_task_drafts(&swarm_rows, is_zh).and_then(|tasks| {
                        build_orchestration_start_spec_with_swarm_tasks(
                            pid,
                            &ctrl.drafts,
                            tasks,
                            is_zh,
                        )
                    })
                } else {
                    build_orchestration_start_spec(pid, &ctrl.drafts, is_zh)
                };
                match spec_res {
                    Ok(spec) => {
                        ctrl.start_orchestration(spec);
                        ctrl.drafts.orch_objective.clear();
                        if ctrl.drafts.orch_strategy == OrchestrationStrategyInput::Swarm {
                            ui.data_mut(|d| {
                                d.insert_temp(swarm_drafts_id, vec![SwarmTaskDraft::default()]);
                            });
                        }
                        ctrl.drafts.orch_show_new_run = false;
                        ctrl.push_toast(
                            ToastLevel::Info,
                            if is_zh { "已提交编排启动请求" } else { "Orchestration start requested" },
                        );
                    }
                    Err(msg) => ctrl.push_toast(ToastLevel::Warning, msg),
                }
            }
        });
    });
}

fn render_run_overview_card(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    run: &OrchestrationRunSummary,
    selected: bool,
) {
    let status_col = run_status_color(run.status);
    let audit_state = summary_audit_badge(ctrl.selected_orchestration.as_ref(), &run.id);
    let (audit_lbl, audit_col) = audit_badge_meta(audit_state, is_zh);

    card_frame(selected).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            badge(
                ui,
                i18n::orchestration_strategy_label(loc, run.strategy),
                SKY,
            );
            if run.entry_alias.as_deref() == Some("goal") {
                badge(ui, i18n::t(loc, "orch.goal_badge"), SUCCESS);
            }
            badge(
                ui,
                i18n::orchestration_run_status_label(loc, run.status),
                status_col,
            );
            badge(ui, audit_lbl, audit_col);
            badge(
                ui,
                format!("{} #{}", i18n::t(loc, "orch.generation"), run.current_generation),
                PURPLE,
            );
            badge(
                ui,
                format!("{} #{}", i18n::t(loc, "orch.round"), run.current_round),
                TEXT_SECONDARY,
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format_ts(run.updated_at))
                        .small()
                        .color(TEXT_MUTED),
                );
            });
        });

        ui.add_space(3.0);
        let obj_resp = ui.add(
            egui::Label::new(
                RichText::new(&run.objective)
                    .strong()
                    .size(14.0)
                    .color(TEXT_PRIMARY),
            )
            .sense(egui::Sense::click()),
        );
        if obj_resp.clicked() {
            ctrl.select_orchestration(run.id.clone());
        }

        // Milestone progress bar
        let total = run.milestones_total.max(1);
        let frac = (run.milestones_completed as f32 / total as f32).clamp(0.0, 1.0);
        ui.add(
            ProgressBar::new(frac)
                .desired_height(8.0)
                .text(format!(
                    "{}/{} {}",
                    run.milestones_completed,
                    run.milestones_total,
                    i18n::t(loc, "orch.tab.milestones")
                )),
        );

        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .small_button(if is_zh { "详情" } else { "Details" })
                .clicked()
            {
                ctrl.select_orchestration(run.id.clone());
            }
            if !run.status.is_terminal() {
                if matches!(
                    run.status,
                    OrchestrationRunStatus::Paused
                        | OrchestrationRunStatus::Escalated
                        | OrchestrationRunStatus::StoppedByLimit
                ) {
                    if ui
                        .small_button(i18n::t(loc, "orch.resume"))
                        .clicked()
                    {
                        ctrl.resume_orchestration(run.id.clone(), None, vec![], None, None);
                    }
                } else if ui.small_button(i18n::t(loc, "orch.pause")).clicked() {
                    ctrl.pause_orchestration(run.id.clone(), None);
                }
                if ui.small_button(i18n::t(loc, "orch.rotate")).clicked() {
                    ctrl.rotate_orchestration(run.id.clone(), Some("manual_gui".into()));
                }
                if confirm_danger_action_button(
                    ui,
                    &mut ctrl.confirm_delete_key,
                    &format!("cancel_orch_{}", run.id),
                    i18n::t(loc, "orch.cancel"),
                    if is_zh { "确认取消" } else { "Confirm Cancel" },
                    true,
                    loc,
                ) {
                    ctrl.cancel_orchestration(run.id.clone());
                }
            }
            ui.label(
                RichText::new(format!(
                    "in={} / out={} tok",
                    run.total_input_tokens, run.total_output_tokens
                ))
                .small()
                .color(TEXT_DIM),
            );
        });
    });
}

fn render_run_detail_drawer(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    detail: &OrchestrationRunDetail,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(&detail.summary.objective)
                .strong()
                .size(15.0)
                .color(TEXT_PRIMARY),
        );
        badge(
            ui,
            i18n::orchestration_run_status_label(loc, detail.summary.status),
            run_status_color(detail.summary.status),
        );
    });
    ui.add_space(4.0);

    segmented_control(
        ui,
        &mut ctrl.runs_detail_tab,
        &[
            (0u8, i18n::t(loc, "orch.tab.overview")),
            (1u8, i18n::t(loc, "orch.tab.milestones")),
            (2u8, i18n::t(loc, "orch.tab.handoffs")),
            (3u8, i18n::t(loc, "orch.tab.bus")),
            (4u8, i18n::t(loc, "orch.tab.workers")),
        ],
    );
    ui.add_space(6.0);

    match ctrl.runs_detail_tab {
        0 => render_detail_overview(ctrl, ui, loc, is_zh, detail),
        1 => render_detail_milestones(ctrl, ui, loc, is_zh, detail),
        2 => render_detail_handoffs(ctrl, ui, loc, is_zh, detail),
        3 => render_detail_bus(ctrl, ui, loc, is_zh, detail),
        _ => render_detail_workers(ctrl, ui, loc, is_zh, detail),
    }
}

fn render_detail_overview(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    detail: &OrchestrationRunDetail,
) {
    let run = &detail.summary;
    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        if let Some(prev) = run.paused_from_status {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(i18n::t(loc, "orch.paused_from")).small().color(TEXT_MUTED));
                badge(ui, i18n::orchestration_run_status_label(loc, prev), WARNING);
                if let Some(reason) = &run.pause_reason {
                    ui.label(RichText::new(pause_reason_text(reason, is_zh)).small().color(TEXT_SECONDARY));
                }
            });
        }
        if let Some(stop) = run.stop_reason {
            ui.label(RichText::new(format!("Stop reason: {stop:?}")).small().color(WARNING));
        }
        if let Some(branch) = &run.branch {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(i18n::t(loc, "orch.branch")).small().color(TEXT_MUTED));
                ui.label(RichText::new(branch).monospace().small().color(SKY));
            });
        }
        if let Some(landing) = &run.landing_status {
            let (lbl, col) = landing_status_label(landing, loc);
            ui.label(RichText::new(lbl).small().color(col));
        }
        if let Some(dir) = &detail.external_artifacts_dir {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(i18n::t(loc, "orch.artifacts_dir")).small().color(TEXT_MUTED));
                ui.label(RichText::new(dir.display().to_string()).monospace().small().color(TEXT_SECONDARY));
            });
        }
        if !detail.constraints.is_empty() {
            ui.label(RichText::new(i18n::t(loc, "orch.constraints")).small().color(TEXT_MUTED));
            for c in &detail.constraints {
                ui.label(RichText::new(format!("• {c}")).small().color(TEXT_SECONDARY));
            }
        }

        // Progressive-disclosure controls
        if !run.status.is_terminal() {
            ui.add_space(6.0);
            ui.separator();
            if matches!(
                run.status,
                OrchestrationRunStatus::Paused
                    | OrchestrationRunStatus::Escalated
                    | OrchestrationRunStatus::StoppedByLimit
            ) {
                ui.label(RichText::new(i18n::t(loc, "orch.resume")).strong().small());
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.orch_steering_note)
                        .desired_width(f32::INFINITY)
                        .hint_text(i18n::t(loc, "orch.steering_note")),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.orch_add_constraint)
                        .desired_width(f32::INFINITY)
                        .hint_text(i18n::t(loc, "orch.add_constraint")),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(i18n::t(loc, "orch.budget_top_up")).small().color(TEXT_MUTED));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_topup_rounds).desired_width(48.0).hint_text("+rnd"));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_topup_generations).desired_width(48.0).hint_text("+gen"));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_topup_audit_attempts).desired_width(48.0).hint_text("+aud"));
                    ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_topup_tokens).desired_width(80.0).hint_text("+tok"));
                });
                if ui.add(accent_button(i18n::t(loc, "orch.resume"))).clicked() {
                    let steering = (!ctrl.drafts.orch_steering_note.trim().is_empty())
                        .then(|| ctrl.drafts.orch_steering_note.trim().to_string());
                    let add_constraints = parse_csv(&ctrl.drafts.orch_add_constraint);
                    let top_up = BudgetTopUp {
                        extra_rounds: ctrl.drafts.orch_topup_rounds.trim().parse().ok(),
                        extra_generations: ctrl.drafts.orch_topup_generations.trim().parse().ok(),
                        extra_audit_attempts: ctrl.drafts.orch_topup_audit_attempts.trim().parse().ok(),
                        extra_wall_clock_secs: None,
                        extra_tokens: ctrl.drafts.orch_topup_tokens.trim().parse().ok(),
                    };
                    let has_top_up = top_up != BudgetTopUp::default();
                    ctrl.resume_orchestration(
                        run.id.clone(),
                        steering,
                        add_constraints,
                        has_top_up.then_some(top_up),
                        None,
                    );
                    ctrl.drafts.orch_steering_note.clear();
                    ctrl.drafts.orch_add_constraint.clear();
                    ctrl.drafts.orch_topup_rounds.clear();
                    ctrl.drafts.orch_topup_generations.clear();
                    ctrl.drafts.orch_topup_audit_attempts.clear();
                    ctrl.drafts.orch_topup_tokens.clear();
                }
            } else {
                ui.horizontal(|ui| {
                    if ui.button(i18n::t(loc, "orch.pause")).clicked() {
                        ctrl.pause_orchestration(run.id.clone(), None);
                    }
                    if ui.button(i18n::t(loc, "orch.rotate")).clicked() {
                        ctrl.rotate_orchestration(run.id.clone(), Some("manual_gui".into()));
                    }
                    if confirm_danger_action_button(
                        ui,
                        &mut ctrl.confirm_delete_key,
                        &format!("detail_cancel_{}", run.id),
                        i18n::t(loc, "orch.cancel"),
                        if is_zh { "确认取消" } else { "Confirm Cancel" },
                        true,
                        loc,
                    ) {
                        ctrl.cancel_orchestration(run.id.clone());
                    }
                });
            }
        }

        ui.add_space(4.0);
        egui::CollapsingHeader::new(if is_zh { "配置摘要" } else { "Policy Summary" })
            .id_salt(format!("orch_policy_{}", run.id))
            .default_open(false)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(format!(
                        "audit_v={} · max_rounds={} · max_gen={} · parallel={} · allow_test_mod={} · merge={:?}",
                        detail.audit_config_version,
                        detail.config.max_rounds,
                        detail.config.max_generations,
                        detail.config.max_parallel_workers,
                        detail.config.allow_test_modification,
                        detail.config.merge_policy,
                    ))
                    .small()
                    .color(TEXT_MUTED),
                );
                if let Some(sha) = &detail.best_verified_commit_sha {
                    ui.label(
                        RichText::new(format!("best_verified={}", short_sha(sha)))
                            .monospace()
                            .small()
                            .color(SUCCESS),
                    );
                }
            });
    });
}

/// Groups active (non-superseded) verdicts that do not belong to any milestone,
/// such as standalone Boost (`__boost__`) or Swarm (`local_task_id`) verdicts.
pub fn standalone_audit_verdict_groups<'a>(
    detail: &'a OrchestrationRunDetail,
) -> Vec<(&'a str, Vec<&'a AuditVerdict>)> {
    let milestone_ids: HashSet<&str> = detail.milestones.iter().map(|m| m.id.as_str()).collect();
    let mut grouped: BTreeMap<&'a str, Vec<&'a AuditVerdict>> = BTreeMap::new();
    for verdict in &detail.audit_verdicts {
        if !verdict.superseded && !milestone_ids.contains(verdict.milestone_scope.as_str()) {
            grouped
                .entry(verdict.milestone_scope.as_str())
                .or_default()
                .push(verdict);
        }
    }
    grouped.into_iter().collect()
}

fn render_adjudication_note_bar(ctrl: &mut GuiController, ui: &mut egui::Ui, is_zh: bool) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if is_zh { "裁决备注" } else { "Adjudication note" })
                .small()
                .color(TEXT_MUTED),
        );
        ui.add(
            egui::TextEdit::singleline(&mut ctrl.drafts.orch_adjudication_note)
                .desired_width(280.0),
        );
    });
    ui.add_space(4.0);
}

fn adjudicate_verdict_finding(
    ctrl: &mut GuiController,
    run_id: &str,
    verdict: &AuditVerdict,
    finding_index: usize,
    adjudication: FindingAdjudication,
) {
    let note = (!ctrl.drafts.orch_adjudication_note.trim().is_empty())
        .then(|| ctrl.drafts.orch_adjudication_note.trim().to_string());
    ctrl.adjudicate_orchestration_finding(
        run_id.to_string(),
        verdict.milestone_scope.clone(),
        verdict.audit_attempt,
        verdict.layer,
        finding_index,
        adjudication,
        note,
    );
}

fn render_verdict_list(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    run_id: &str,
    verdicts: &[&AuditVerdict],
) {
    for verdict in verdicts {
        egui::CollapsingHeader::new(format!(
            "{} #{} · {} ({})",
            i18n::audit_layer_label(loc, verdict.layer),
            verdict.audit_attempt,
            if verdict.approved { "PASS" } else { "BLOCKED" },
            verdict.findings.len()
        ))
        .id_salt(format!("verdict_{}", verdict.id))
        .default_open(!verdict.approved)
        .show(ui, |ui| {
            ui.label(RichText::new(&verdict.summary).small().color(TEXT_SECONDARY));
            for (idx, finding) in verdict.findings.iter().enumerate() {
                let sev_col = match finding.severity {
                    ReviewSeverity::Blocker => DANGER,
                    ReviewSeverity::Nit => TEXT_MUTED,
                };
                ui.horizontal_wrapped(|ui| {
                    badge(ui, format!("{:?}", finding.severity), sev_col);
                    if let Some(file) = &finding.file {
                        let loc_str = match finding.line {
                            Some(l) => format!("{file}:{l}"),
                            None => file.clone(),
                        };
                        ui.label(RichText::new(loc_str).monospace().small().color(SKY));
                    }
                    ui.label(RichText::new(&finding.rationale).small().color(TEXT_PRIMARY));
                    if let Some(adj) = finding.adjudication {
                        badge(ui, format!("{adj:?}"), TEXT_SECONDARY);
                    } else {
                        if ui.small_button(i18n::t(loc, "orch.accept_finding")).clicked() {
                            adjudicate_verdict_finding(
                                ctrl,
                                run_id,
                                verdict,
                                idx,
                                FindingAdjudication::Accept,
                            );
                        }
                        if ui.small_button(i18n::t(loc, "orch.drop_finding")).clicked() {
                            adjudicate_verdict_finding(
                                ctrl,
                                run_id,
                                verdict,
                                idx,
                                FindingAdjudication::Drop,
                            );
                        }
                    }
                });
            }
        });
    }
}

fn render_detail_milestones(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    detail: &OrchestrationRunDetail,
) {
    // Proposed Ratchets awaiting human approval
    if !detail.proposed_ratchets.is_empty() {
        for prat in &detail.proposed_ratchets {
            card_frame(prat.status == ProposedRatchetStatus::PendingApproval).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    badge(ui, i18n::t(loc, "inbox.proposed_ratchet_approval"), WARNING);
                    badge(ui, format!("{:?}", prat.status), TEXT_SECONDARY);
                });
                let cmd = if prat.ratchet.args.is_empty() {
                    prat.ratchet.command.clone()
                } else {
                    format!("{} {}", prat.ratchet.command, prat.ratchet.args.join(" "))
                };
                ui.label(RichText::new(cmd).monospace().small().color(Color32::from_rgb(253, 224, 71)));
                if let Some(sub) = &prat.ratchet.working_subdir {
                    ui.label(RichText::new(format!("cwd: {sub}")).small().color(TEXT_MUTED));
                }
                ui.label(RichText::new(&prat.rationale).small().color(TEXT_SECONDARY));
                if prat.status == ProposedRatchetStatus::PendingApproval {
                    ui.horizontal(|ui| {
                        if ui.add(accent_button(i18n::t(loc, "action.approve"))).clicked() {
                            ctrl.approve_proposed_ratchet(
                                detail.summary.id.clone(),
                                prat.id.clone(),
                                true,
                                None,
                            );
                        }
                        if ui.button(i18n::t(loc, "action.reject")).clicked() {
                            ctrl.approve_proposed_ratchet(
                                detail.summary.id.clone(),
                                prat.id.clone(),
                                false,
                                None,
                            );
                        }
                    });
                }
            });
            ui.add_space(4.0);
        }
    }

    if detail.milestones.is_empty() {
        let standalone_groups = standalone_audit_verdict_groups(detail);
        if standalone_groups.is_empty() {
            card_frame(false).show(ui, |ui| {
                ui.label(
                    RichText::new(if is_zh { "暂无里程碑。" } else { "No milestones yet." })
                        .color(TEXT_MUTED),
                );
            });
            return;
        }
        render_adjudication_note_bar(ctrl, ui, is_zh);
        for (scope, verdicts) in &standalone_groups {
            let has_blocked = verdicts.iter().any(|v| !v.approved);
            card_frame(has_blocked).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    badge(ui, *scope, SKY);
                    let (st_lbl, st_col) = audit_badge_meta(
                        if has_blocked {
                            AuditBadgeState::Blocked
                        } else {
                            AuditBadgeState::Passed
                        },
                        is_zh,
                    );
                    badge(ui, st_lbl, st_col);
                });
                render_verdict_list(ctrl, ui, loc, &detail.summary.id, verdicts);
            });
            ui.add_space(6.0);
        }
        return;
    }

    render_adjudication_note_bar(ctrl, ui, is_zh);

    for ms in &detail.milestones {
        let badges = milestone_audit_badges(ms, &detail.audit_verdicts);
        card_frame(ms.status == MilestoneStatus::BlockedByAudit).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("#{} {}", ms.seq_order, ms.title)).strong().color(TEXT_PRIMARY));
                badge(
                    ui,
                    i18n::milestone_execution_mode_label(loc, ms.execution_mode),
                    SKY,
                );
                badge(
                    ui,
                    i18n::milestone_status_label(loc, ms.status),
                    milestone_status_color(ms.status),
                );
                for (layer, state) in badges {
                    let (st_lbl, st_col) = audit_badge_meta(state, is_zh);
                    badge(ui, format!("{}: {st_lbl}", audit_layer_short(layer)), st_col);
                }
                if let Some(sha) = &ms.checkpoint_commit_sha {
                    badge(ui, short_sha(sha), SUCCESS);
                }
            });
            if !ms.description.is_empty() {
                ui.label(RichText::new(&ms.description).small().color(TEXT_SECONDARY));
            }
            if !ms.deps.is_empty() {
                ui.label(
                    RichText::new(format!("deps: {}", ms.deps.join(", ")))
                        .small()
                        .color(TEXT_MUTED),
                );
            }

            // Active (non-superseded) Audit Findings with Accept / Drop adjudication
            let active_verdicts: Vec<&AuditVerdict> = detail
                .audit_verdicts
                .iter()
                .filter(|v| !v.superseded && v.milestone_scope == ms.id)
                .collect();
            render_verdict_list(ctrl, ui, loc, &detail.summary.id, &active_verdicts);
        });
        ui.add_space(6.0);
    }
}

fn render_detail_handoffs(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    detail: &OrchestrationRunDetail,
) {
    let run_id = &detail.summary.id;
    let handoffs: Vec<GenerationHandoff> = ctrl
        .orchestration_handoffs
        .get(run_id)
        .cloned()
        .unwrap_or_else(|| detail.latest_handoff.clone().into_iter().collect());

    if handoffs.is_empty() {
        card_frame(false).show(ui, |ui| {
            ui.label(
                RichText::new(if is_zh { "暂无交接记录。" } else { "No handoffs recorded yet." })
                    .color(TEXT_MUTED),
            );
        });
        return;
    }

    // Selector buttons
    ui.horizontal_wrapped(|ui| {
        for h in &handoffs {
            let sel = ctrl.selected_handoff_id.as_deref() == Some(h.id.as_str());
            let lbl = format!(
                "{} g{}->g{}",
                i18n::handoff_kind_label(loc, h.handoff_kind),
                h.generation_from,
                h.generation_to
            );
            if ui.selectable_label(sel, lbl).clicked() {
                ctrl.selected_handoff_id = Some(h.id.clone());
            }
        }
    });
    ui.add_space(4.0);

    let active = ctrl
        .selected_handoff_id
        .as_deref()
        .and_then(|id| handoffs.iter().find(|h| h.id == id))
        .or_else(|| handoffs.last())
        .unwrap();

    // Layer A · Deterministic Truth
    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(i18n::t(loc, "orch.handoff.truth_layer")).strong().color(SKY));
            badge(ui, format!("sha256:{}", short_sha(&active.truth_sha256)), SUCCESS);
        });
        ui.label(RichText::new(format!("Goal: {}", active.truth.immutable_goal)).small().color(TEXT_PRIMARY));
        if !active.truth.hard_constraints.is_empty() {
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    i18n::t(loc, "orch.constraints"),
                    active.truth.hard_constraints.join(" · ")
                ))
                .small()
                .color(TEXT_SECONDARY),
            );
        }
        if !active.truth.completed_milestone_ids.is_empty()
            || !active.truth.remaining_milestone_ids.is_empty()
        {
            ui.label(
                RichText::new(format!(
                    "Completed: [{}] · Remaining: [{}]",
                    active.truth.completed_milestone_ids.iter().cloned().collect::<Vec<_>>().join(", "),
                    active.truth.remaining_milestone_ids.iter().cloned().collect::<Vec<_>>().join(", "),
                ))
                .small()
                .color(TEXT_SECONDARY),
            );
        }
        if !active.truth.git_diff_stat.is_empty() {
            ui.label(RichText::new(&active.truth.git_diff_stat).monospace().small().color(TEXT_MUTED));
        }
        for r in &active.truth.ratchet_ledger {
            ui.label(
                RichText::new(format!(
                    "• {} [{}] {}",
                    r.id,
                    if r.passed { "PASS" } else { "FAIL" },
                    r.summary
                ))
                .small()
                .color(if r.passed { SUCCESS } else { DANGER }),
            );
        }
    });

    ui.add_space(6.0);

    // Layer B · Distilled Context
    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let (dist_lbl, dist_col) = match &active.distiller_status {
            DistillerStatus::Succeeded => (i18n::t(loc, "orch.handoff.succeeded"), SUCCESS),
            DistillerStatus::Degraded { .. } => (i18n::t(loc, "orch.handoff.degraded"), WARNING),
            DistillerStatus::Skipped => (i18n::t(loc, "orch.handoff.skipped"), TEXT_MUTED),
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(i18n::t(loc, "orch.handoff.distilled_layer")).strong().color(PURPLE));
            badge(ui, dist_lbl, dist_col);
        });
        if let DistillerStatus::Degraded { reason } = &active.distiller_status {
            ui.label(RichText::new(reason).small().color(WARNING));
        }
        if let Some(d) = &active.distilled {
            for (title, items) in [
                (if is_zh { "关键决策" } else { "Key decisions" }, &d.key_decisions),
                (if is_zh { "已排除死路" } else { "Dead ends" }, &d.dead_ends),
                (if is_zh { "遗留风险" } else { "Open risks" }, &d.open_risks),
            ] {
                if !items.is_empty() {
                    ui.label(RichText::new(title).small().strong().color(TEXT_PRIMARY));
                    for item in items {
                        ui.label(RichText::new(format!("• {item}")).small().color(TEXT_SECONDARY));
                    }
                }
            }
            if let Some(next) = &d.recommended_next_action {
                ui.label(
                    RichText::new(format!(
                        "{}: {next}",
                        if is_zh { "建议下一步" } else { "Next action" }
                    ))
                    .small()
                    .color(SUCCESS),
                );
            }
        }
    });
}

fn render_detail_bus(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    detail: &OrchestrationRunDetail,
) {
    let run_id = detail.summary.id.clone();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(i18n::t(loc, "orch.bus.channel")).small().color(TEXT_MUTED));
        ui.add(
            egui::TextEdit::singleline(&mut ctrl.drafts.orch_bus_channel_filter)
                .desired_width(140.0)
                .hint_text(if is_zh { "全部" } else { "all" }),
        );
        if ui.small_button(if is_zh { "刷新" } else { "Refresh" }).clicked() {
            let ch = (!ctrl.drafts.orch_bus_channel_filter.trim().is_empty())
                .then(|| ctrl.drafts.orch_bus_channel_filter.trim().to_string());
            ctrl.read_swarm_bus(run_id.clone(), ch, None, Some(200), None);
        }
    });
    ui.add_space(4.0);

    let filter = ctrl.drafts.orch_bus_channel_filter.trim().to_string();
    let messages: Vec<_> = ctrl
        .orchestration_bus
        .get(&run_id)
        .map(|list| {
            list.iter()
                .filter(|m| filter.is_empty() || m.channel == filter)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    if messages.is_empty() {
        ui.label(RichText::new(i18n::t(loc, "orch.bus.empty")).color(TEXT_MUTED));
    } else {
        for msg in &messages {
            let is_stall = matches!(msg.kind, SwarmBusKind::StallAlert | SwarmBusKind::Escalation);
            card_frame(is_stall).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    badge(ui, format!("#{}", msg.seq), TEXT_MUTED);
                    badge(
                        ui,
                        if is_stall && msg.kind == SwarmBusKind::StallAlert {
                            i18n::t(loc, "orch.bus.stall_alert")
                        } else {
                            i18n::swarm_bus_kind_label(loc, msg.kind)
                        },
                        bus_kind_color(msg.kind),
                    );
                    badge(ui, &msg.channel, SKY);
                    ui.label(RichText::new(&msg.sender_id).small().strong().color(TEXT_PRIMARY));
                    if let Some(reply) = msg.reply_to_seq {
                        ui.label(RichText::new(format!("↩ #{reply}")).small().color(TEXT_MUTED));
                    }
                    if msg.requires_ack {
                        let ack_lbl = if msg.acked_by.is_empty() {
                            if is_zh { "待确认" } else { "Needs ack" }
                        } else {
                            if is_zh { "已确认" } else { "Acked" }
                        };
                        badge(ui, ack_lbl, if msg.acked_by.is_empty() { WARNING } else { SUCCESS });
                        if ui.small_button(i18n::t(loc, "orch.bus.ack")).clicked() {
                            ctrl.ack_swarm_bus(run_id.clone(), msg.seq);
                        }
                    }
                });
                ui.label(RichText::new(&msg.content).small().color(TEXT_PRIMARY));
                if !msg.mentions.is_empty() {
                    ui.label(
                        RichText::new(format!("@{}", msg.mentions.join(" @")))
                            .small()
                            .color(ACCENT),
                    );
                }
            });
            ui.add_space(4.0);
        }
    }

    // Human post box
    ui.add_space(6.0);
    Frame::new()
        .fill(BG_APP)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_bus_post_channel).desired_width(90.0).hint_text("general"));
                segmented_control(
                    ui,
                    &mut ctrl.drafts.orch_bus_post_kind,
                    &[
                        (SwarmBusKind::Progress, i18n::swarm_bus_kind_label(loc, SwarmBusKind::Progress)),
                        (SwarmBusKind::Assign, i18n::swarm_bus_kind_label(loc, SwarmBusKind::Assign)),
                        (SwarmBusKind::Challenge, i18n::swarm_bus_kind_label(loc, SwarmBusKind::Challenge)),
                        (SwarmBusKind::Handover, i18n::swarm_bus_kind_label(loc, SwarmBusKind::Handover)),
                    ],
                );
                ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_bus_post_mentions).desired_width(120.0).hint_text("@mentions csv"));
                ui.add(egui::TextEdit::singleline(&mut ctrl.drafts.orch_bus_reply_to).desired_width(56.0).hint_text("#reply"));
            });
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.orch_bus_post_content)
                        .desired_width(ui.available_width() - 80.0)
                        .hint_text(if is_zh { "发送到协作总线..." } else { "Post to Swarm Bus..." }),
                );
                if ui.add(accent_button(i18n::t(loc, "orch.bus.post"))).clicked()
                    && !ctrl.drafts.orch_bus_post_content.trim().is_empty()
                {
                    let ch = (!ctrl.drafts.orch_bus_post_channel.trim().is_empty())
                        .then(|| ctrl.drafts.orch_bus_post_channel.trim().to_string());
                    let reply_to = ctrl.drafts.orch_bus_reply_to.trim().parse::<u64>().ok();
                    ctrl.post_swarm_bus(
                        run_id.clone(),
                        ch,
                        ctrl.drafts.orch_bus_post_kind,
                        ctrl.drafts.orch_bus_post_content.trim().to_string(),
                        parse_csv(&ctrl.drafts.orch_bus_post_mentions),
                        reply_to,
                        None,
                    );
                    ctrl.drafts.orch_bus_post_content.clear();
                    ctrl.drafts.orch_bus_reply_to.clear();
                }
            });
        });
}

fn render_detail_workers(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    loc: Locale,
    is_zh: bool,
    detail: &OrchestrationRunDetail,
) {
    let run_id = &detail.summary.id;
    let mut workers = detail.worker_runs.clone();
    if let Some(extra) = ctrl.orchestration_worker_runs.get(run_id) {
        for wr in extra {
            if let Some(existing) = workers.iter_mut().find(|w| w.id == wr.id) {
                *existing = wr.clone();
            } else {
                workers.push(wr.clone());
            }
        }
    }

    if ui.small_button(if is_zh { "刷新 Worker" } else { "Refresh Workers" }).clicked() {
        ctrl.list_orchestration_worker_runs(run_id.clone());
    }
    ui.add_space(4.0);

    if workers.is_empty() {
        ui.label(
            RichText::new(if is_zh { "暂无关联 Worker 执行记录。" } else { "No orchestration worker runs yet." })
                .color(TEXT_MUTED),
        );
        return;
    }

    for wr in workers {
        card_frame(false).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                badge(ui, i18n::worker_run_role_label(loc, wr.role), SKY);
                badge(ui, engine_short(wr.engine), TEXT_SECONDARY);
                badge(
                    ui,
                    i18n::worker_run_status_label(loc, wr.status),
                    match wr.status {
                        WorkerRunStatus::Succeeded => SUCCESS,
                        WorkerRunStatus::Failed
                        | WorkerRunStatus::TimedOut
                        | WorkerRunStatus::Cancelled => DANGER,
                        _ => SKY,
                    },
                );
                if let Some(g) = wr.generation {
                    badge(ui, format!("{} #{g}", i18n::t(loc, "orch.generation")), PURPLE);
                }
                if let Some(ms) = &wr.milestone_id {
                    badge(ui, ms, TEXT_MUTED);
                }
                if ui.small_button(i18n::t(loc, "tasks.view_terminal")).clicked() {
                    ctrl.attach_worker_terminal(wr.id.clone(), 100, 24);
                }
                if matches!(wr.status, WorkerRunStatus::Queued | WorkerRunStatus::Running)
                    && ui.small_button(i18n::t(loc, "action.cancel")).clicked()
                {
                    ctrl.cancel_worker_run(wr.id.clone());
                }
            });
        });
        ui.add_space(4.0);
    }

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use swarmoo_core::{
        AuditSnapshotRef, IpcRequest, MilestoneExecutionMode, OrchestrationStrategy, ReviewFinding,
    };

    fn sample_detail(
        milestones: Vec<MilestoneRecord>,
        audit_verdicts: Vec<AuditVerdict>,
    ) -> OrchestrationRunDetail {
        OrchestrationRunDetail {
            summary: OrchestrationRunSummary {
                id: "orch-1".into(),
                project_id: "proj-1".into(),
                strategy: OrchestrationStrategy::Boost,
                entry_alias: None,
                objective: "Test standalone verdicts".into(),
                status: OrchestrationRunStatus::Auditing,
                paused_from_status: None,
                pause_reason: None,
                stop_reason: None,
                branch: None,
                landing_status: None,
                current_round: 1,
                current_generation: 1,
                milestones_completed: 0,
                milestones_total: milestones.len() as u32,
                total_input_tokens: 0,
                total_output_tokens: 0,
                created_at: 1,
                updated_at: 1,
                finished_at: None,
            },
            constraints: vec![],
            paused_cursor_json: None,
            audit_config_version: 1,
            config: OrchestrationConfig::default(),
            base_commit_sha: None,
            best_verified_commit_sha: None,
            consecutive_plateau_rounds: 0,
            last_diff_digest: None,
            external_artifacts_dir: None,
            milestones,
            generations: vec![],
            latest_handoff: None,
            audit_verdicts,
            proposed_ratchets: vec![],
            worker_runs: vec![],
        }
    }

    fn sample_verdict(
        id: &str,
        scope: &str,
        attempt: u32,
        layer: AuditLayer,
        approved: bool,
        superseded: bool,
    ) -> AuditVerdict {
        AuditVerdict {
            id: id.into(),
            run_id: "orch-1".into(),
            milestone_scope: scope.into(),
            audit_attempt: attempt,
            layer,
            snapshot: AuditSnapshotRef {
                audited_diff_digest: "deadbeef".into(),
                audited_base_commit_sha: None,
                audit_config_version: 1,
            },
            superseded,
            auditor_run_id: None,
            auditor_engine: None,
            approved,
            winner_candidate: None,
            summary: format!("summary-{id}"),
            findings: if approved {
                vec![]
            } else {
                vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(12),
                    rationale: "fix edge case".into(),
                    adjudication: None,
                    adjudication_note: None,
                }]
            },
            evidence_json: serde_json::json!({}),
            created_at: attempt as i64,
        }
    }

    #[test]
    fn swarm_task_drafts_build_non_empty_swarm_start_spec_and_reject_invalid() {
        let mut drafts = FormDrafts::default();
        drafts.orch_strategy = OrchestrationStrategyInput::Swarm;
        drafts.orch_objective = "Parallelize module cleanup".into();

        // Empty task list is rejected for Swarm.
        assert!(build_orchestration_start_spec("proj-1", &drafts, false).is_err());
        assert!(parse_swarm_task_drafts(&[SwarmTaskDraft::default()], false).is_err());

        // Validation catches missing ID, duplicate ID, and missing title.
        let missing_id = vec![SwarmTaskDraft {
            title: "Task".into(),
            ..SwarmTaskDraft::default()
        }];
        assert!(parse_swarm_task_drafts(&missing_id, false).is_err());

        let dup_ids = vec![
            SwarmTaskDraft {
                local_task_id: "t1".into(),
                title: "First".into(),
                ..SwarmTaskDraft::default()
            },
            SwarmTaskDraft {
                local_task_id: "t1".into(),
                title: "Second".into(),
                ..SwarmTaskDraft::default()
            },
        ];
        assert!(parse_swarm_task_drafts(&dup_ids, false).is_err());

        let missing_title = vec![SwarmTaskDraft {
            local_task_id: "t1".into(),
            ..SwarmTaskDraft::default()
        }];
        assert!(parse_swarm_task_drafts(&missing_title, false).is_err());

        // Valid DAG skips blank rows and populates SwarmTaskSpec entries faithfully.
        let rows = vec![
            SwarmTaskDraft::default(),
            SwarmTaskDraft {
                local_task_id: " t1 ".into(),
                title: " Refactor parser ".into(),
                deps: String::new(),
                write_allowlist: "src/a.rs, src/a_test.rs".into(),
                lane: RiskLane::Fast,
            },
            SwarmTaskDraft {
                local_task_id: "t2".into(),
                title: "Wire CLI".into(),
                deps: "t1".into(),
                write_allowlist: "src/b.rs".into(),
                lane: RiskLane::Full,
            },
        ];
        let tasks = parse_swarm_task_drafts(&rows, false).expect("valid swarm rows");
        let spec = build_orchestration_start_spec_with_swarm_tasks(
            "proj-1",
            &drafts,
            tasks.clone(),
            false,
        )
        .expect("valid swarm spec");
        assert_eq!(spec.strategy, OrchestrationStrategyInput::Swarm);
        assert_eq!(spec.swarm_tasks.len(), 2);
        assert_eq!(spec.swarm_tasks[0].local_task_id, "t1");
        assert_eq!(spec.swarm_tasks[0].title, "Refactor parser");
        assert!(spec.swarm_tasks[0].deps.is_empty());
        assert_eq!(
            spec.swarm_tasks[0].write_allowlist,
            vec!["src/a.rs", "src/a_test.rs"]
        );
        assert_eq!(spec.swarm_tasks[0].lane, RiskLane::Fast);
        assert_eq!(spec.swarm_tasks[1].local_task_id, "t2");
        assert_eq!(spec.swarm_tasks[1].deps, vec!["t1"]);
        assert_eq!(spec.swarm_tasks[1].write_allowlist, vec!["src/b.rs"]);
        assert_eq!(spec.swarm_tasks[1].lane, RiskLane::Full);

        // Non-Swarm strategies ignore leftover Swarm rows.
        drafts.orch_strategy = OrchestrationStrategyInput::Boost;
        let boost_spec = build_orchestration_start_spec_with_swarm_tasks(
            "proj-1", &drafts, tasks, false,
        )
        .expect("valid boost spec");
        assert!(boost_spec.swarm_tasks.is_empty());
    }

    #[test]
    fn standalone_audit_verdicts_group_boost_and_swarm_and_enqueue_adjudication() {
        let v_boost_old =
            sample_verdict("v0", "__boost__", 1, AuditLayer::AdversarialAudit, false, true);
        let v_boost =
            sample_verdict("v1", "__boost__", 2, AuditLayer::AdversarialAudit, false, false);
        let v_t1 = sample_verdict("v2", "t1", 1, AuditLayer::SpecConformance, true, false);
        let v_t2 = sample_verdict("v3", "t2", 1, AuditLayer::SpecConformance, false, false);

        let detail = sample_detail(vec![], vec![v_boost_old, v_boost.clone(), v_t1, v_t2.clone()]);
        let groups = standalone_audit_verdict_groups(&detail);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].0, "__boost__");
        assert_eq!(groups[0].1.len(), 1);
        assert_eq!(groups[0].1[0].id, "v1");
        assert_eq!(groups[1].0, "t1");
        assert_eq!(groups[1].1[0].id, "v2");
        assert_eq!(groups[2].0, "t2");
        assert_eq!(groups[2].1[0].id, "v3");

        // Adjudication queues exact IPC payloads for standalone Boost & Swarm scopes.
        let mut ctrl = GuiController::new();
        ctrl.drafts.orch_adjudication_note = "  waived for hotfix  ".into();
        adjudicate_verdict_finding(
            &mut ctrl,
            &detail.summary.id,
            &v_boost,
            0,
            FindingAdjudication::Drop,
        );
        adjudicate_verdict_finding(
            &mut ctrl,
            &detail.summary.id,
            &v_t2,
            0,
            FindingAdjudication::Accept,
        );
        let reqs = ctrl.drain_requests();
        assert_eq!(reqs.len(), 2);
        assert!(matches!(
            &reqs[0],
            IpcRequest::OrchestrationAdjudicateFinding {
                run_id,
                milestone_scope,
                audit_attempt: 2,
                layer: AuditLayer::AdversarialAudit,
                finding_index: 0,
                adjudication: FindingAdjudication::Drop,
                note,
            } if run_id == "orch-1" && milestone_scope == "__boost__" && note.as_deref() == Some("waived for hotfix")
        ));
        assert!(matches!(
            &reqs[1],
            IpcRequest::OrchestrationAdjudicateFinding {
                run_id,
                milestone_scope,
                audit_attempt: 1,
                layer: AuditLayer::SpecConformance,
                finding_index: 0,
                adjudication: FindingAdjudication::Accept,
                note,
            } if run_id == "orch-1" && milestone_scope == "t2" && note.as_deref() == Some("waived for hotfix")
        ));

        // Milestone-matching verdicts are excluded from standalone groups.
        let ms = MilestoneRecord {
            run_id: "orch-1".into(),
            id: "ms-1".into(),
            seq_order: 1,
            title: "M1".into(),
            description: String::new(),
            deps: vec![],
            execution_mode: MilestoneExecutionMode::SingleWorker,
            scope: "repo-root".into(),
            write_allowlist: vec![],
            protected_paths: vec![],
            allow_test_modification: false,
            required_audit_layers: vec![AuditLayer::SpecConformance],
            criteria: vec![],
            ratchet_ids: vec![],
            status: MilestoneStatus::Auditing,
            audit_attempts: 1,
            audit_base_commit_sha: None,
            checkpoint_commit_sha: None,
            worktree_path: None,
            updated_at: 1,
        };
        let v_ms = sample_verdict("v4", "ms-1", 1, AuditLayer::SpecConformance, false, false);
        assert!(standalone_audit_verdict_groups(&sample_detail(vec![ms], vec![v_ms])).is_empty());
        assert!(
            standalone_audit_verdict_groups(&sample_detail(
                vec![],
                vec![sample_verdict(
                    "v5",
                    "__boost__",
                    1,
                    AuditLayer::AdversarialAudit,
                    false,
                    true,
                )],
            ))
            .is_empty()
        );
    }
}
