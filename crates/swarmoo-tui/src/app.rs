use std::collections::HashMap;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use swarmoo_core::{
    AuditLayer, Bot, BotState, IpcEvent, IpcRequest, IpcResponse, Locale, MilestoneRecord,
    MilestoneStatus, OrchestrationRunSummary, SwarmBusMessage, WorkerRunRecord, WorkspaceSnapshot,
};
use swarmoo_vt::{ClientTerminal, KeyAction, KeyCode as VtKeyCode, KeyInput, Mods};

use crate::render;

pub(crate) const MAX_SCROLLBACK: usize = 10_000;
const WHEEL_SCROLL_LINES: usize = 3;

pub(crate) struct BotPane {
    pub client: ClientTerminal,
}

impl BotPane {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            client: ClientTerminal::new(cols, rows, MAX_SCROLLBACK),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrchAuditRow {
    pub milestone_scope: String,
    pub layer: AuditLayer,
    pub attempt: u32,
    pub approved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TabTarget {
    Bot(String),
    WorkerRun(String),
    Orchestration(String),
}

pub struct TuiApp {
    pub(crate) viewport: (u16, u16),
    pub(crate) locale: Locale,
    pub(crate) bots: Vec<Bot>,
    pub(crate) runs: Vec<WorkerRunRecord>,
    pub(crate) orchestrations: Vec<OrchestrationRunSummary>,
    pub(crate) active_bot_id: Option<String>,
    pub(crate) active_run_id: Option<String>,
    pub(crate) active_orchestration_id: Option<String>,
    pub(crate) panes: HashMap<String, BotPane>,
    pub(crate) worker_panes: HashMap<String, BotPane>,
    pub(crate) orch_milestones: HashMap<String, Vec<MilestoneRecord>>,
    pub(crate) orch_audits: HashMap<String, Vec<OrchAuditRow>>,
    pub(crate) orch_bus: HashMap<String, Vec<SwarmBusMessage>>,
    pub(crate) tab_hits: Vec<(Rect, TabTarget)>,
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
            runs: Vec::new(),
            orchestrations: Vec::new(),
            active_bot_id: None,
            active_run_id: None,
            active_orchestration_id: None,
            panes: HashMap::new(),
            worker_panes: HashMap::new(),
            orch_milestones: HashMap::new(),
            orch_audits: HashMap::new(),
            orch_bus: HashMap::new(),
            tab_hits: Vec::new(),
            lang_badge_hit: None,
            pty_area: Rect::default(),
            should_quit: false,
        }
    }

    pub fn active_bot_id(&self) -> Option<&str> {
        self.active_bot_id.as_deref()
    }

    pub fn active_run_id(&self) -> Option<&str> {
        self.active_run_id.as_deref()
    }

    pub fn active_orchestration_id(&self) -> Option<&str> {
        self.active_orchestration_id.as_deref()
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
        // Worker Run terminal panes are strictly read-only.
        let Some(bot_id) = self.active_bot_id.clone() else {
            return Vec::new();
        };
        let bytes = self
            .panes
            .get(&bot_id)
            .map(|p| p.client.encode_paste(text))
            .unwrap_or_else(|| text.as_bytes().to_vec());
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
            pane.client.resize(pty_cols, pty_rows);
        }
        for pane in self.worker_panes.values_mut() {
            pane.client.resize(pty_cols, pty_rows);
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
                KeyCode::Left => return self.cycle_tab(-1),
                KeyCode::Right => return self.cycle_tab(1),
                KeyCode::Char(c @ '1'..='9') => {
                    let idx = (c as usize) - ('1' as usize);
                    return self.select_tab_index(idx);
                }
                KeyCode::Char(c) if c.eq_ignore_ascii_case(&'l') => {
                    self.toggle_locale();
                    return Vec::new();
                }
                _ => {}
            }
        }

        // Ignore interactive input when inspecting a read-only Worker Run.
        let Some(bot_id) = self.active_bot_id.clone() else {
            return Vec::new();
        };
        let Some(input) = to_vt_key_input(key) else {
            return Vec::new();
        };
        let bytes = self
            .panes
            .get(&bot_id)
            .map(|pane| pane.client.encode_key(&input))
            .unwrap_or_else(|| swarmoo_vt::KeyEncoder::new().encode(&input));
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
                } else if let Some((_, target)) =
                    self.tab_hits.iter().find(|(rect, _)| rect.contains(pos))
                {
                    let target = target.clone();
                    return self.select_tab(target);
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
        if let Some(active_id) = self.active_bot_id.as_deref()
            && let Some(pane) = self.panes.get_mut(active_id)
        {
            pane.client.scroll_by(delta_from_bottom);
        } else if let Some(run_id) = self.active_run_id.as_deref()
            && let Some(pane) = self.worker_panes.get_mut(run_id)
        {
            pane.client.scroll_by(delta_from_bottom);
        }
    }

    fn all_targets(&self) -> Vec<TabTarget> {
        let mut out =
            Vec::with_capacity(self.bots.len() + self.runs.len() + self.orchestrations.len());
        for bot in &self.bots {
            out.push(TabTarget::Bot(bot.id.clone()));
        }
        for run in &self.runs {
            out.push(TabTarget::WorkerRun(run.id.clone()));
        }
        for orch in &self.orchestrations {
            out.push(TabTarget::Orchestration(orch.id.clone()));
        }
        out
    }

    fn cycle_tab(&mut self, delta: isize) -> Vec<IpcRequest> {
        let targets = self.all_targets();
        if targets.is_empty() {
            return Vec::new();
        }
        let current = self
            .active_bot_id
            .as_deref()
            .map(|id| TabTarget::Bot(id.to_string()))
            .or_else(|| {
                self.active_run_id
                    .as_deref()
                    .map(|id| TabTarget::WorkerRun(id.to_string()))
            })
            .or_else(|| {
                self.active_orchestration_id
                    .as_deref()
                    .map(|id| TabTarget::Orchestration(id.to_string()))
            });
        let cur_idx = current
            .as_ref()
            .and_then(|t| targets.iter().position(|x| x == t))
            .unwrap_or(0) as isize;
        let next = (cur_idx + delta).rem_euclid(targets.len() as isize) as usize;
        self.select_tab(targets[next].clone())
    }

    fn select_tab_index(&mut self, idx: usize) -> Vec<IpcRequest> {
        let targets = self.all_targets();
        let Some(target) = targets.get(idx).cloned() else {
            return Vec::new();
        };
        self.select_tab(target)
    }

    fn select_tab(&mut self, target: TabTarget) -> Vec<IpcRequest> {
        let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
        match target {
            TabTarget::Bot(bot_id) => {
                if self.active_bot_id.as_deref() == Some(bot_id.as_str())
                    && self.active_run_id.is_none()
                    && self.active_orchestration_id.is_none()
                {
                    return Vec::new();
                }
                self.active_bot_id = Some(bot_id.clone());
                self.active_run_id = None;
                self.active_orchestration_id = None;
                vec![IpcRequest::PtyAttach { bot_id, cols, rows }]
            }
            TabTarget::WorkerRun(run_id) => {
                if self.active_run_id.as_deref() == Some(run_id.as_str())
                    && self.active_bot_id.is_none()
                    && self.active_orchestration_id.is_none()
                {
                    return Vec::new();
                }
                self.active_bot_id = None;
                self.active_run_id = Some(run_id.clone());
                self.active_orchestration_id = None;
                vec![IpcRequest::WorkerTerminalAttach { run_id, cols, rows }]
            }
            TabTarget::Orchestration(run_id) => {
                if self.active_orchestration_id.as_deref() == Some(run_id.as_str())
                    && self.active_bot_id.is_none()
                    && self.active_run_id.is_none()
                {
                    return Vec::new();
                }
                self.active_bot_id = None;
                self.active_run_id = None;
                self.active_orchestration_id = Some(run_id.clone());
                vec![
                    IpcRequest::OrchestrationGet {
                        run_id: run_id.clone(),
                    },
                    IpcRequest::SwarmBusRead {
                        run_id,
                        channel: None,
                        since_seq: None,
                        limit: Some(50),
                        mention_target: None,
                    },
                ]
            }
        }
    }

    pub(crate) fn pty_size_for(cols: u16, rows: u16) -> (u16, u16) {
        (cols.max(1), rows.saturating_sub(2).max(1))
    }

    pub fn apply_snapshot(&mut self, snapshot: &WorkspaceSnapshot) -> Vec<IpcRequest> {
        self.bots = snapshot.bots.clone();
        self.runs = snapshot.active_runs.clone();
        self.orchestrations = snapshot.orchestrations.clone();
        self.panes
            .retain(|id, _| self.bots.iter().any(|b| &b.id == id));
        self.worker_panes
            .retain(|id, _| self.runs.iter().any(|r| &r.id == id));
        self.orch_milestones
            .retain(|id, _| self.orchestrations.iter().any(|o| &o.id == id));
        self.orch_audits
            .retain(|id, _| self.orchestrations.iter().any(|o| &o.id == id));
        self.orch_bus
            .retain(|id, _| self.orchestrations.iter().any(|o| &o.id == id));

        let keep_bot = self
            .active_bot_id
            .as_deref()
            .is_some_and(|id| self.bots.iter().any(|b| b.id == id));
        let keep_run = self
            .active_run_id
            .as_deref()
            .is_some_and(|id| self.runs.iter().any(|r| r.id == id));
        let keep_orch = self
            .active_orchestration_id
            .as_deref()
            .is_some_and(|id| self.orchestrations.iter().any(|o| o.id == id));

        if !keep_bot && !keep_run && !keep_orch {
            let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
            if let Some(bot_id) = self.bots.first().map(|b| b.id.clone()) {
                self.active_bot_id = Some(bot_id.clone());
                self.active_run_id = None;
                self.active_orchestration_id = None;
                return vec![IpcRequest::PtyAttach { bot_id, cols, rows }];
            }
            if let Some(run_id) = self.runs.first().map(|r| r.id.clone()) {
                self.active_bot_id = None;
                self.active_run_id = Some(run_id.clone());
                self.active_orchestration_id = None;
                return vec![IpcRequest::WorkerTerminalAttach { run_id, cols, rows }];
            }
            if let Some(orch_id) = self.orchestrations.first().map(|o| o.id.clone()) {
                self.active_bot_id = None;
                self.active_run_id = None;
                self.active_orchestration_id = Some(orch_id.clone());
                return vec![
                    IpcRequest::OrchestrationGet {
                        run_id: orch_id.clone(),
                    },
                    IpcRequest::SwarmBusRead {
                        run_id: orch_id,
                        channel: None,
                        since_seq: None,
                        limit: Some(50),
                        mention_target: None,
                    },
                ];
            }
            self.active_bot_id = None;
            self.active_run_id = None;
            self.active_orchestration_id = None;
        }
        Vec::new()
    }

    pub fn apply_response(&mut self, request: &IpcRequest, response: IpcResponse) {
        match response {
            IpcResponse::OrchestrationRun(detail) => {
                let id = detail.summary.id.clone();
                if let Some(existing) = self.orchestrations.iter_mut().find(|o| o.id == id) {
                    *existing = detail.summary;
                } else {
                    self.orchestrations.push(detail.summary);
                }
                self.orch_milestones.insert(id.clone(), detail.milestones);
                let mut rows = Vec::new();
                for v in detail.audit_verdicts {
                    if !v.superseded {
                        rows.push(OrchAuditRow {
                            milestone_scope: v.milestone_scope,
                            layer: v.layer,
                            attempt: v.audit_attempt,
                            approved: v.approved,
                        });
                    }
                }
                self.orch_audits.insert(id, rows);
            }
            IpcResponse::SwarmBusMessages(msgs) => {
                if let IpcRequest::SwarmBusRead { run_id, .. } = request {
                    let list = self.orch_bus.entry(run_id.clone()).or_default();
                    for msg in msgs {
                        if let Some(existing) = list.iter_mut().find(|m| m.seq == msg.seq) {
                            *existing = msg;
                        } else {
                            list.push(msg);
                        }
                    }
                    list.sort_by_key(|m| m.seq);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn needs_snapshot_refresh(&self, event: &IpcEvent) -> bool {
        matches!(
            event,
            IpcEvent::WorkspaceChanged
        ) || matches!(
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
                let pane = self
                    .panes
                    .entry(bot_id)
                    .or_insert_with(|| BotPane::new(cols, rows));
                pane.client.apply_snapshot(cols, rows, &vt_replay);
            }
            IpcEvent::PtyOutput { bot_id, data, .. } => {
                let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
                let pane = self
                    .panes
                    .entry(bot_id)
                    .or_insert_with(|| BotPane::new(cols, rows));
                pane.client.apply_output(&data);
            }
            IpcEvent::BotStateChanged { bot_id, state } => {
                if let Some(bot) = self.bots.iter_mut().find(|b| b.id == bot_id) {
                    bot.state = state;
                }
            }
            IpcEvent::WorkerRunUpdated(run) => {
                if let Some(existing) = self.runs.iter_mut().find(|r| r.id == run.id) {
                    *existing = run;
                } else {
                    self.runs.push(run);
                }
            }
            IpcEvent::WorkerSnapshot {
                run_id,
                cols,
                rows,
                vt_replay,
                ..
            } => {
                let pane = self
                    .worker_panes
                    .entry(run_id)
                    .or_insert_with(|| BotPane::new(cols, rows));
                pane.client.apply_snapshot(cols, rows, &vt_replay);
            }
            IpcEvent::WorkerOutput { run_id, data, .. } => {
                let (cols, rows) = Self::pty_size_for(self.viewport.0, self.viewport.1);
                let pane = self
                    .worker_panes
                    .entry(run_id)
                    .or_insert_with(|| BotPane::new(cols, rows));
                pane.client.apply_output(&data);
            }
            IpcEvent::OrchestrationUpdated(summary) => {
                if let Some(existing) = self.orchestrations.iter_mut().find(|o| o.id == summary.id)
                {
                    *existing = summary;
                } else {
                    self.orchestrations.push(summary);
                }
            }
            IpcEvent::OrchestrationMilestoneUpdated { run_id, milestone } => {
                let list = self.orch_milestones.entry(run_id.clone()).or_default();
                if let Some(existing) = list.iter_mut().find(|m| m.id == milestone.id) {
                    *existing = milestone;
                } else {
                    list.push(milestone);
                    list.sort_by(|a, b| (a.seq_order, &a.id).cmp(&(b.seq_order, &b.id)));
                }
                let done = list
                    .iter()
                    .filter(|m| m.status == MilestoneStatus::Completed)
                    .count() as u32;
                let total = list.len() as u32;
                if let Some(sum) = self.orchestrations.iter_mut().find(|o| o.id == run_id) {
                    sum.milestones_completed = done;
                    sum.milestones_total = sum.milestones_total.max(total);
                }
            }
            IpcEvent::OrchestrationGenerationRotated {
                run_id, generation, ..
            } => {
                if let Some(sum) = self.orchestrations.iter_mut().find(|o| o.id == run_id) {
                    sum.current_generation = generation;
                }
            }
            IpcEvent::OrchestrationAuditRecorded {
                run_id,
                milestone_scope,
                layer,
                attempt,
                approved,
            } => {
                let list = self.orch_audits.entry(run_id).or_default();
                if let Some(existing) = list
                    .iter_mut()
                    .find(|a| a.milestone_scope == milestone_scope && a.layer == layer)
                {
                    if attempt >= existing.attempt {
                        existing.attempt = attempt;
                        existing.approved = approved;
                    }
                } else {
                    list.push(OrchAuditRow {
                        milestone_scope,
                        layer,
                        attempt,
                        approved,
                    });
                }
            }
            IpcEvent::SwarmBusMessageAdded(msg) => {
                let list = self.orch_bus.entry(msg.run_id.clone()).or_default();
                if let Some(existing) = list.iter_mut().find(|m| m.seq == msg.seq) {
                    *existing = msg;
                } else {
                    list.push(msg);
                    list.sort_by_key(|m| m.seq);
                }
            }
            IpcEvent::InboxUpdated { .. }
            | IpcEvent::ChatMessageAdded(_)
            | IpcEvent::TaskUpdated(_)
            | IpcEvent::SchedulerNotice { .. }
            | IpcEvent::WorkspaceChanged => {}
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
