use crate::input::{KeyEncoder, KeyInput, encode_paste_with_mode};
use crate::render::RenderFrame;
use crate::vte_backend::Terminal;

/// Shared client-side terminal replica used by both `swarmoo-gui` and `swarmoo-tui`.
/// Enforces identical `PtySnapshot` rebuild, `PtyOutput` feeding, scrollback clamping,
/// paste bracketing, and `KeyEncoder` synchronization semantics across frontends.
pub struct ClientTerminal {
    term: Terminal,
    max_scrollback: usize,
    key_encoder: KeyEncoder,
}

impl ClientTerminal {
    pub fn new(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            term: Terminal::new(cols, rows, max_scrollback),
            max_scrollback,
            key_encoder: KeyEncoder::new(),
        }
    }

    pub fn cols(&self) -> u16 {
        self.term.cols()
    }

    pub fn rows(&self) -> u16 {
        self.term.rows()
    }

    pub fn scrollback_len(&self) -> usize {
        self.term.scrollback_len()
    }

    pub fn scroll_offset(&self) -> usize {
        self.term.scroll_offset()
    }

    pub fn set_scroll_offset(&mut self, offset: usize) {
        self.term.set_scroll_offset(offset);
    }

    pub fn scroll_by(&mut self, delta_lines: isize) {
        let cur = self.term.scroll_offset() as isize;
        let max = self.term.scrollback_len() as isize;
        let next = (cur + delta_lines).clamp(0, max) as usize;
        self.term.set_scroll_offset(next);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols != self.term.cols() || rows != self.term.rows() {
            self.term.resize(cols, rows);
        }
    }

    /// Rebuilds the local replica from a daemon `PtySnapshot` replay, resetting
    /// scroll offset and selection and re-syncing `KeyEncoder` mode flags.
    pub fn apply_snapshot(&mut self, cols: u16, rows: u16, vt_replay: &[u8]) {
        let mut fresh = Terminal::new(cols.max(1), rows.max(1), self.max_scrollback);
        fresh.feed(vt_replay);
        fresh.set_scroll_offset(0);
        self.term = fresh;
        self.key_encoder.sync_from_terminal(&self.term);
    }

    /// Feeds incremental daemon `PtyOutput` bytes and keeps `KeyEncoder` synchronized.
    pub fn apply_output(&mut self, data: &[u8]) {
        self.term.feed(data);
        self.key_encoder.sync_from_terminal(&self.term);
    }

    pub fn encode_key(&self, input: &KeyInput) -> Vec<u8> {
        self.key_encoder.encode(input)
    }

    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        encode_paste_with_mode(text, self.term.bracketed_paste_mode())
    }

    pub fn render_frame(&mut self) -> RenderFrame {
        self.term.render_frame()
    }

    pub fn terminal(&self) -> &Terminal {
        &self.term
    }

    pub fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.term
    }
}
