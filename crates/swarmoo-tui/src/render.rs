use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Paragraph;
use swarmoo_core::{BotState, Locale, i18n};
use swarmoo_vt::{RenderCell, Rgb, UnderlineStyle};
use unicode_width::UnicodeWidthStr;

use crate::app::TuiApp;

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
    render_pty_pane(app, frame, pty_area);
    render_footer(app, frame, footer_area);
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

    let max_tab_x = app
        .lang_badge_hit
        .map_or(right_limit, |r| r.x);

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
        let active = app.active_bot_id.as_deref() == Some(bot.id.as_str());
        let state_lbl = i18n::bot_state_label(app.locale, bot.state);
        let label = format!(" {}:{} [{}] ", idx + 1, bot.nickname, state_lbl);
        let w = UnicodeWidthStr::width(label.as_str()) as u16;
        if x >= max_tab_x {
            break;
        }
        let avail = max_tab_x.saturating_sub(x);
        let draw_w = w.min(avail);
        let tab_bg = if active { Color::White } else { Color::Black };
        let tab_fg = if active { Color::Black } else { Color::White };
        let dot_fg = state_color(bot.state);

        let prefix_part = format!(" {}:{} [", idx + 1, bot.nickname);
        let state_part = state_lbl;
        let suffix_part = "] ";
        let mut cx = x;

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

        for (seg, st) in [
            (prefix_part.as_str(), base_style),
            (state_part, badge_style),
            (suffix_part, base_style),
        ] {
            if cx >= max_tab_x {
                break;
            }
            let remaining = max_tab_x.saturating_sub(cx) as usize;
            buf.set_stringn(cx, area.y, seg, remaining, st);
            cx = cx.saturating_add(UnicodeWidthStr::width(seg) as u16);
        }

        app.tab_hits.push((Rect::new(x, area.y, draw_w, 1), idx));
        x = x.saturating_add(draw_w).saturating_add(1);
    }
}

fn render_pty_pane(app: &mut TuiApp, frame: &mut Frame<'_>, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let Some(active_id) = app.active_bot_id.as_deref() else {
        let msg = match app.locale {
            Locale::En => "No bots running",
            Locale::Zh => "暂无运行中的机器人",
        };
        frame.render_widget(Paragraph::new(msg), area);
        return;
    };

    let Some(pane) = app.panes.get_mut(active_id) else {
        let name = app
            .bots
            .iter()
            .find(|b| b.id == active_id)
            .map_or(active_id, |b| b.nickname.as_str());
        let msg = match app.locale {
            Locale::En => format!("Attaching to {name}..."),
            Locale::Zh => format!("正在连接 {name}..."),
        };
        frame.render_widget(Paragraph::new(msg), area);
        return;
    };

    let rf = pane.terminal.render_frame();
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

    if rf.cursor.viewport_visible && rf.cursor.col < area.width && rf.cursor.row < area.height {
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
        .map(|p| (p.terminal.scroll_offset(), p.terminal.scrollback_len()))
        .filter(|(offset, _)| *offset > 0)
        .map(|(offset, total)| match app.locale {
            Locale::En => format!(" +{offset}/{total} "),
            Locale::Zh => format!(" 滚动+{offset}/{total} "),
        });

    let right_limit = area.x.saturating_add(area.width);
    let hints_limit = if let Some(tag) = scroll_tag.as_deref() {
        let tw = UnicodeWidthStr::width(tag) as u16;
        if tw <= area.width {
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

    let hints = match app.locale {
        Locale::En => " Alt+←/→ Switch | Alt+1-9 Jump | Ctrl+C Interrupt | Alt+L EN/中文 | Ctrl+Q Quit",
        Locale::Zh => " Alt+←/→ 切换 | Alt+1-9 跳转 | Ctrl+C 中断 | Alt+L EN/中文 | Ctrl+Q 退出",
    };
    let avail = hints_limit.saturating_sub(area.x) as usize;
    buf.set_stringn(area.x, area.y, hints, avail, bar_style);
}
