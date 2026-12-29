use std::path::PathBuf;

use eframe::egui::{self, Color32, CornerRadius, Frame, Key, Margin, RichText, Stroke};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, CapabilityBinding, CapabilityKind, EngineKind,
    InboxCategory, InboxStatus, IpcRequest, Locale, RiskLane, SkillActivationMode,
    SkillBindingEntry, TaskExecutionMode, TaskSpec, VersionPin, i18n,
};

use crate::controller::{CapabilitiesSubTab, FocusTarget, GuiController, NavTab, SettingsSubTab};
use crate::theme::{
    ACCENT, ACCENT_FILL, BG_ELEVATED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE, DANGER, SKY,
    SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, engine_short,
};

#[derive(Debug, Clone)]
pub enum PaletteCommand {
    Navigate(NavTab),
    OpenCapabilities,
    OpenBlackboard,
    OpenRuns,
    SelectProject(String),
    FocusBot(String),
    SelectTask(String),
    OpenCapability {
        kind: CapabilityKind,
        id: String,
        layer: AssetLayer,
    },
    OpenInboxItem {
        item_id: String,
        project_id: Option<String>,
    },
    CreateTaskQuick {
        title: String,
    },
    ImportSkillQuick {
        dir: PathBuf,
    },
    BindSkillQuick {
        skill_id: String,
    },
    PostChatQuick {
        content: String,
    },
    ApproveTopInbox {
        item_id: Option<String>,
    },
    QuickNewTask,
    QuickNewProject,
    QuickSpawnBot(EngineKind),
    ToggleScene,
    ToggleSidebar,
    UndoLastInbox,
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
    pub search_keywords: String,
    pub command: PaletteCommand,
}

fn entry(
    category: impl Into<String>,
    label: impl Into<String>,
    hint: impl Into<String>,
    search_keywords: impl Into<String>,
    command: PaletteCommand,
) -> PaletteEntry {
    PaletteEntry {
        category: category.into(),
        label: label.into(),
        hint: hint.into(),
        search_keywords: search_keywords.into(),
        command,
    }
}

fn inbox_label(ctrl: &GuiController, item: &swarmoo_core::InboxItem) -> (String, Option<String>) {
    let parsed = crate::inbox_view::parse_inbox_card_localized(
        ctrl.locale,
        item,
        &ctrl.snapshot.projects,
        &ctrl.snapshot.bots,
        &ctrl.snapshot.tasks,
    );
    let task_title = parsed.task_ref.map(|(_, title)| title);
    let label = match (&parsed.headline, &task_title) {
        (h, Some(t)) if !h.contains(t.as_str()) => format!("{h} · {t}"),
        (h, _) => h.clone(),
    };
    (label.chars().take(80).collect(), task_title)
}

fn inbox_cat_keywords(cat: InboxCategory) -> (&'static str, &'static str) {
    match cat {
        InboxCategory::Decision => ("Decision", "决策 decision 选项"),
        InboxCategory::Approval => ("Approval", "审批 approval approve"),
        InboxCategory::Blocker => ("Blocker", "阻塞 blocker error 故障"),
        InboxCategory::Deliverable => ("Deliverable", "交付 deliverable"),
        InboxCategory::Request => ("Request", "请求 request"),
        InboxCategory::Error => ("Error", "错误 error"),
        InboxCategory::Wake => ("Wake", "唤醒 wake"),
    }
}

fn cap_kind_meta(kind: CapabilityKind, is_zh: bool) -> (&'static str, &'static str, CapabilitiesSubTab) {
    match kind {
        CapabilityKind::Skill => (
            if is_zh { "技能" } else { "Skill" },
            "skill 技能 capability 能力",
            CapabilitiesSubTab::Skills,
        ),
        CapabilityKind::Prompt => (
            if is_zh { "提示词" } else { "Prompt" },
            "prompt 提示词 role 角色 capability 能力",
            CapabilitiesSubTab::Prompts,
        ),
        CapabilityKind::Scenario => (
            if is_zh { "场景" } else { "Scenario" },
            "scenario 场景 lane 风险通道 capability 能力",
            CapabilitiesSubTab::Scenarios,
        ),
    }
}

pub fn build_palette_entries(ctrl: &GuiController) -> Vec<PaletteEntry> {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let mut items = Vec::new();
    let active_pid = ctrl.active_project().map(|p| p.id.as_str());

    // Quick actions first when query is empty so power users see immediate creation shortcuts
    let act_cat = if is_zh { "操作" } else { "Action" };
    if ctrl.active_project().is_some() {
        items.push(entry(
            act_cat,
            i18n::t(loc, "tasks.new_task"),
            "⌘ N",
            "new task create add quick 新建 创建 任务",
            PaletteCommand::QuickNewTask,
        ));
    }

    // Navigation (bilingual EN + ZH keywords regardless of active locale)
    let nav_cat = if is_zh { "导航" } else { "Navigate" };
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.kanban"),
        "⌘ 1",
        "tasks task kanban board go navigate 任务 看板 导航",
        PaletteCommand::Navigate(NavTab::Kanban),
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.bots"),
        "⌘ 2",
        "bots bot terminal pty agent 机器人 终端",
        PaletteCommand::Navigate(NavTab::Bots),
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.chat"),
        "⌘ 3",
        "chat message thread mention 对话 消息 聊天",
        PaletteCommand::Navigate(NavTab::Chat),
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.inbox"),
        "⌘ 4",
        "inbox attention triage approve decision blocker 收件箱 待办 审批",
        PaletteCommand::Navigate(NavTab::Inbox),
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.capabilities"),
        "⌘ 5",
        "capabilities skills prompts scenarios library 能力 能力库 技能 提示词 场景",
        PaletteCommand::OpenCapabilities,
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.settings"),
        "⌘ ,",
        "settings config preferences quota remote 设置 配置 配额 远程",
        PaletteCommand::Navigate(NavTab::Settings),
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "kanban.blackboard"),
        "",
        "blackboard memory bb search spec 黑板 记忆 搜索",
        PaletteCommand::OpenBlackboard,
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "kanban.runs"),
        "",
        "orchestration runs boost swarm teamwork goal 编排 运行 冲刺 蜂群 协作 目标",
        PaletteCommand::OpenRuns,
    ));
    items.push(entry(
        nav_cat,
        i18n::t(loc, "nav.projects"),
        "",
        "projects repos workspace 项目 仓库 工作区",
        PaletteCommand::Navigate(NavTab::Projects),
    ));

    // Remaining quick actions
    if ctrl.active_project().is_some() {
        for (eng, name) in [
            (EngineKind::ClaudeCode, "Claude Code"),
            (EngineKind::Codex, "Codex"),
            (EngineKind::Agy, "AGY"),
        ] {
            items.push(entry(
                act_cat,
                if is_zh {
                    format!("启动 {name} 机器人")
                } else {
                    format!("Launch {name} Bot")
                },
                "",
                format!("launch spawn bot {name} {} 启动 机器人", engine_short(eng)),
                PaletteCommand::QuickSpawnBot(eng),
            ));
        }
        items.push(entry(
            act_cat,
            i18n::t(loc, "cap.preview_ctx"),
            "",
            "preview effective context hot memory tokens 预览 上下文 记忆",
            PaletteCommand::PreviewContext,
        ));
    }
    items.push(entry(
        act_cat,
        i18n::t(loc, "projects.new"),
        "",
        "new project add repo import 新建 项目 仓库",
        PaletteCommand::QuickNewProject,
    ));
    items.push(entry(
        act_cat,
        if ctrl.show_scene {
            i18n::t(loc, "bots.scene_hide")
        } else {
            i18n::t(loc, "bots.scene_show")
        },
        "",
        "scene map toggle jrpg 场景 地图 切换",
        PaletteCommand::ToggleScene,
    ));
    items.push(entry(
        act_cat,
        if ctrl.sidebar_collapsed {
            i18n::t(loc, "sidebar.expand")
        } else {
            i18n::t(loc, "sidebar.collapse")
        },
        "⌘B",
        "sidebar collapse expand rail toggle 侧边栏 收起 展开 折叠",
        PaletteCommand::ToggleSidebar,
    ));
    if ctrl.last_resolved_inbox_id.is_some() {
        items.push(entry(
            act_cat,
            if is_zh {
                "撤销上一条收件箱处理"
            } else {
                "Undo Last Inbox Action"
            },
            "u",
            "undo reopen revert inbox 撤销 恢复 收件箱",
            PaletteCommand::UndoLastInbox,
        ));
    }
    items.push(entry(
        act_cat,
        if is_zh {
            "切换语言 (EN / 中文)"
        } else {
            "Switch Language (EN / 中文)"
        },
        "",
        "language lang locale english chinese zh en 切换 语言 中文 英文",
        PaletteCommand::ToggleLocale,
    ));
    items.push(entry(
        act_cat,
        i18n::t(loc, "status.refresh"),
        "⌘R",
        "refresh reload sync 刷新 同步",
        PaletteCommand::Refresh,
    ));
    items.push(entry(
        act_cat,
        i18n::t(loc, "shortcuts.title"),
        "⌘/",
        "shortcuts keyboard help 快捷键 帮助",
        PaletteCommand::OpenShortcuts,
    ));
    items.push(entry(
        act_cat,
        i18n::t(loc, "status.quit"),
        "",
        "quit exit stop daemon 退出 停止",
        PaletteCommand::RequestQuit,
    ));

    // Pending User Inbox items (cross-project)
    for item in ctrl
        .snapshot
        .user_inbox
        .iter()
        .filter(|i| i.status == InboxStatus::Pending)
    {
        let (cat_en, cat_kw) = inbox_cat_keywords(item.category);
        let cat_lbl = if is_zh {
            format!("待办·{}", match item.category {
                InboxCategory::Decision => "决策",
                InboxCategory::Approval => "审批",
                InboxCategory::Blocker => "阻塞",
                InboxCategory::Deliverable => "交付",
                InboxCategory::Request => "请求",
                InboxCategory::Error => "错误",
                InboxCategory::Wake => "唤醒",
            })
        } else {
            format!("Inbox·{cat_en}")
        };
        let proj_name = item
            .project_id
            .as_deref()
            .and_then(|pid| ctrl.snapshot.projects.iter().find(|p| p.id == pid))
            .map(|p| p.name.as_str())
            .unwrap_or("");
        let (title, task_title) = inbox_label(ctrl, item);
        let task_kw = if task_title.is_some() {
            "task 任务"
        } else {
            ""
        };
        let hint = if !proj_name.is_empty() && item.project_id.as_deref() != active_pid {
            proj_name.to_string()
        } else {
            cat_en.to_string()
        };
        items.push(entry(
            cat_lbl,
            &title,
            hint,
            format!("inbox triage pending approve {cat_kw} {task_kw} {} {proj_name} {title}", item.id),
            PaletteCommand::OpenInboxItem {
                item_id: item.id.clone(),
                project_id: item.project_id.clone(),
            },
        ));
    }

    // Projects
    let proj_cat = if is_zh { "项目" } else { "Project" };
    for p in &ctrl.snapshot.projects {
        let repo = p.primary_repo_path.display().to_string();
        items.push(entry(
            proj_cat,
            &p.name,
            &repo,
            format!("project repo workspace 项目 仓库 {} {} {repo}", p.id, p.name),
            PaletteCommand::SelectProject(p.id.clone()),
        ));
    }

    // Capabilities (Skills, Prompts, Scenarios)
    for cap in &ctrl.capabilities {
        let (kind_lbl, kind_kw, _) = cap_kind_meta(cap.kind, is_zh);
        let hint = if cap.display_name.is_empty() || cap.display_name == cap.id {
            format!("{:?}", cap.layer)
        } else {
            cap.id.clone()
        };
        let label = if cap.display_name.is_empty() {
            cap.id.clone()
        } else {
            cap.display_name.clone()
        };
        items.push(entry(
            kind_lbl,
            &label,
            hint,
            format!(
                "{kind_kw} {} {} {} {:?}",
                cap.id, cap.display_name, cap.description, cap.layer
            ),
            PaletteCommand::OpenCapability {
                kind: cap.kind,
                id: cap.id.clone(),
                layer: cap.layer,
            },
        ));
    }

    // Cross-project Bots
    let bot_cat = if is_zh { "机器人" } else { "Bot" };
    for b in &ctrl.snapshot.bots {
        let proj_name = ctrl
            .snapshot
            .projects
            .iter()
            .find(|p| p.id == b.project_id)
            .map(|p| p.name.as_str())
            .unwrap_or(b.project_id.as_str());
        let state_en = i18n::bot_state_label(Locale::En, b.state);
        let state_zh = i18n::bot_state_label(Locale::Zh, b.state);
        let hint = if active_pid != Some(b.project_id.as_str()) {
            format!("{proj_name} · {}", i18n::bot_state_label(loc, b.state))
        } else {
            i18n::bot_state_label(loc, b.state).into()
        };
        items.push(entry(
            bot_cat,
            &b.nickname,
            hint,
            format!(
                "bot agent 机器人 {} {} {} {state_en} {state_zh} {proj_name}",
                b.id,
                b.nickname,
                engine_short(b.engine)
            ),
            PaletteCommand::FocusBot(b.id.clone()),
        ));
    }

    // Cross-project Tasks
    let task_cat = if is_zh { "任务" } else { "Task" };
    for t in &ctrl.snapshot.tasks {
        let proj_name = ctrl
            .snapshot
            .projects
            .iter()
            .find(|p| p.id == t.project_id)
            .map(|p| p.name.as_str())
            .unwrap_or(t.project_id.as_str());
        let st_en = i18n::task_status_label(Locale::En, t.status);
        let st_zh = i18n::task_status_label(Locale::Zh, t.status);
        let hint = if active_pid != Some(t.project_id.as_str()) {
            format!("{proj_name} · {}", i18n::task_status_label(loc, t.status))
        } else {
            i18n::task_status_label(loc, t.status).into()
        };
        items.push(entry(
            task_cat,
            &t.title,
            hint,
            format!(
                "task 任务 kanban 看板 {} {} {st_en} {st_zh} {:?} {proj_name}",
                t.id, t.title, t.lane
            ),
            PaletteCommand::SelectTask(t.id.clone()),
        ));
    }

    items
}

/// Parses direct verb-noun omnibox commands (`task:`, `import:`, `bind:`, `chat:`, `approve`)
/// for 1-`Enter` execution without navigating away first.
pub fn parse_omnibox_action(ctrl: &GuiController, query: &str) -> Option<PaletteEntry> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let is_zh = ctrl.locale == Locale::Zh;
    let act_cat = if is_zh { "快捷执行" } else { "Run" };
    let lower = trimmed.to_lowercase();

    for prefix in ["task:", "任务:", "任务："] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let title = rest.trim();
            if !title.is_empty() && ctrl.active_project().is_some() {
                return Some(entry(
                    act_cat,
                    if is_zh {
                        format!("新建任务：{title}")
                    } else {
                        format!("Create Task: {title}")
                    },
                    "↵",
                    "task create 任务 新建",
                    PaletteCommand::CreateTaskQuick {
                        title: title.to_string(),
                    },
                ));
            }
        }
    }

    for prefix in ["import:", "导入:", "导入："] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let dir = rest.trim();
            if !dir.is_empty() {
                return Some(entry(
                    act_cat,
                    if is_zh {
                        format!("导入技能目录：{dir}")
                    } else {
                        format!("Import Skill: {dir}")
                    },
                    "↵",
                    "import skill 导入 技能",
                    PaletteCommand::ImportSkillQuick {
                        dir: PathBuf::from(dir),
                    },
                ));
            }
        }
    }

    for prefix in ["bind:", "绑定:", "绑定："] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let raw = rest.trim();
            if !raw.is_empty() && ctrl.active_project().is_some() {
                let raw_l = raw.to_lowercase();
                let resolved = ctrl
                    .capabilities
                    .iter()
                    .find(|c| c.kind == CapabilityKind::Skill && c.id.to_lowercase() == raw_l)
                    .or_else(|| {
                        ctrl.capabilities.iter().find(|c| {
                            c.kind == CapabilityKind::Skill
                                && (c.id.to_lowercase().contains(&raw_l)
                                    || c.display_name.to_lowercase().contains(&raw_l))
                        })
                    })
                    .map(|c| c.id.clone())
                    .unwrap_or_else(|| raw.to_string());
                return Some(entry(
                    act_cat,
                    if is_zh {
                        format!("绑定技能到当前项目：{resolved}")
                    } else {
                        format!("Bind Skill to Project: {resolved}")
                    },
                    "↵",
                    "bind skill 绑定 技能",
                    PaletteCommand::BindSkillQuick {
                        skill_id: resolved,
                    },
                ));
            }
        }
    }

    for prefix in ["chat:", "消息:", "消息：", "对话:", "对话："] {
        if let Some(rest) = strip_prefix_ci(trimmed, prefix) {
            let msg = rest.trim();
            if !msg.is_empty() && ctrl.active_project().is_some() {
                return Some(entry(
                    act_cat,
                    if is_zh {
                        format!("发送消息：{msg}")
                    } else {
                        format!("Send Chat: {msg}")
                    },
                    "↵",
                    "chat message send 对话 消息 发送",
                    PaletteCommand::PostChatQuick {
                        content: msg.to_string(),
                    },
                ));
            }
        }
    }

    let is_approve = lower == "approve"
        || lower.starts_with("approve ")
        || trimmed == "批准"
        || trimmed == "同意";
    if is_approve {
        let arg = lower.strip_prefix("approve ").map(str::trim).unwrap_or("");
        let target = ctrl
            .snapshot
            .user_inbox
            .iter()
            .filter(|i| i.status == InboxStatus::Pending)
            .find(|i| {
                let (lbl, _) = inbox_label(ctrl, i);
                arg.is_empty()
                    || i.id.to_lowercase().contains(arg)
                    || lbl.to_lowercase().contains(arg)
            });
        if let Some(item) = target {
            let (title, _) = inbox_label(ctrl, item);
            return Some(entry(
                act_cat,
                if is_zh {
                    format!("批准：{title}")
                } else {
                    format!("Approve: {title}")
                },
                "↵",
                "approve inbox 批准 同意 审批",
                PaletteCommand::ApproveTopInbox {
                    item_id: Some(item.id.clone()),
                },
            ));
        }
    }

    None
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let p_len = prefix.len();
    let head = s.get(..p_len)?;
    if head.to_lowercase() == prefix.to_lowercase() {
        s.get(p_len..)
    } else {
        None
    }
}

pub fn filter_palette_entries<'a>(
    entries: &'a [PaletteEntry],
    query: &str,
) -> Vec<&'a PaletteEntry> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    if tokens.is_empty() {
        return entries.iter().take(14).collect();
    }
    let mut scored: Vec<(i32, &'a PaletteEntry)> = entries
        .iter()
        .filter_map(|e| {
            let hay = format!(
                "{} {} {} {}",
                e.category, e.label, e.hint, e.search_keywords
            )
            .to_lowercase();
            if !tokens.iter().all(|tok| hay.contains(tok)) {
                return None;
            }
            let lbl = e.label.to_lowercase();
            let kw = e.search_keywords.to_lowercase();
            let score = if lbl == tokens[0] {
                120
            } else if lbl.starts_with(&tokens[0]) {
                100
            } else if lbl.contains(&tokens[0]) {
                70
            } else if kw.contains(&tokens[0]) {
                40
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
        PaletteCommand::OpenRuns => ctrl.open_runs(),
        PaletteCommand::SelectProject(pid) => {
            ctrl.select_project(pid);
            if ctrl.active_tab == NavTab::Projects {
                ctrl.on_tab_selected(NavTab::Kanban);
            }
        }
        PaletteCommand::FocusBot(bid) => {
            if let Some(pid) = ctrl
                .snapshot
                .bots
                .iter()
                .find(|b| b.id == bid)
                .map(|b| b.project_id.clone())
                && ctrl.selected_project_id.as_deref() != Some(pid.as_str())
            {
                ctrl.select_project(pid);
            }
            ctrl.selected_bot_id = Some(bid.clone());
            ctrl.active_tab = NavTab::Bots;
            ctrl.enqueue(IpcRequest::PtyAttach {
                bot_id: bid,
                cols: 100,
                rows: 30,
            });
        }
        PaletteCommand::SelectTask(tid) => {
            if let Some(pid) = ctrl
                .snapshot
                .tasks
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.project_id.clone())
                && ctrl.selected_project_id.as_deref() != Some(pid.as_str())
            {
                ctrl.select_project(pid);
            }
            ctrl.selected_task_id = Some(tid);
            ctrl.drafts.bb_subtab = 0;
            ctrl.on_tab_selected(NavTab::Kanban);
        }
        PaletteCommand::OpenCapability { kind, id, layer } => {
            let (_, _, subtab) = cap_kind_meta(kind, ctrl.locale == Locale::Zh);
            ctrl.capabilities_subtab = subtab;
            ctrl.drafts.cap_selected_id = id.clone();
            ctrl.drafts.cap_selected_layer =
                if matches!(layer, AssetLayer::Global | AssetLayer::Project) {
                    layer
                } else if ctrl.drafts.cap_selected_layer == AssetLayer::Project
                    && ctrl.active_project().is_some()
                {
                    AssetLayer::Project
                } else {
                    AssetLayer::Global
                };
            ctrl.cap_editor_dirty = false;
            ctrl.drafts.cap_skill_file_tab = 0;
            ctrl.open_capabilities();
            ctrl.get_capability(kind, id.clone(), VersionPin::Latest);
            ctrl.list_capability_versions(kind, &id, ctrl.drafts.cap_selected_layer);
        }
        PaletteCommand::OpenInboxItem {
            item_id,
            project_id,
        } => {
            if let Some(pid) = project_id
                && ctrl.selected_project_id.as_deref() != Some(pid.as_str())
            {
                ctrl.select_project(pid);
            }
            ctrl.selected_inbox_id = Some(item_id);
            ctrl.on_tab_selected(NavTab::Inbox);
        }
        PaletteCommand::CreateTaskQuick { title } => {
            if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                ctrl.upsert_task(TaskSpec {
                    id: None,
                    project_id: pid,
                    swarm_id: None,
                    title,
                    description: String::new(),
                    deps: vec![],
                    lane: RiskLane::Standard,
                    execution_mode: TaskExecutionMode::Single,
                    scope: None,
                    write_allowlist: vec![],
                    scenarios: vec![],
                    prompt_override: None,
                    skill_ops: vec![],
                    ratchets: vec![],
                    spec_key: None,
                    race_engines: vec![],
                    assignee_bot_id: None,
                    actor_id: None,
                    branch: None,
                    status: None,
                });
                ctrl.drafts.bb_subtab = 0;
                ctrl.on_tab_selected(NavTab::Kanban);
            }
        }
        PaletteCommand::ImportSkillQuick { dir } => {
            ctrl.import_skill_dir(dir, AssetLayer::Global);
            ctrl.capabilities_subtab = CapabilitiesSubTab::Skills;
            ctrl.open_capabilities();
        }
        PaletteCommand::BindSkillQuick { skill_id } => {
            if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                let scope = BindingScope::Project(pid.clone());
                let mut binding = ctrl
                    .capability_bindings
                    .iter()
                    .find(|b| b.project_id == pid && b.scope == scope)
                    .cloned()
                    .unwrap_or(CapabilityBinding {
                        id: format!("bind-proj-{pid}"),
                        project_id: pid.clone(),
                        scope,
                        prompt_override: None,
                        prompt_version: VersionPin::Latest,
                        scenarios: vec![],
                        skill_ops: vec![],
                        updated_at: 0,
                    });
                binding.skill_ops.retain(|op| op.skill_id != skill_id);
                binding.skill_ops.push(SkillBindingEntry {
                    skill_id,
                    op: BindOp::Add {
                        mode: SkillActivationMode::OnDemand,
                        version: VersionPin::Latest,
                    },
                });
                ctrl.upsert_capability_binding(binding);
            }
        }
        PaletteCommand::PostChatQuick { content } => {
            if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                ctrl.post_chat(pid, content);
                ctrl.on_tab_selected(NavTab::Chat);
            }
        }
        PaletteCommand::ApproveTopInbox { item_id } => {
            let target = item_id.or_else(|| {
                ctrl.snapshot
                    .user_inbox
                    .iter()
                    .find(|i| i.status == InboxStatus::Pending)
                    .map(|i| i.id.clone())
            });
            if let Some(id) = target {
                ctrl.resolve_inbox(id, true, Some("approved via Cmd+K".into()));
            }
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
        PaletteCommand::ToggleSidebar => ctrl.toggle_sidebar(),
        PaletteCommand::UndoLastInbox => {
            if let Some(id) = ctrl.last_resolved_inbox_id.clone() {
                ctrl.reopen_inbox(id);
            }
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
    let mut toggle_sidebar = false;

    ctx.input_mut(|i| {
        if i.consume_key(egui::Modifiers::COMMAND, Key::K) {
            open_palette = true;
        }
        if i.consume_key(egui::Modifiers::COMMAND, Key::B) {
            toggle_sidebar = true;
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

    if toggle_sidebar {
        ctrl.toggle_sidebar();
    }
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
    let quick_action = parse_omnibox_action(ctrl, &ctrl.palette_query);
    let mut visible: Vec<PaletteEntry> = Vec::new();
    if let Some(act) = quick_action {
        visible.push(act);
    }
    visible.extend(
        filter_palette_entries(&entries, &ctrl.palette_query)
            .into_iter()
            .cloned(),
    );
    visible.truncate(14);
    if !visible.is_empty() && ctrl.palette_index >= visible.len() {
        ctrl.palette_index = 0;
    }

    let mut chosen: Option<PaletteCommand> = None;
    let mut close_now = false;

    ctx.input_mut(|i| {
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) && !visible.is_empty() {
            ctrl.palette_index = (ctrl.palette_index + 1) % visible.len();
        }
        if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) && !visible.is_empty() {
            ctrl.palette_index = if ctrl.palette_index == 0 {
                visible.len() - 1
            } else {
                ctrl.palette_index - 1
            };
        }
        if i.consume_key(egui::Modifiers::NONE, Key::Enter)
            && let Some(item) = visible.get(ctrl.palette_index)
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

            if visible.is_empty() {
                ui.label(
                    RichText::new(i18n::t(loc, "palette.empty")).color(TEXT_MUTED),
                );
            } else {
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for (idx, item) in visible.iter().enumerate() {
                            let is_sel = idx == ctrl.palette_index;
                            let row_frame = Frame::new()
                                .fill(if is_sel {
                                    Color32::from_rgb(33, 55, 96)
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 5));
                            let resp = row_frame
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.set_min_height(26.0);
                                    ui.horizontal(|ui| {
                                        badge(ui, &item.category, SKY);
                                        if !item.hint.is_empty() {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&item.hint)
                                                                .small()
                                                                .color(TEXT_MUTED),
                                                        )
                                                        .truncate(),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::left_to_right(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(&item.label)
                                                                        .strong()
                                                                        .color(if is_sel {
                                                                            Color32::WHITE
                                                                        } else {
                                                                            TEXT_PRIMARY
                                                                        }),
                                                                )
                                                                .truncate(),
                                                            );
                                                        },
                                                    );
                                                },
                                            );
                                        } else {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&item.label)
                                                        .strong()
                                                        .color(if is_sel {
                                                            Color32::WHITE
                                                        } else {
                                                            TEXT_PRIMARY
                                                        }),
                                                )
                                                .truncate(),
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
                    "↑↓ 选择 · ↵ 执行 · task: / import: / bind: / chat: / approve"
                } else {
                    "↑↓ Select · ↵ Run · task: / import: / bind: / chat: / approve"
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
                ("⌘B", "Toggle Sidebar", "收起 / 展开侧边栏"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use swarmoo_core::{
        AssetLayer, BlackboardTask, Bot, BotState, CapabilityKind, CapabilitySummary, InboxCategory,
        InboxItem, InboxScope, InboxStatus, JrpgTheme, ModelSlot, Project, RiskLane, SafetyMode,
        TaskExecutionMode, TaskStatus,
    };

    fn sample_ctrl(locale: Locale) -> GuiController {
        let mut ctrl = GuiController::new();
        ctrl.locale = locale;
        ctrl.snapshot.projects = vec![
            Project {
                id: "p1".into(),
                name: "Alpha".into(),
                primary_repo_path: PathBuf::from("/tmp/p1"),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Office,
                template_source: None,
                config_json: serde_json::json!({}),
            },
            Project {
                id: "p2".into(),
                name: "Beta".into(),
                primary_repo_path: PathBuf::from("/tmp/p2"),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Office,
                template_source: None,
                config_json: serde_json::json!({}),
            },
        ];
        ctrl.selected_project_id = Some("p1".into());
        ctrl.snapshot.bots.push(Bot {
            id: "b-beta".into(),
            project_id: "p2".into(),
            nickname: "Nova".into(),
            avatar_id: "a1".into(),
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: Some(SafetyMode::Tiered),
            account_profile: None,
            mcp_enabled: true,
            state: BotState::Idle,
            worktree_path: Some(PathBuf::from("/tmp/p2")),
            bare_profile: false,
        });
        ctrl.snapshot.tasks.push(BlackboardTask {
            id: "t-beta".into(),
            project_id: "p2".into(),
            swarm_id: None,
            title: "Ship Beta Parser".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Standard,
            execution_mode: TaskExecutionMode::Single,
            scope: "repo-root".into(),
            write_allowlist: vec![],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            active_run_ids: vec![],
            winner_run_id: None,
            resolved_bundle_hash: None,
            assignee_bot_id: None,
            branch: None,
            status: TaskStatus::Pending,
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
            ratchet_attempts: 0,
            review_reports: vec![],
            orchestration_run_id: None,
            milestone_id: None,
            local_task_id: None,
            criteria: vec![],
        });
        ctrl.capabilities.push(CapabilitySummary {
            kind: CapabilityKind::Skill,
            id: "tdd".into(),
            layer: AssetLayer::Global,
            version: 1,
            display_name: "Test-Driven Development".into(),
            description: "Strict red-green loop".into(),
            default_mode: None,
            default_lane: None,
            script_trust: None,
            has_scripts: false,
            hit_count: 0,
            last_used_at: None,
        });
        ctrl.snapshot.user_inbox.push(InboxItem {
            id: "inb-1".into(),
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some("p2".into()),
            category: InboxCategory::Decision,
            status: InboxStatus::Pending,
            payload_json: r#"{"title":"Pick schema format"}"#.into(),
            pow_evidence_json: None,
            priority: 50,
            created_at: 1,
        });
        ctrl
    }

    #[test]
    fn omnibox_matches_bilingual_keywords_cross_project_entities_skills_and_inbox() {
        let zh = sample_ctrl(Locale::Zh);
        let zh_entries = build_palette_entries(&zh);
        assert!(
            !filter_palette_entries(&zh_entries, "task").is_empty(),
            "ZH mode must match English 'task'"
        );

        let en = sample_ctrl(Locale::En);
        let en_entries = build_palette_entries(&en);
        assert!(
            !filter_palette_entries(&en_entries, "任务").is_empty(),
            "EN mode must match Chinese '任务'"
        );
        assert!(
            filter_palette_entries(&en_entries, "tdd")
                .iter()
                .any(|e| matches!(e.command, PaletteCommand::OpenCapability { .. })),
            "EN mode must index Skill 'tdd'"
        );
        assert!(
            filter_palette_entries(&en_entries, "beta parser")
                .iter()
                .any(|e| matches!(&e.command, PaletteCommand::SelectTask(id) if id == "t-beta")),
            "palette must index cross-project tasks"
        );
        assert!(
            filter_palette_entries(&en_entries, "nova")
                .iter()
                .any(|e| matches!(&e.command, PaletteCommand::FocusBot(id) if id == "b-beta")),
            "palette must index cross-project bots"
        );
        assert!(
            filter_palette_entries(&en_entries, "schema format")
                .iter()
                .any(|e| matches!(&e.command, PaletteCommand::OpenInboxItem { item_id, .. } if item_id == "inb-1")),
            "palette must index pending user inbox items"
        );
    }

    #[test]
    fn omnibox_executes_verb_noun_commands_directly_with_existing_controller_methods() {
        let mut ctrl = sample_ctrl(Locale::En);
        ctrl.capability_bindings.push(CapabilityBinding {
            id: "bind-proj-p1".into(),
            project_id: "p1".into(),
            scope: BindingScope::Project("p1".into()),
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec!["bugfix-fast".into()],
            skill_ops: vec![],
            updated_at: 1,
        });

        for q in [
            "task: Fix login race",
            "import: /tmp/3rd/matt",
            "bind: tdd",
            "chat: @all status check",
            "approve",
        ] {
            let act = parse_omnibox_action(&ctrl, q)
                .unwrap_or_else(|| panic!("expected verb-noun action for {q}"));
            execute_palette_command(&mut ctrl, act.command);
        }

        let reqs = ctrl.drain_requests();
        assert!(reqs.iter().any(|r| matches!(r, IpcRequest::TaskUpsert(s) if s.title == "Fix login race" && s.project_id == "p1")));
        assert!(reqs.iter().any(|r| matches!(r, IpcRequest::SkillImportDir { src_dir, layer: AssetLayer::Global, .. } if src_dir == &PathBuf::from("/tmp/3rd/matt"))));
        assert!(reqs.iter().any(|r| matches!(r, IpcRequest::CapabilityBindingUpsert(b) if b.project_id == "p1" && b.scenarios == vec!["bugfix-fast"] && b.skill_ops.iter().any(|op| op.skill_id == "tdd"))));
        assert!(reqs.iter().any(|r| matches!(r, IpcRequest::ChatPost { project_id, content, .. } if project_id == "p1" && content == "@all status check")));
        assert!(reqs.iter().any(|r| matches!(r, IpcRequest::InboxResolve { item_id, approved: true, .. } if item_id == "inb-1")));

        assert_eq!(crate::theme::TOAST_ANCHOR_OFFSET.y, -68.0);
    }
}
