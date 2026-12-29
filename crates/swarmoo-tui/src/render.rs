use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Paragraph;
use swarmoo_core::{
    AuditLayer, BotState, LandingStatus, Locale, OrchestrationRunStatus, WorkerRunStatus, i18n,
};
use swarmoo_vt::{RenderCell, Rgb, UnderlineStyle};
use unicode_width::UnicodeWidthStr;

use crate::app::{TabTarget, TuiApp};

pub(crate) fn state_color(state: BotState) -> Color {
    match state {
        BotState::Idle => Color::Gray,
        BotState::Thinking => Color::Magenta,
        BotState::Coding => Color::Cyan,
        BotState::Running => Color::Blue,
        BotState::Communicating => Color::LightCyan,
        BotState::Reviewing => Color::LightMagenta,
        BotState::WaitingHuman => Color::Yellow,
        BotState::Done => Color::Green,
        BotState::Error => Color::Red,
        BotState::Sleeping => Color::DarkGray,
    }
}

fn run_status_color(status: WorkerRunStatus) -> Color {
    match status {
        WorkerRunStatus::Queued => Color::Gray,
        WorkerRunStatus::Running => Color::Cyan,
        WorkerRunStatus::Succeeded => Color::Green,
        WorkerRunStatus::Failed | WorkerRunStatus::TimedOut | WorkerRunStatus::Cancelled => {
            Color::Red
        }
        WorkerRunStatus::RateLimited => Color::Yellow,
    }
}

fn run_status_label(locale: Locale, status: WorkerRunStatus) -> &'static str {
    match (locale, status) {
        (Locale::En, WorkerRunStatus::Queued) => "Queued",
        (Locale::En, WorkerRunStatus::Running) => "Running",
        (Locale::En, WorkerRunStatus::Succeeded) => "Succeeded",
        (Locale::En, WorkerRunStatus::Failed) => "Failed",
        (Locale::En, WorkerRunStatus::Cancelled) => "Cancelled",
        (Locale::En, WorkerRunStatus::TimedOut) => "Timed Out",
        (Locale::En, WorkerRunStatus::RateLimited) => "Rate Limited",
        (Locale::Zh, WorkerRunStatus::Queued) => "排队中",
        (Locale::Zh, WorkerRunStatus::Running) => "运行中",
        (Locale::Zh, WorkerRunStatus::Succeeded) => "成功",
        (Locale::Zh, WorkerRunStatus::Failed) => "失败",
        (Locale::Zh, WorkerRunStatus::Cancelled) => "已取消",
        (Locale::Zh, WorkerRunStatus::TimedOut) => "超时",
        (Locale::Zh, WorkerRunStatus::RateLimited) => "限流",
    }
}

fn short_id(id: &str) -> &str {
    if id.len() <= 8 { id } else { &id[..8] }
}

fn orch_status_color(status: OrchestrationRunStatus) -> Color {
    match status {
        OrchestrationRunStatus::Completed => Color::Green,
        OrchestrationRunStatus::Running | OrchestrationRunStatus::Planning => Color::Cyan,
        OrchestrationRunStatus::Rotating | OrchestrationRunStatus::Auditing => Color::Magenta,
        OrchestrationRunStatus::Paused
        | OrchestrationRunStatus::AwaitingPlanApproval
        | OrchestrationRunStatus::StoppedByLimit => Color::Yellow,
        OrchestrationRunStatus::Escalated | OrchestrationRunStatus::Cancelled => Color::Red,
    }
}

fn layer_tag(layer: AuditLayer) -> &'static str {
    match layer {
        AuditLayer::DeterministicRatchet => "L1",
        AuditLayer::SpecConformance => "L2",
        AuditLayer::AdversarialAudit => "L3",
        AuditLayer::Challenge => "Chg",
    }
}

fn lang_badge(locale: Locale) -> &'static str {
    match locale {
        Locale::En => " [EN] ",
        Locale::Zh => " [中文] ",
    }
}

fn to_color(rgb: Rgb) -> Color {
    Color::Rgb(rgb.r, rgb.g, rgb.b)
}

fn cell_style(cell: &RenderCell, default_bg: Rgb) -> Style {
    let mut fg = to_color(cell.fg);
    let mut bg = to_color(cell.bg.unwrap_or(default_bg));
    if cell.flags.inverse || cell.flags.selected {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut modifier = Modifier::empty();
    if cell.flags.bold {
        modifier |= Modifier::BOLD;
    }
    if cell.flags.italic {
        modifier |= Modifier::ITALIC;
    }
    if cell.flags.faint {
        modifier |= Modifier::DIM;
    }
    if cell.flags.blink {
        modifier |= Modifier::SLOW_BLINK;
    }
    if cell.flags.invisible {
        modifier |= Modifier::HIDDEN;
    }
    if cell.flags.strikethrough {
        modifier |= Modifier::CROSSED_OUT;
    }
    if cell.flags.underline != UnderlineStyle::None {
        modifier |= Modifier::UNDERLINED;
    }
    Style::default().fg(fg).bg(bg).add_modifier(modifier)
}

pub(crate) fn render_app(app: &mut TuiApp, frame: &mut Frame<'_>) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);

    let top_area = chunks[0];
    let pty_area = chunks[1];
    let footer_area = chunks[2];
    app.pty_area = pty_area;

    render_top_bar(app, frame, top_area);
    render_active_pane(app, frame, pty_area);
    render_footer(app, frame, footer_area);
}

#[allow(clippy::too_many_arguments)]
fn draw_tab(
    buf: &mut ratatui::buffer::Buffer,
    y: u16,
    x: &mut u16,
    max_tab_x: u16,
    active: bool,
    dot_fg: Color,
    prefix_part: &str,
    state_part: &str,
) -> Option<Rect> {
    if *x >= max_tab_x {
        return None;
    }
    let suffix_part = "] ";
    let full_w = (UnicodeWidthStr::width(prefix_part)
        + UnicodeWidthStr::width(state_part)
        + UnicodeWidthStr::width(suffix_part)) as u16;
    let avail = max_tab_x.saturating_sub(*x);
    let draw_w = full_w.min(avail);
    let tab_bg = if active { Color::White } else { Color::Black };
    let tab_fg = if active { Color::Black } else { Color::White };

    let base_style = if active {
        Style::default()
            .bg(tab_bg)
            .fg(tab_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(tab_bg).fg(tab_fg)
    };
    let badge_style = if active {
        Style::default()
            .bg(tab_bg)
            .fg(if dot_fg == Color::White {
                Color::Black
            } else {
                dot_fg
            })
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .bg(tab_bg)
            .fg(dot_fg)
            .add_modifier(Modifier::BOLD)
    };

    let mut cx = *x;
    for (seg, st) in [
        (prefix_part, base_style),
        (state_part, badge_style),
        (suffix_part, base_style),
    ] {
        if cx >= max_tab_x {
            break;
        }
        let remaining = max_tab_x.saturating_sub(cx) as usize;
        buf.set_stringn(cx, y, seg, remaining, st);
        cx = cx.saturating_add(UnicodeWidthStr::width(seg) as u16);
    }

    let rect = Rect::new(*x, y, draw_w, 1);
    *x = (*x).saturating_add(draw_w).saturating_add(1);
    Some(rect)
}

fn render_top_bar(app: &mut TuiApp, frame: &mut Frame<'_>, area: Rect) {
    app.tab_hits.clear();
    let bar_style = Style::default().bg(Color::DarkGray).fg(Color::White);
    let buf = frame.buffer_mut();
    for x in area.x..area.x.saturating_add(area.width) {
        if let Some(cell) = buf.cell_mut((x, area.y)) {
            cell.set_symbol(" ").set_style(bar_style);
        }
    }

    let badge = lang_badge(app.locale);
    let badge_w = UnicodeWidthStr::width(badge) as u16;
    let right_limit = area.x.saturating_add(area.width);
    if badge_w <= area.width {
        let bx = right_limit.saturating_sub(badge_w);
        let badge_style = Style::default()
            .bg(Color::Blue)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD);
        buf.set_string(bx, area.y, badge, badge_style);
        app.lang_badge_hit = Some(Rect::new(bx, area.y, badge_w, 1));
    } else {
        app.lang_badge_hit = None;
    }

    let max_tab_x = app.lang_badge_hit.map_or(right_limit, |r| r.x);

    let mut x = area.x;
    let prefix = format!(" {}: ", i18n::t(app.locale, "nav.bots"));
    let prefix_w = UnicodeWidthStr::width(prefix.as_str()) as u16;
    if x.saturating_add(prefix_w) <= max_tab_x {
        buf.set_string(
            x,
            area.y,
            &prefix,
            bar_style.add_modifier(Modifier::BOLD),
        );
        x = x.saturating_add(prefix_w);
    }

    for (idx, bot) in app.bots.iter().enumerate() {
        let active =
            app.active_bot_id.as_deref() == Some(bot.id.as_str()) && app.active_run_id.is_none();
        let state_lbl = i18n::bot_state_label(app.locale, bot.state);
        let prefix_part = format!(" {}:{} [", idx + 1, bot.nickname);
        if let Some(rect) = draw_tab(
            buf,
            area.y,
            &mut x,
            max_tab_x,
            active,
            state_color(bot.state),
            &prefix_part,
            state_lbl,
        ) {
            app.tab_hits.push((rect, TabTarget::Bot(bot.id.clone())));
        }
    }

    let base_idx = app.bots.len();
    for (offset, run) in app.runs.iter().enumerate() {
        let active = app.active_run_id.as_deref() == Some(run.id.as_str())
            && app.active_bot_id.is_none()
            && app.active_orchestration_id.is_none();
        let state_lbl = run_status_label(app.locale, run.status);
        let prefix_part = format!(" {}:W:{} [", base_idx + offset + 1, short_id(&run.id));
        if let Some(rect) = draw_tab(
            buf,
            area.y,
            &mut x,
            max_tab_x,
            active,
            run_status_color(run.status),
            &prefix_part,
            state_lbl,
        ) {
            app.tab_hits
                .push((rect, TabTarget::WorkerRun(run.id.clone())));
        }
    }

    let orch_base = base_idx + app.runs.len();
    for (offset, orch) in app.orchestrations.iter().enumerate() {
        let active = app.active_orchestration_id.as_deref() == Some(orch.id.as_str())
            && app.active_bot_id.is_none()
            && app.active_run_id.is_none();
        let state_lbl = i18n::orchestration_run_status_label(app.locale, orch.status);
        let prefix_part = format!(" {}:O:{} [", orch_base + offset + 1, short_id(&orch.id));
        if let Some(rect) = draw_tab(
            buf,
            area.y,
            &mut x,
            max_tab_x,
            active,
            orch_status_color(orch.status),
            &prefix_part,
            state_lbl,
        ) {
            app.tab_hits
                .push((rect, TabTarget::Orchestration(orch.id.clone())));
        }
    }
}

fn render_orchestration_pane(app: &mut TuiApp, frame: &mut Frame<'_>, area: Rect, run_id: &str) {
    let Some(orch) = app.orchestrations.iter().find(|o| o.id == run_id) else {
        let msg = match app.locale {
            Locale::En => "Orchestration run not found.",
            Locale::Zh => "未找到该编排运行。",
        };
        frame.render_widget(Paragraph::new(msg), area);
        return;
    };

    let mut lines: Vec<String> = Vec::new();
    let strat = i18n::orchestration_strategy_label(app.locale, orch.strategy);
    let alias = if orch.entry_alias.as_deref() == Some("goal") {
        format!(" [{}]", i18n::t(app.locale, "orch.goal_badge"))
    } else {
        String::new()
    };
    let status_lbl = i18n::orchestration_run_status_label(app.locale, orch.status);
    let paused_from = orch
        .paused_from_status
        .map(|s| format!(" ({}: {})", i18n::t(app.locale, "orch.paused_from"), i18n::orchestration_run_status_label(app.locale, s)))
        .unwrap_or_default();
    lines.push(format!(
        "[{strat}]{alias} {status_lbl}{paused_from} | Gen #{} | Round #{} | {}/{} {}",
        orch.current_generation,
        orch.current_round,
        orch.milestones_completed,
        orch.milestones_total,
        i18n::t(app.locale, "orch.tab.milestones"),
    ));
    lines.push(format!("{}: {}", i18n::t(app.locale, "orch.objective"), orch.objective));
    if let Some(branch) = &orch.branch {
        let landing = match &orch.landing_status {
            Some(LandingStatus::FallbackKeepBranch { reason, .. }) => format!(" | fallback: {reason}"),
            Some(LandingStatus::FastForwarded { .. }) => " | fast-forwarded".into(),
            _ => String::new(),
        };
        lines.push(format!("{}: {branch}{landing}", i18n::t(app.locale, "orch.branch")));
    }

    // Milestones & L1/L2/L3 audit badges
    lines.push(format!("--- {} ---", i18n::t(app.locale, "orch.tab.milestones")));
    let audits = app.orch_audits.get(run_id);
    if let Some(ms_list) = app.orch_milestones.get(run_id)
        && !ms_list.is_empty()
    {
        for ms in ms_list.iter().take(4) {
            let mut badges = Vec::new();
            for &layer in &ms.required_audit_layers {
                let st = audits
                    .and_then(|rows| {
                        rows.iter()
                            .find(|r| r.milestone_scope == ms.id && r.layer == layer)
                    })
                    .map(|r| if r.approved { "OK" } else { "BLK" })
                    .unwrap_or("--");
                badges.push(format!("{}:{st}", layer_tag(layer)));
            }
            let ms_st = i18n::milestone_status_label(app.locale, ms.status);
            lines.push(format!(
                "  #{} {} [{ms_st}] {}",
                ms.seq_order,
                ms.title,
                badges.join(" ")
            ));
        }
    } else if let Some(rows) = audits {
        let badges: Vec<String> = rows
            .iter()
            .map(|r| format!("{}:{}:{}", r.milestone_scope, layer_tag(r.layer), if r.approved { "OK" } else { "BLK" }))
            .collect();
        if !badges.is_empty() {
            lines.push(format!("  {}", badges.join(" ")));
        }
    } else {
        lines.push(match app.locale {
            Locale::En => "  (no milestones loaded yet)".into(),
            Locale::Zh => "  （暂无里程碑数据）".into(),
        });
    }

    // Live read-only Swarm Bus tail
    lines.push(format!("--- {} ---", i18n::t(app.locale, "orch.tab.bus")));
    if let Some(bus) = app.orch_bus.get(run_id)
        && !bus.is_empty()
    {
        let start = bus.len().saturating_sub(5);
        for msg in &bus[start..] {
            let kind = i18n::swarm_bus_kind_label(app.locale, msg.kind);
            lines.push(format!(
                "  #{} [{kind}] {}: {}",
                msg.seq, msg.sender_id, msg.content
            ));
        }
    } else {
        lines.push(format!("  {}", i18n::t(app.locale, "orch.bus.empty")));
    }

    // Active linked Worker Run output tail
    if let Some(worker_id) = app
        .runs
        .iter()
        .find(|r| r.orchestration_run_id.as_deref() == Some(run_id))
        .map(|r| r.id.clone())
        && let Some(pane) = app.worker_panes.get_mut(&worker_id)
    {
        let rf = pane.client.render_frame();
        let tail: Vec<String> = rf
            .rows_data
            .iter()
            .map(|row| {
                let mut s = String::new();
                for c in &row.cells {
                    if c.cell_span == 0 {
                        continue;
                    }
                    if c.grapheme.is_empty() {
                        s.push(' ');
                    } else {
                        for ch in &c.grapheme {
                            s.push(*ch);
                        }
                    }
                }
                s.trim_end().to_string()
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !tail.is_empty() {
            lines.push(format!("--- Worker W:{} ---", short_id(&worker_id)));
            let start = tail.len().saturating_sub(3);
            for line in &tail[start..] {
                lines.push(format!("  {line}"));
            }
        }
    }

    let text = lines.join("\n");
    frame.render_widget(Paragraph::new(text), area);
}

fn render_active_pane(app: &mut TuiApp, frame: &mut Frame<'_>, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    if let Some(orch_id) = app.active_orchestration_id.clone() {
        render_orchestration_pane(app, frame, area, &orch_id);
        return;
    }

    let (pane, attaching_label, show_cursor) = if let Some(active_id) = app.active_bot_id.as_deref()
    {
        let label = app
            .bots
            .iter()
            .find(|b| b.id == active_id)
            .map_or(active_id, |b| b.nickname.as_str())
            .to_string();
        (app.panes.get_mut(active_id), Some(label), true)
    } else if let Some(run_id) = app.active_run_id.as_deref() {
        (
            app.worker_panes.get_mut(run_id),
            Some(format!("W:{}", short_id(run_id))),
            false,
        )
    } else {
        let msg = swarmoo_core::i18n::t(app.locale, "tui.no_bots");
        frame.render_widget(Paragraph::new(msg), area);
        return;
    };

    let Some(pane) = pane else {
        let name = attaching_label.unwrap_or_default();
        let msg = match app.locale {
            Locale::En => format!("Attaching to {name}..."),
            Locale::Zh => format!("正在连接 {name}..."),
        };
        frame.render_widget(Paragraph::new(msg), area);
        return;
    };

    let rf = pane.client.render_frame();
    let default_bg = rf.default_bg;
    let buf = frame.buffer_mut();
    let base_style = Style::default()
        .fg(to_color(rf.default_fg))
        .bg(to_color(default_bg));

    for ry in 0..area.height {
        for rx in 0..area.width {
            if let Some(c) = buf.cell_mut((area.x + rx, area.y + ry)) {
                c.set_symbol(" ").set_style(base_style);
            }
        }
    }

    for row in &rf.rows_data {
        if row.y >= area.height {
            break;
        }
        let dest_y = area.y + row.y;
        for (x, cell) in row.cells.iter().enumerate() {
            let x_u16 = x as u16;
            if x_u16 >= area.width {
                break;
            }
            if cell.cell_span == 0 {
                continue;
            }
            let style = cell_style(cell, default_bg);
            let sym: String = if cell.grapheme.is_empty() {
                " ".into()
            } else {
                cell.grapheme.iter().collect()
            };
            if let Some(dest) = buf.cell_mut((area.x + x_u16, dest_y)) {
                dest.set_symbol(&sym).set_style(style);
            }
        }
    }

    if show_cursor
        && rf.cursor.viewport_visible
        && rf.cursor.col < area.width
        && rf.cursor.row < area.height
    {
        frame.set_cursor_position((area.x + rf.cursor.col, area.y + rf.cursor.row));
    }
}

fn render_footer(app: &TuiApp, frame: &mut Frame<'_>, area: Rect) {
    let bar_style = Style::default().bg(Color::DarkGray).fg(Color::White);
    let buf = frame.buffer_mut();
    for x in area.x..area.x.saturating_add(area.width) {
        if let Some(cell) = buf.cell_mut((x, area.y)) {
            cell.set_symbol(" ").set_style(bar_style);
        }
    }

    let scroll_tag = app
        .active_bot_id
        .as_deref()
        .and_then(|id| app.panes.get(id))
        .or_else(|| {
            app.active_run_id
                .as_deref()
                .and_then(|id| app.worker_panes.get(id))
        })
        .map(|p| (p.client.scroll_offset(), p.client.scrollback_len()))
        .filter(|(offset, _)| *offset > 0)
        .map(|(offset, total)| match app.locale {
            Locale::En => format!(" +{offset}/{total} "),
            Locale::Zh => format!(" 滚动+{offset}/{total} "),
        });

    let ro_tag = (app.active_run_id.is_some() || app.active_orchestration_id.is_some()).then(|| {
        match app.locale {
            Locale::En => " [RO] ",
            Locale::Zh => " [只读] ",
        }
    });

    let mut right_limit = area.x.saturating_add(area.width);
    if let Some(tag) = ro_tag {
        let tw = UnicodeWidthStr::width(tag) as u16;
        if tw <= right_limit.saturating_sub(area.x) {
            let tx = right_limit.saturating_sub(tw);
            buf.set_string(
                tx,
                area.y,
                tag,
                Style::default()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            );
            right_limit = tx;
        }
    }
    let hints_limit = if let Some(tag) = scroll_tag.as_deref() {
        let tw = UnicodeWidthStr::width(tag) as u16;
        if tw <= right_limit.saturating_sub(area.x) {
            let tx = right_limit.saturating_sub(tw);
            buf.set_string(
                tx,
                area.y,
                tag,
                Style::default()
                    .bg(Color::Yellow)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            );
            tx
        } else {
            right_limit
        }
    } else {
        right_limit
    };

    let hints = swarmoo_core::i18n::t(app.locale, "tui.footer");
    let avail = hints_limit.saturating_sub(area.x) as usize;
    buf.set_stringn(area.x, area.y, hints, avail, bar_style);
}
