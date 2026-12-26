use std::collections::HashMap;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use swarmoo_core::{Bot, BotState, IpcEvent, IpcRequest, Locale, WorkspaceSnapshot};
use swarmoo_vt::{
    KeyAction, KeyCode as VtKeyCode, KeyEncoder, KeyInput, Mods, Terminal as VtTerminal,
    encode_paste_with_mode,
};

use crate::render;

pub(crate) const MAX_SCROLLBACK: usize = 10_000;
const WHEEL_SCROLL_LINES: usize = 3;

pub(crate) struct BotPane {
    pub terminal: VtTerminal,
}

impl BotPane {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            terminal: VtTerminal::new(cols.max(1), rows.max(1), MAX_SCROLLBACK),
        }
    }
}

pub struct TuiApp {
    pub(crate) viewport: (u16, u16),
    pub(crate) locale: Locale,
    pub(crate) bots: Vec<Bot>,
    pub(crate) active_bot_id: Option<String>,
    pub(crate) panes: HashMap<String, BotPane>,
    pub(crate) tab_hits: Vec<(Rect, usize)>,
    pub(crate) lang_badge_hit: Option<Rect>,
    pub(crate) pty_area: Rect,
    should_quit: bool,
}

impl TuiApp {
    pub fn new(cols: u16, rows: u16, locale: Locale) -> Self {
        Self {
            viewport: (cols.max(1), rows.max(1)),
            locale,
            bots: Vec::new(),
            active_bot_id: None,
            panes: HashMap::new(),
            tab_hits: Vec::new(),
            lang_badge_hit: None,
            pty_area: Rect::default(),
            should_quit: false,
        }
    }

    pub fn active_bot_id(&self) -> Option<&str> {
        self.active_bot_id.as_deref()
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    pub fn toggle_locale(&mut self) {
        self.locale = match self.locale {
            Locale::En => Locale::Zh,
            Locale::Zh => Locale::En,
        };
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn handle_event(&mut self, event: Event) -> Vec<IpcRequest> {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => self.handle_paste(&text),
            Event::Resize(cols, rows) => self.handle_resize(cols, rows),
            _ => Vec::new(),
        }
    }

    fn handle_paste(&mut self, text: &str) -> Vec<IpcRequest> {
        let Some(bot_id) = self.active_bot_id.clone() else {
            return Vec::new();
        };
        let bracketed = self
            .panes
            .get(&bot_id)
            .is_some_and(|p| p.terminal.bracketed_paste_mode());
        let bytes = encode_paste_with_mode(text, bracketed);
        if bytes.is_empty() {
            Vec::new()
        } else {
            vec![IpcRequest::PtyInput { bot_id, bytes }]
        }
    }

    fn handle_resize(&mut self, cols: u16, rows: u16) -> Vec<IpcRequest> {
        self.viewport = (cols.max(1), rows.max(1));
        let (pty_cols, pty_rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
        for pane in self.panes.values_mut() {
            pane.terminal.resize(pty_cols, pty_rows);
        }
        let Some(bot_id) = self.active_bot_id.clone() else {
            return Vec::new();
        };
        vec![IpcRequest::PtyResize {
            bot_id,
            cols: pty_cols,
            rows: pty_rows,
        }]
    }

    fn handle_key(&mut self, key: KeyEvent) -> Vec<IpcRequest> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let ctrl_only = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        let alt_only = key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::CONTROL);

        if (ctrl_only && matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&'q')))
            || key.code == KeyCode::F(10)
        {
            self.should_quit = true;
            return Vec::new();
        }

        if alt_only {
            match key.code {
                KeyCode::Left => return self.cycle_bot(-1),
                KeyCode::Right => return self.cycle_bot(1),
                KeyCode::Char(c @ '1'..='9') => {
                    let idx = (c as usize) - ('1' as usize);
                    return self.select_bot_index(idx);
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'l') => {
                    self.toggle_locale();
                    return Vec::new();
                }
                _ => {}
            }
        }

        let Some(bot_id) = self.active_bot_id.clone() else {
            return Vec::new();
        };
        let Some(input) = to_vt_key_input(key) else {
            return Vec::new();
        };
        let mut encoder = KeyEncoder::new();
        if let Some(pane) = self.panes.get(&bot_id) {
            encoder.sync_from_terminal(&pane.terminal);
        }
        let bytes = encoder.encode(&input);
        if bytes.is_empty() {
            Vec::new()
        } else {
            vec![IpcRequest::PtyInput { bot_id, bytes }]
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) -> Vec<IpcRequest> {
        let pos = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.lang_badge_hit.is_some_and(|rect| rect.contains(pos)) {
                    self.toggle_locale();
                } else if let Some((_, idx)) =
                    self.tab_hits.iter().find(|(rect, _)| rect.contains(pos))
                {
                    return self.select_bot_index(*idx);
                }
            }
            MouseEventKind::ScrollUp if self.pty_area.contains(pos) => {
                self.scroll_active(WHEEL_SCROLL_LINES as isize);
            }
            MouseEventKind::ScrollDown if self.pty_area.contains(pos) => {
                self.scroll_active(-(WHEEL_SCROLL_LINES as isize));
            }
            _ => {}
        }
        Vec::new()
    }

    fn scroll_active(&mut self, delta_from_bottom: isize) {
        let Some(active_id) = self.active_bot_id.as_deref() else {
            return;
        };
        let Some(pane) = self.panes.get_mut(active_id) else {
            return;
        };
        let cur = pane.terminal.scroll_offset() as isize;
        let max = pane.terminal.scrollback_len() as isize;
        let next = (cur + delta_from_bottom).clamp(0, max) as usize;
        pane.terminal.set_scroll_offset(next);
    }

    fn cycle_bot(&mut self, delta: isize) -> Vec<IpcRequest> {
        if self.bots.is_empty() {
            return Vec::new();
        }
        let len = self.bots.len() as isize;
        let current = self
            .active_bot_id
            .as_deref()
            .and_then(|id| self.bots.iter().position(|b| b.id == id))
            .unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(len) as usize;
        self.select_bot_index(next)
    }

    fn select_bot_index(&mut self, idx: usize) -> Vec<IpcRequest> {
        let Some(bot_id) = self.bots.get(idx).map(|b| b.id.clone()) else {
            return Vec::new();
        };
        if self.active_bot_id.as_deref() == Some(bot_id.as_str()) {
            return Vec::new();
        }
        self.active_bot_id = Some(bot_id.clone());
        let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
        vec![IpcRequest::PtyAttach { bot_id, cols, rows }]
    }

    pub(crate) fn pty_size_for(cols: u16, rows: u16) -> (u16, u16) {
        (cols.max(1), rows.saturating_sub(2).max(1))
    }

    pub fn apply_snapshot(&mut self, snapshot: &WorkspaceSnapshot) -> Vec<IpcRequest> {
        self.bots = snapshot.bots.clone();
        self.panes
            .retain(|id, _| self.bots.iter().any(|b| &b.id == id));

        let keep_active = self
            .active_bot_id
            .as_deref()
            .is_some_and(|id| self.bots.iter().any(|b| b.id == id));

        if !keep_active {
            self.active_bot_id = self.bots.first().map(|b| b.id.clone());
            if let Some(bot_id) = self.active_bot_id.clone() {
                let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
                return vec![IpcRequest::PtyAttach { bot_id, cols, rows }];
            }
        }
        Vec::new()
    }

    pub(crate) fn needs_snapshot_refresh(&self, event: &IpcEvent) -> bool {
        matches!(
            event,
            IpcEvent::BotStateChanged { bot_id, state }
                if *state == BotState::Done || !self.bots.iter().any(|b| b.id == *bot_id)
        )
    }

    pub fn apply_event(&mut self, event: IpcEvent) {
        match event {
            IpcEvent::PtySnapshot {
                bot_id,
                cols,
                rows,
                vt_replay,
            } => {
                let mut pane = BotPane::new(cols, rows);
                pane.terminal.feed(&vt_replay);
                self.panes.insert(bot_id, pane);
            }
            IpcEvent::PtyOutput { bot_id, data, .. } => {
                let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
                let pane = self
                    .panes
                    .entry(bot_id)
                    .or_insert_with(|| BotPane::new(cols, rows));
                pane.terminal.feed(&data);
            }
            IpcEvent::BotStateChanged { bot_id, state } => {
                if let Some(bot) = self.bots.iter_mut().find(|b| b.id == bot_id) {
                    bot.state = state;
                }
            }
            IpcEvent::InboxUpdated { .. } | IpcEvent::ChatMessageAdded(_) => {}
        }
    }

    pub fn render(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        self.viewport = (area.width.max(1), area.height.max(1));
        render::render_app(self, frame);
    }
}

fn to_vt_key_input(key: KeyEvent) -> Option<KeyInput> {
    let mut mods = 0u16;
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        mods |= Mods::SHIFT;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        mods |= Mods::CTRL;
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        mods |= Mods::ALT;
    }
    if key.modifiers.contains(KeyModifiers::SUPER) {
        mods |= Mods::SUPER;
    }

    let (vt_key, utf8) = match key.code {
        KeyCode::Char(c) => {
            let mut buf = [0u8; 4];
            (VtKeyCode::Char(c), c.encode_utf8(&mut buf).to_string())
        }
        KeyCode::Enter => (VtKeyCode::Enter, String::new()),
        KeyCode::Backspace => (VtKeyCode::Backspace, String::new()),
        KeyCode::Tab => (VtKeyCode::Tab, String::new()),
        KeyCode::BackTab => {
            mods |= Mods::SHIFT;
            (VtKeyCode::Tab, String::new())
        }
        KeyCode::Esc => (VtKeyCode::Escape, String::new()),
        KeyCode::Up => (VtKeyCode::Up, String::new()),
        KeyCode::Down => (VtKeyCode::Down, String::new()),
        KeyCode::Right => (VtKeyCode::Right, String::new()),
        KeyCode::Left => (VtKeyCode::Left, String::new()),
        KeyCode::Home => (VtKeyCode::Home, String::new()),
        KeyCode::End => (VtKeyCode::End, String::new()),
        KeyCode::PageUp => (VtKeyCode::PageUp, String::new()),
        KeyCode::PageDown => (VtKeyCode::PageDown, String::new()),
        KeyCode::Delete => (VtKeyCode::Delete, String::new()),
        _ => return None,
    };

    let action = match key.kind {
        KeyEventKind::Press => KeyAction::Press,
        KeyEventKind::Repeat => KeyAction::Repeat,
        KeyEventKind::Release => KeyAction::Release,
    };
    Some(KeyInput {
        action,
        key: vt_key,
        mods: Mods(mods),
        utf8,
    })
}
