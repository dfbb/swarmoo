use egui::{
    Align2, Color32, Event, FontFamily, FontId, IMEPurpose, ImeEvent, Key, Pos2, Rect, Sense,
    Stroke, StrokeKind, Ui, Vec2, output::IMEOutput,
};
use swarmoo_core::IpcEvent;
use swarmoo_vt::{
    ClientTerminal, CursorStyle, KeyAction, KeyCode, KeyInput, Mods, RenderFrame, Rgb,
    UnderlineStyle,
};

pub const DEFAULT_MAX_SCROLLBACK: usize = 12_000;

pub struct TerminalCanvasState {
    client: ClientTerminal,
    sel_anchor: Option<(u16, usize)>,
    ime_preedit: Option<String>,
    pub has_focus: bool,
}

#[derive(Debug, Default)]
pub struct TerminalCanvasOutput {
    pub bytes_to_send: Vec<u8>,
    pub resized: Option<(u16, u16)>,
}

impl TerminalCanvasState {
    pub fn new(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        Self {
            client: ClientTerminal::new(cols, rows, max_scrollback),
            sel_anchor: None,
            ime_preedit: None,
            has_focus: false,
        }
    }

    pub fn cols(&self) -> u16 {
        self.client.cols()
    }

    pub fn rows(&self) -> u16 {
        self.client.rows()
    }

    pub fn scrollback_len(&self) -> usize {
        self.client.scrollback_len()
    }

    pub fn scroll_offset(&self) -> usize {
        self.client.scroll_offset()
    }

    pub fn set_scroll_offset(&mut self, offset: usize) {
        self.client.set_scroll_offset(offset);
    }

    pub fn scroll_by(&mut self, delta_lines: isize) {
        self.client.scroll_by(delta_lines);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.client.resize(cols, rows);
    }

    pub fn apply_event(&mut self, event: &IpcEvent) {
        match event {
            IpcEvent::PtySnapshot {
                cols,
                rows,
                vt_replay,
                ..
            }
            | IpcEvent::WorkerSnapshot {
                cols,
                rows,
                vt_replay,
                ..
            } => {
                self.client.apply_snapshot(*cols, *rows, vt_replay);
                self.sel_anchor = None;
            }
            IpcEvent::PtyOutput { data, .. } | IpcEvent::WorkerOutput { data, .. } => {
                self.client.apply_output(data);
            }
            _ => {}
        }
    }

    pub fn begin_selection(&mut self, col: u16, viewport_row: usize) {
        self.sel_anchor = Some((col, viewport_row));
        self.client
            .terminal_mut()
            .set_selection((col, viewport_row), (col, viewport_row));
    }

    pub fn update_selection(&mut self, col: u16, viewport_row: usize) {
        if let Some(anchor) = self.sel_anchor {
            self.client
                .terminal_mut()
                .set_selection(anchor, (col, viewport_row));
        }
    }

    pub fn clear_selection(&mut self) {
        self.sel_anchor = None;
        self.client.terminal_mut().clear_selection();
    }

    pub fn selected_text(&self) -> Option<String> {
        let s = self.client.terminal().selected_text();
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn set_ime_preedit(&mut self, text: &str) {
        if text.is_empty() {
            self.ime_preedit = None;
        } else {
            self.ime_preedit = Some(text.to_string());
        }
    }

    pub fn ime_preedit(&self) -> Option<&str> {
        self.ime_preedit.as_deref()
    }

    pub fn commit_ime(&mut self, text: &str) -> Vec<u8> {
        self.ime_preedit = None;
        text.as_bytes().to_vec()
    }

    pub fn clear_ime(&mut self) {
        self.ime_preedit = None;
    }

    pub fn encode_ctrl_c(&self) -> Vec<u8> {
        vec![0x03]
    }

    pub fn encode_key(&mut self, input: &KeyInput) -> Vec<u8> {
        self.client.encode_key(input)
    }

    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        self.client.encode_paste(text)
    }

    pub fn render_frame(&mut self) -> RenderFrame {
        self.client.render_frame()
    }
}

fn to_color32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

fn map_egui_key(key: Key) -> Option<KeyCode> {
    match key {
        Key::Enter => Some(KeyCode::Enter),
        Key::Backspace => Some(KeyCode::Backspace),
        Key::Tab => Some(KeyCode::Tab),
        Key::Escape => Some(KeyCode::Escape),
        Key::ArrowUp => Some(KeyCode::Up),
        Key::ArrowDown => Some(KeyCode::Down),
        Key::ArrowRight => Some(KeyCode::Right),
        Key::ArrowLeft => Some(KeyCode::Left),
        Key::Home => Some(KeyCode::Home),
        Key::End => Some(KeyCode::End),
        Key::PageUp => Some(KeyCode::PageUp),
        Key::PageDown => Some(KeyCode::PageDown),
        Key::Delete => Some(KeyCode::Delete),
        Key::Space => Some(KeyCode::Char(' ')),
        Key::A => Some(KeyCode::Char('a')),
        Key::B => Some(KeyCode::Char('b')),
        Key::C => Some(KeyCode::Char('c')),
        Key::D => Some(KeyCode::Char('d')),
        Key::E => Some(KeyCode::Char('e')),
        Key::F => Some(KeyCode::Char('f')),
        Key::G => Some(KeyCode::Char('g')),
        Key::H => Some(KeyCode::Char('h')),
        Key::I => Some(KeyCode::Char('i')),
        Key::J => Some(KeyCode::Char('j')),
        Key::K => Some(KeyCode::Char('k')),
        Key::L => Some(KeyCode::Char('l')),
        Key::M => Some(KeyCode::Char('m')),
        Key::N => Some(KeyCode::Char('n')),
        Key::O => Some(KeyCode::Char('o')),
        Key::P => Some(KeyCode::Char('p')),
        Key::Q => Some(KeyCode::Char('q')),
        Key::R => Some(KeyCode::Char('r')),
        Key::S => Some(KeyCode::Char('s')),
        Key::T => Some(KeyCode::Char('t')),
        Key::U => Some(KeyCode::Char('u')),
        Key::V => Some(KeyCode::Char('v')),
        Key::W => Some(KeyCode::Char('w')),
        Key::X => Some(KeyCode::Char('x')),
        Key::Y => Some(KeyCode::Char('y')),
        Key::Z => Some(KeyCode::Char('z')),
        _ => None,
    }
}

pub fn render_terminal_canvas(
    ui: &mut Ui,
    state: &mut TerminalCanvasState,
    font_size: f32,
) -> TerminalCanvasOutput {
    let mut output = TerminalCanvasOutput::default();
    let avail = ui.available_size().max(Vec2::new(160.0, 120.0));
    let (rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());

    if response.clicked() {
        response.request_focus();
    }
    state.has_focus = response.has_focus();

    let mono_regular = FontId::new(font_size, FontFamily::Monospace);
    let mono_bold = FontId::new(font_size, FontFamily::Name("jetbrains_bold".into()));
    let measured_w = ui.fonts_mut(|f| f.glyph_width(&mono_regular, 'M'));
    let cell_w = if measured_w > 3.0 {
        measured_w
    } else {
        (font_size * 0.60).max(6.0)
    };
    let cell_h = (font_size * 1.35).max(10.0);
    let pad_x = if rect.width() > 32.0 { 8.0 } else { 0.0 };
    let pad_y = if rect.height() > 24.0 { 4.0 } else { 0.0 };
    let inner = rect.shrink2(Vec2::new(pad_x, pad_y));
    let target_cols = ((inner.width() / cell_w).floor() as u16).max(20);
    let target_rows = ((inner.height() / cell_h).floor() as u16).max(4);
    if target_cols != state.cols() || target_rows != state.rows() {
        state.resize(target_cols, target_rows);
        output.resized = Some((target_cols, target_rows));
    }

    // Mouse wheel scrollback.
    if response.hovered() {
        let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll_y.abs() > 1.0 {
            let lines = (scroll_y / cell_h).round() as isize;
            if lines != 0 {
                state.scroll_by(lines);
            }
        }
    }

    // Drag selection.
    if response.drag_started()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let col = (((pos.x - inner.min.x) / cell_w).floor() as i32).max(0) as u16;
        let row = (((pos.y - inner.min.y) / cell_h).floor() as i32).max(0) as usize;
        state.begin_selection(col.min(state.cols().saturating_sub(1)), row);
    }
    if response.dragged()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let col = (((pos.x - inner.min.x) / cell_w).floor() as i32).max(0) as u16;
        let row = (((pos.y - inner.min.y) / cell_h).floor() as i32).max(0) as usize;
        state.update_selection(col.min(state.cols().saturating_sub(1)), row);
    }

    // Keyboard, paste, and IME input when focused.
    if state.has_focus {
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            match ev {
                Event::Paste(text) => {
                    output.bytes_to_send.extend_from_slice(&state.encode_paste(&text));
                }
                Event::Text(text) => {
                    output.bytes_to_send.extend_from_slice(text.as_bytes());
                }
                Event::Ime(ImeEvent::Preedit { text, .. }) => {
                    state.set_ime_preedit(&text);
                }
                Event::Ime(ImeEvent::Commit(text)) => {
                    output.bytes_to_send.extend_from_slice(&state.commit_ime(&text));
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    repeat,
                    ..
                } => {
                    // Cmd+C copies selected terminal text on macOS without interrupting PTY.
                    if modifiers.command && key == Key::C {
                        if let Some(sel) = state.selected_text() {
                            ui.ctx().copy_text(sel);
                        }
                        continue;
                    }
                    // Let macOS Cmd shortcuts (Cmd+V paste, Cmd+Q quit, etc.) pass through.
                    if modifiers.command {
                        continue;
                    }
                    // Direct Ctrl+C hard interrupt bypasses queuing.
                    if modifiers.ctrl && !modifiers.shift && key == Key::C {
                        output.bytes_to_send.extend_from_slice(&state.encode_ctrl_c());
                        continue;
                    }
                    let Some(code) = map_egui_key(key) else {
                        continue;
                    };
                    let mut mods = 0u16;
                    if modifiers.shift {
                        mods |= Mods::SHIFT;
                    }
                    if modifiers.ctrl {
                        mods |= Mods::CTRL;
                    }
                    if modifiers.alt {
                        mods |= Mods::ALT;
                    }
                    let should_encode = modifiers.ctrl
                        || modifiers.alt
                        || !matches!(code, KeyCode::Char(_));
                    if should_encode {
                        let encoded = state.encode_key(&KeyInput {
                            action: if repeat {
                                KeyAction::Repeat
                            } else {
                                KeyAction::Press
                            },
                            key: code,
                            mods: Mods(mods),
                            utf8: String::new(),
                        });
                        output.bytes_to_send.extend_from_slice(&encoded);
                    }
                }
                _ => {}
            }
        }
    }

    let frame = state.render_frame();
    let painter = ui.painter_at(rect);
    let default_bg = to_color32(frame.default_bg);
    let default_fg = to_color32(frame.default_fg);
    painter.rect_filled(rect, 4.0, default_bg);
    if state.has_focus {
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.5, Color32::from_rgb(59, 130, 246)),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, Color32::from_rgb(43, 53, 72)),
            StrokeKind::Inside,
        );
    }

    for row in &frame.rows_data {
        let y = inner.min.y + row.y as f32 * cell_h;
        for (col_idx, cell) in row.cells.iter().enumerate() {
            if cell.cell_span == 0 {
                continue;
            }
            let x = inner.min.x + col_idx as f32 * cell_w;
            let span_w = cell_w * cell.cell_span as f32;
            let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(span_w, cell_h));

            let mut fg = to_color32(cell.fg);
            let mut bg = cell.bg.map(to_color32);
            if cell.flags.inverse || cell.flags.selected {
                let prev_fg = fg;
                fg = bg.unwrap_or(default_bg);
                bg = Some(if cell.flags.selected {
                    Color32::from_rgb(56, 118, 176)
                } else {
                    prev_fg
                });
            }
            if let Some(bg_col) = bg {
                painter.rect_filled(cell_rect, 0.0, bg_col);
            }
            if !cell.grapheme.is_empty() && !cell.flags.invisible {
                let text: String = cell.grapheme.iter().collect();
                let font = if cell.flags.bold {
                    mono_bold.clone()
                } else {
                    mono_regular.clone()
                };
                if cell.flags.faint {
                    fg = fg.linear_multiply(0.65);
                }
                painter.text(
                    Pos2::new(x, y + cell_h * 0.5),
                    Align2::LEFT_CENTER,
                    text,
                    font,
                    fg,
                );
            }
            if cell.flags.underline != UnderlineStyle::None {
                let ul = cell.underline_color.map(to_color32).unwrap_or(fg);
                painter.line_segment(
                    [
                        Pos2::new(x, y + cell_h - 1.5),
                        Pos2::new(x + span_w, y + cell_h - 1.5),
                    ],
                    Stroke::new(1.0, ul),
                );
            }
            if cell.flags.strikethrough {
                painter.line_segment(
                    [
                        Pos2::new(x, y + cell_h * 0.52),
                        Pos2::new(x + span_w, y + cell_h * 0.52),
                    ],
                    Stroke::new(1.0, fg),
                );
            }
        }
    }

    // Cursor + IME composition preview overlay.
    let cursor_x = inner.min.x + frame.cursor.col as f32 * cell_w;
    let cursor_y = inner.min.y + frame.cursor.row as f32 * cell_h;
    let cursor_rect = Rect::from_min_size(Pos2::new(cursor_x, cursor_y), Vec2::new(cell_w, cell_h));
    if frame.cursor.visible && frame.cursor.viewport_visible {
        let cursor_col = frame.cursor_color.map(to_color32).unwrap_or(default_fg);
        match frame.cursor.style {
            CursorStyle::Block => painter.rect_filled(
                cursor_rect,
                0.0,
                cursor_col.linear_multiply(0.45),
            ),
            CursorStyle::BlockHollow => painter.rect_stroke(
                cursor_rect,
                0.0,
                Stroke::new(1.0, cursor_col),
                StrokeKind::Inside,
            ),
            CursorStyle::Bar => painter.rect_filled(
                Rect::from_min_size(cursor_rect.min, Vec2::new(2.0, cell_h)),
                0.0,
                cursor_col,
            ),
            CursorStyle::Underline => painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(cursor_rect.min.x, cursor_rect.max.y - 2.0),
                    Vec2::new(cell_w, 2.0),
                ),
                0.0,
                cursor_col,
            ),
        };
    }

    if let Some(preedit) = state.ime_preedit() {
        let w = (preedit.chars().count() as f32 * cell_w + 8.0).max(cell_w * 2.0);
        let ime_rect = Rect::from_min_size(Pos2::new(cursor_x, cursor_y), Vec2::new(w, cell_h));
        painter.rect_filled(ime_rect, 2.0, Color32::from_rgb(38, 52, 74));
        painter.rect_stroke(
            ime_rect,
            2.0,
            Stroke::new(1.0, Color32::from_rgb(108, 206, 255)),
            StrokeKind::Inside,
        );
        painter.text(
            Pos2::new(cursor_x + 4.0, cursor_y + cell_h * 0.5),
            Align2::LEFT_CENTER,
            preedit,
            mono_regular,
            Color32::WHITE,
        );
    }

    if state.has_focus {
        ui.ctx().output_mut(|o| {
            o.ime = Some(IMEOutput {
                purpose: IMEPurpose::Normal,
                rect: inner,
                cursor_rect,
                should_interrupt_composition: false,
            });
        });
    }

    output
}
