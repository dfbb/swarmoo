use std::collections::VecDeque;
use std::fmt::Write as _;

use smallvec::SmallVec;
use unicode_width::UnicodeWidthChar;
use vte::{Params, Parser, Perform};

use crate::Rgb;
use crate::input::default_palette_256;
use crate::render::{
    CellFlags, CursorRenderState, CursorStyle, RenderCell, RenderDirty, RenderFrame, RenderRow,
    UnderlineStyle,
};

const DEFAULT_FG: Rgb = Rgb::new(229, 229, 229);
const DEFAULT_BG: Rgb = Rgb::new(24, 24, 28);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OscEvent {
    Title(String),
    Cwd(String),
    Notification(String),
    SemanticPrompt(String),
}

#[derive(Debug, Clone)]
struct Cell {
    ch: char,
    span: u8,
    fg: Rgb,
    bg: Option<Rgb>,
    flags: CellFlags,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            span: 1,
            fg: DEFAULT_FG,
            bg: None,
            flags: CellFlags::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct Line {
    cells: Vec<Cell>,
}

impl Line {
    fn blank(cols: usize) -> Self {
        Self {
            cells: vec![Cell::default(); cols],
        }
    }

    fn resize(&mut self, cols: usize) {
        self.cells.resize(cols, Cell::default());
    }
}

#[derive(Debug, Clone)]
struct SavedCursor {
    col: usize,
    row: usize,
    pending_wrap: bool,
    fg: Rgb,
    bg: Option<Rgb>,
    flags: CellFlags,
}

struct GridState {
    cols: usize,
    rows: usize,
    max_scrollback: usize,
    scrollback: VecDeque<Line>,
    committed_scrollback_chars: usize,
    active: Vec<Line>,
    alt: Option<Vec<Line>>,
    saved_primary_cursor: Option<SavedCursor>,
    scroll_top: usize,
    scroll_bottom: usize,
    col: usize,
    row: usize,
    pending_wrap: bool,
    saved_cursor: SavedCursor,
    cursor_visible: bool,
    cursor_style: CursorStyle,
    cursor_blinking: bool,
    fg: Rgb,
    bg: Option<Rgb>,
    flags: CellFlags,
    palette: [Rgb; 256],
    app_cursor: bool,
    bracketed_paste: bool,
    mouse_tracking: bool,
    mouse_sgr: bool,
    title: String,
    osc_events: Vec<OscEvent>,
    responses: Vec<Vec<u8>>,
    dirty_full: bool,
    dirty_rows: Vec<bool>,
}

impl GridState {
    fn new(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        let cols_n = (cols.max(1)) as usize;
        let rows_n = (rows.max(1)) as usize;
        let saved = SavedCursor {
            col: 0,
            row: 0,
            pending_wrap: false,
            fg: DEFAULT_FG,
            bg: None,
            flags: CellFlags::default(),
        };
        Self {
            cols: cols_n,
            rows: rows_n,
            max_scrollback,
            scrollback: VecDeque::new(),
            committed_scrollback_chars: 0,
            active: (0..rows_n).map(|_| Line::blank(cols_n)).collect(),
            alt: None,
            saved_primary_cursor: None,
            scroll_top: 0,
            scroll_bottom: rows_n - 1,
            col: 0,
            row: 0,
            pending_wrap: false,
            saved_cursor: saved,
            cursor_visible: true,
            cursor_style: CursorStyle::Block,
            cursor_blinking: false,
            fg: DEFAULT_FG,
            bg: None,
            flags: CellFlags::default(),
            palette: default_palette_256(),
            app_cursor: false,
            bracketed_paste: false,
            mouse_tracking: false,
            mouse_sgr: false,
            title: String::new(),
            osc_events: Vec::new(),
            responses: Vec::new(),
            dirty_full: true,
            dirty_rows: vec![true; rows_n],
        }
    }

    fn mark_all_dirty(&mut self) {
        self.dirty_full = true;
        self.dirty_rows.fill(true);
    }

    fn mark_row_dirty(&mut self, row: usize) {
        if let Some(slot) = self.dirty_rows.get_mut(row) {
            *slot = true;
        }
    }

    fn total_lines(&self) -> usize {
        if self.alt.is_some() {
            self.rows
        } else {
            self.scrollback.len() + self.rows
        }
    }

    fn line_at(&self, abs_row: usize) -> Option<&Line> {
        if self.alt.is_some() {
            self.active.get(abs_row)
        } else if abs_row < self.scrollback.len() {
            self.scrollback.get(abs_row)
        } else {
            self.active.get(abs_row - self.scrollback.len())
        }
    }

    fn blank_cell(&self) -> Cell {
        Cell {
            ch: ' ',
            span: 1,
            fg: self.fg,
            bg: self.bg,
            flags: CellFlags::default(),
        }
    }

    fn push_scrollback(&mut self, line: Line) {
        if self.alt.is_some() {
            return;
        }
        let end = line
            .cells
            .iter()
            .rposition(|c| c.ch != ' ')
            .map_or(0, |i| i + 1);
        let chars = line.cells[..end]
            .iter()
            .filter(|c| c.span > 0)
            .count();
        self.committed_scrollback_chars = self.committed_scrollback_chars.saturating_add(chars);
        if self.max_scrollback == 0 {
            return;
        }
        if self.scrollback.len() == self.max_scrollback {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(line);
    }

    fn scroll_up_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let span = bottom - top + 1;
        let n = count.min(span);
        for _ in 0..n {
            let removed = self.active.remove(top);
            if top == 0 {
                self.push_scrollback(removed);
            }
            self.active.insert(bottom, Line::blank(self.cols));
        }
        self.mark_all_dirty();
    }

    fn scroll_down_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let span = bottom - top + 1;
        let n = count.min(span);
        for _ in 0..n {
            self.active.remove(bottom);
            self.active.insert(top, Line::blank(self.cols));
        }
        self.mark_all_dirty();
    }

    fn line_feed(&mut self) {
        self.pending_wrap = false;
        if self.row == self.scroll_bottom {
            self.scroll_up_region(1);
        } else if self.row + 1 < self.rows {
            self.row += 1;
        }
    }

    fn put_char(&mut self, ch: char) {
        let width = ch.width().unwrap_or(0);
        if width == 0 {
            return;
        }
        if self.pending_wrap {
            self.col = 0;
            self.line_feed();
        }
        if width == 2 && self.col + 1 >= self.cols {
            self.col = 0;
            self.line_feed();
        }
        let row = self.row;
        let col = self.col;
        let cell = Cell {
            ch,
            span: width as u8,
            fg: self.fg,
            bg: self.bg,
            flags: self.flags,
        };
        if let Some(line) = self.active.get_mut(row) {
            if col < line.cells.len() {
                line.cells[col] = cell;
            }
            if width == 2 && col + 1 < line.cells.len() {
                line.cells[col + 1] = Cell {
                    ch: ' ',
                    span: 0,
                    fg: self.fg,
                    bg: self.bg,
                    flags: self.flags,
                };
            }
        }
        self.mark_row_dirty(row);
        if col + width >= self.cols {
            self.col = self.cols.saturating_sub(1);
            self.pending_wrap = true;
        } else {
            self.col = col + width;
        }
    }

    fn apply_sgr(&mut self, params: &Params) {
        if params.is_empty() {
            self.reset_sgr();
            return;
        }
        let mut iter = params.iter();
        while let Some(sub) = iter.next() {
            let code = sub.first().copied().unwrap_or(0);
            match code {
                0 => self.reset_sgr(),
                1 => self.flags.bold = true,
                2 => self.flags.faint = true,
                3 => self.flags.italic = true,
                4 => self.flags.underline = UnderlineStyle::Single,
                5 | 6 => self.flags.blink = true,
                7 => self.flags.inverse = true,
                8 => self.flags.invisible = true,
                9 => self.flags.strikethrough = true,
                21 => self.flags.underline = UnderlineStyle::Double,
                22 => {
                    self.flags.bold = false;
                    self.flags.faint = false;
                }
                23 => self.flags.italic = false,
                24 => self.flags.underline = UnderlineStyle::None,
                25 => self.flags.blink = false,
                27 => self.flags.inverse = false,
                28 => self.flags.invisible = false,
                29 => self.flags.strikethrough = false,
                30..=37 => self.fg = self.palette[(code - 30) as usize],
                38 => {
                    if let Some(rgb) = parse_extended_color(&mut iter, &self.palette) {
                        self.fg = rgb;
                    }
                }
                39 => self.fg = DEFAULT_FG,
                40..=47 => self.bg = Some(self.palette[(code - 40) as usize]),
                48 => {
                    if let Some(rgb) = parse_extended_color(&mut iter, &self.palette) {
                        self.bg = Some(rgb);
                    }
                }
                49 => self.bg = None,
                53 => self.flags.overline = true,
                55 => self.flags.overline = false,
                90..=97 => self.fg = self.palette[(code - 90 + 8) as usize],
                100..=107 => self.bg = Some(self.palette[(code - 100 + 8) as usize]),
                _ => {}
            }
        }
    }

    fn reset_sgr(&mut self) {
        self.fg = DEFAULT_FG;
        self.bg = None;
        self.flags = CellFlags::default();
    }

    fn set_private_mode(&mut self, mode: u16, enabled: bool) {
        match mode {
            1 => self.app_cursor = enabled,
            25 => self.cursor_visible = enabled,
            1000 | 1002 | 1003 => self.mouse_tracking = enabled,
            1006 => self.mouse_sgr = enabled,
            2004 => self.bracketed_paste = enabled,
            47 | 1047 | 1049 => {
                if enabled && self.alt.is_none() {
                    let prev = std::mem::replace(
                        &mut self.active,
                        (0..self.rows).map(|_| Line::blank(self.cols)).collect(),
                    );
                    self.alt = Some(prev);
                    self.saved_primary_cursor = Some(self.snapshot_cursor());
                    self.col = 0;
                    self.row = 0;
                    self.pending_wrap = false;
                    self.mark_all_dirty();
                } else if !enabled && let Some(primary) = self.alt.take() {
                    self.active = primary;
                    if let Some(saved) = self.saved_primary_cursor.take() {
                        self.restore_cursor(saved);
                    }
                    self.mark_all_dirty();
                }
            }
            _ => {}
        }
    }

    fn snapshot_cursor(&self) -> SavedCursor {
        SavedCursor {
            col: self.col,
            row: self.row,
            pending_wrap: self.pending_wrap,
            fg: self.fg,
            bg: self.bg,
            flags: self.flags,
        }
    }

    fn restore_cursor(&mut self, saved: SavedCursor) {
        self.col = saved.col.min(self.cols.saturating_sub(1));
        self.row = saved.row.min(self.rows.saturating_sub(1));
        self.pending_wrap = saved.pending_wrap;
        self.fg = saved.fg;
        self.bg = saved.bg;
        self.flags = saved.flags;
    }

    fn erase_in_display(&mut self, mode: u16) {
        let blank = self.blank_cell();
        match mode {
            0 => {
                let r = self.row;
                let c = self.col;
                if let Some(line) = self.active.get_mut(r) {
                    line.cells[c..].fill(blank.clone());
                }
                for line in &mut self.active[r + 1..] {
                    line.cells.fill(blank.clone());
                }
            }
            1 => {
                let r = self.row;
                let c = self.col.min(self.cols.saturating_sub(1));
                for line in &mut self.active[..r] {
                    line.cells.fill(blank.clone());
                }
                if let Some(line) = self.active.get_mut(r) {
                    line.cells[..=c].fill(blank);
                }
            }
            2 | 3 => {
                for line in &mut self.active {
                    line.cells.fill(blank.clone());
                }
                if mode == 3 {
                    self.scrollback.clear();
                }
            }
            _ => {}
        }
        self.mark_all_dirty();
    }

    fn erase_in_line(&mut self, mode: u16) {
        let blank = self.blank_cell();
        let row = self.row;
        let col = self.col.min(self.cols.saturating_sub(1));
        if let Some(line) = self.active.get_mut(row) {
            match mode {
                0 => line.cells[col..].fill(blank),
                1 => line.cells[..=col].fill(blank),
                2 => line.cells.fill(blank),
                _ => {}
            }
            self.mark_row_dirty(row);
        }
    }
}

impl Perform for GridState {
    fn print(&mut self, c: char) {
        self.put_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x08 => {
                self.pending_wrap = false;
                self.col = self.col.saturating_sub(1);
            }
            0x09 => {
                self.pending_wrap = false;
                let next = ((self.col / 8) + 1) * 8;
                self.col = next.min(self.cols.saturating_sub(1));
            }
            0x0a | 0x0b | 0x0c => self.line_feed(),
            0x0d => {
                self.pending_wrap = false;
                self.col = 0;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, byte: u8) {
        match byte {
            b'7' => self.saved_cursor = self.snapshot_cursor(),
            b'8' => {
                let saved = self.saved_cursor.clone();
                self.restore_cursor(saved);
            }
            b'D' => self.line_feed(),
            b'E' => {
                self.col = 0;
                self.line_feed();
            }
            b'M' => {
                self.pending_wrap = false;
                if self.row == self.scroll_top {
                    self.scroll_down_region(1);
                } else {
                    self.row = self.row.saturating_sub(1);
                }
            }
            b'c' => {
                *self = GridState::new(self.cols as u16, self.rows as u16, self.max_scrollback);
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let is_private = intermediates == b"?";
        let first = |default: usize| -> usize {
            let v = params
                .iter()
                .next()
                .and_then(|s| s.first().copied())
                .unwrap_or(0) as usize;
            if v == 0 { default } else { v }
        };
        let nth = |idx: usize, default: usize| -> usize {
            let v = params
                .iter()
                .nth(idx)
                .and_then(|s| s.first().copied())
                .unwrap_or(0) as usize;
            if v == 0 { default } else { v }
        };

        if is_private {
            let enabled = action == 'h';
            if matches!(action, 'h' | 'l') {
                for sub in params.iter() {
                    if let Some(&mode) = sub.first() {
                        self.set_private_mode(mode, enabled);
                    }
                }
            } else if action == 'u' {
                // Kitty keyboard protocol query (`CSI ? u`) -> report level 0.
                self.responses.push(b"\x1b[?0u".to_vec());
            } else if action == 'n' {
                let code = nth(0, 0);
                if code == 6 {
                    self.responses
                        .push(format!("\x1b[?{};{}R", self.row + 1, self.col + 1).into_bytes());
                }
            }
            return;
        }

        if intermediates == b"?$" && action == 'p' {
            // DECRQM private mode query (`CSI ? Pm $ p`).
            let mode = nth(0, 0);
            let status = match mode {
                1 => if self.app_cursor { 1 } else { 2 },
                25 => if self.cursor_visible { 1 } else { 2 },
                1000 | 1002 | 1003 => if self.mouse_tracking { 1 } else { 2 },
                1006 => if self.mouse_sgr { 1 } else { 2 },
                1049 => if self.alt.is_some() { 1 } else { 2 },
                2004 => if self.bracketed_paste { 1 } else { 2 },
                2026 => 2,
                _ => 0,
            };
            self.responses
                .push(format!("\x1b[?{mode};{status}$y").into_bytes());
            return;
        }

        if intermediates == b"$" && action == 'p' {
            // DECRQM ANSI mode query (`CSI Pm $ p`).
            let mode = nth(0, 0);
            self.responses
                .push(format!("\x1b[{mode};2$y").into_bytes());
            return;
        }

        if intermediates == b">" {
            if action == 'c' {
                // Secondary DA (`CSI > c`).
                self.responses.push(b"\x1b[>1;10;0c".to_vec());
            }
            // Ignore Kitty keyboard push (`CSI > ... u`) and XTMODKEYS (`CSI > ... m`)
            // so they never fall through into cursor restore (`CSI u`) or SGR (`CSI m`).
            return;
        }

        if intermediates == b"<" || intermediates == b"=" {
            // Ignore Kitty keyboard pop (`CSI < u`) and tertiary DA (`CSI = c`).
            return;
        }

        if intermediates == b" " && action == 'q' {
            let code = params
                .iter()
                .next()
                .and_then(|s| s.first().copied())
                .unwrap_or(0);
            self.cursor_style = match code {
                3 | 4 => CursorStyle::Underline,
                5 | 6 => CursorStyle::Bar,
                _ => CursorStyle::Block,
            };
            self.cursor_blinking = matches!(code, 1 | 3 | 5);
            return;
        }

        match action {
            'A' => {
                self.pending_wrap = false;
                self.row = self.row.saturating_sub(first(1));
            }
            'B' => {
                self.pending_wrap = false;
                self.row = (self.row + first(1)).min(self.rows.saturating_sub(1));
            }
            'C' => {
                self.pending_wrap = false;
                self.col = (self.col + first(1)).min(self.cols.saturating_sub(1));
            }
            'D' => {
                self.pending_wrap = false;
                self.col = self.col.saturating_sub(first(1));
            }
            'E' => {
                self.pending_wrap = false;
                self.col = 0;
                self.row = (self.row + first(1)).min(self.rows.saturating_sub(1));
            }
            'F' => {
                self.pending_wrap = false;
                self.col = 0;
                self.row = self.row.saturating_sub(first(1));
            }
            'G' => {
                self.pending_wrap = false;
                self.col = first(1).saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'd' => {
                self.pending_wrap = false;
                self.row = first(1).saturating_sub(1).min(self.rows.saturating_sub(1));
            }
            'H' | 'f' => {
                self.pending_wrap = false;
                self.row = nth(0, 1).saturating_sub(1).min(self.rows.saturating_sub(1));
                self.col = nth(1, 1).saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'J' => self.erase_in_display(nth(0, 0) as u16),
            'K' => self.erase_in_line(nth(0, 0) as u16),
            'L' => {
                let n = first(1).min(self.scroll_bottom.saturating_sub(self.row) + 1);
                for _ in 0..n {
                    self.active.remove(self.scroll_bottom);
                    self.active.insert(self.row, Line::blank(self.cols));
                }
                self.mark_all_dirty();
            }
            'M' => {
                let n = first(1).min(self.scroll_bottom.saturating_sub(self.row) + 1);
                for _ in 0..n {
                    self.active.remove(self.row);
                    self.active.insert(self.scroll_bottom, Line::blank(self.cols));
                }
                self.mark_all_dirty();
            }
            'P' => {
                let n = first(1).min(self.cols.saturating_sub(self.col));
                let row = self.row;
                let col = self.col;
                if let Some(line) = self.active.get_mut(row) {
                    line.cells.drain(col..col + n);
                    line.cells.resize(self.cols, Cell::default());
                    self.mark_row_dirty(row);
                }
            }
            'S' => self.scroll_up_region(first(1)),
            'T' => self.scroll_down_region(first(1)),
            'X' => {
                let n = first(1).min(self.cols.saturating_sub(self.col));
                let blank = self.blank_cell();
                let row = self.row;
                let col = self.col;
                if let Some(line) = self.active.get_mut(row) {
                    line.cells[col..col + n].fill(blank);
                    self.mark_row_dirty(row);
                }
            }
            '@' => {
                let n = first(1).min(self.cols.saturating_sub(self.col));
                let row = self.row;
                let col = self.col;
                if let Some(line) = self.active.get_mut(row) {
                    for _ in 0..n {
                        line.cells.insert(col, Cell::default());
                        line.cells.pop();
                    }
                    self.mark_row_dirty(row);
                }
            }
            'c' => {
                // Primary Device Attributes (`CSI c` / `CSI 0 c`).
                if nth(0, 0) == 0 {
                    self.responses.push(b"\x1b[?62;22c".to_vec());
                }
            }
            'n' => {
                match nth(0, 0) {
                    5 => self.responses.push(b"\x1b[0n".to_vec()),
                    6 => self.responses
                        .push(format!("\x1b[{};{}R", self.row + 1, self.col + 1).into_bytes()),
                    _ => {}
                }
            }
            'm' => self.apply_sgr(params),
            'r' => {
                let top = nth(0, 1).saturating_sub(1).min(self.rows.saturating_sub(1));
                let bot = nth(1, self.rows)
                    .saturating_sub(1)
                    .min(self.rows.saturating_sub(1));
                if top < bot {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                }
                self.col = 0;
                self.row = 0;
                self.pending_wrap = false;
            }
            's' => self.saved_cursor = self.snapshot_cursor(),
            'u' => {
                let saved = self.saved_cursor.clone();
                self.restore_cursor(saved);
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let Some((&cmd_bytes, rest)) = params.split_first() else {
            return;
        };
        let cmd = std::str::from_utf8(cmd_bytes).unwrap_or("");
        let payload = rest
            .iter()
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect::<Vec<_>>()
            .join(";");
        match cmd {
            "0" | "1" | "2" => {
                self.title = payload.clone();
                self.osc_events.push(OscEvent::Title(payload));
            }
            "7" => self.osc_events.push(OscEvent::Cwd(payload)),
            "9" | "777" => self.osc_events.push(OscEvent::Notification(payload)),
            "10" if payload == "?" => {
                self.responses
                    .push(b"\x1b]10;rgb:e6e6/eded/f3f3\x07".to_vec());
            }
            "11" if payload == "?" => {
                self.responses
                    .push(b"\x1b]11;rgb:1111/1414/1b1b\x07".to_vec());
            }
            "133" => self.osc_events.push(OscEvent::SemanticPrompt(payload)),
            _ => {}
        }
    }
}

fn parse_extended_color<'a>(
    iter: &mut impl Iterator<Item = &'a [u16]>,
    palette: &[Rgb; 256],
) -> Option<Rgb> {
    let mode = iter.next()?.first().copied()?;
    match mode {
        5 => {
            let idx = iter.next()?.first().copied()? as usize;
            palette.get(idx).copied()
        }
        2 => {
            let r = iter.next()?.first().copied()? as u8;
            let g = iter.next()?.first().copied()? as u8;
            let b = iter.next()?.first().copied()? as u8;
            Some(Rgb::new(r, g, b))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectionBounds {
    start: (usize, usize), // (abs_row, col)
    end: (usize, usize),
}

impl SelectionBounds {
    fn normalized(self) -> ((usize, usize), (usize, usize)) {
        if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }

    fn contains(self, abs_row: usize, col: usize) -> bool {
        let (a, b) = self.normalized();
        let p = (abs_row, col);
        p >= a && p <= b
    }
}

pub struct Terminal {
    parser: Parser,
    state: GridState,
    scroll_offset: usize,
    selection: Option<SelectionBounds>,
}

impl Terminal {
    pub fn new(cols: u16, rows: u16, max_scrollback: usize) -> Self {
        Self {
            parser: Parser::new(),
            state: GridState::new(cols, rows, max_scrollback),
            scroll_offset: 0,
            selection: None,
        }
    }

    pub fn backend_name(&self) -> &'static str {
        "vte"
    }

    pub fn cols(&self) -> u16 {
        self.state.cols as u16
    }

    pub fn rows(&self) -> u16 {
        self.state.rows as u16
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.state, bytes);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols_n = (cols.max(1)) as usize;
        let rows_n = (rows.max(1)) as usize;
        if cols_n == self.state.cols && rows_n == self.state.rows {
            return;
        }
        for line in &mut self.state.active {
            line.resize(cols_n);
        }
        if let Some(alt) = &mut self.state.alt {
            for line in alt {
                line.resize(cols_n);
            }
        }
        while self.state.active.len() > rows_n {
            if self.state.alt.is_none() {
                let last_is_blank = self.state.active.last().is_some_and(|line| {
                    line.cells
                        .iter()
                        .all(|c| c.ch == ' ' && c.bg.is_none() && c.flags == CellFlags::default())
                });
                if last_is_blank && self.state.active.len() > self.state.row + 1 {
                    self.state.active.pop();
                } else {
                    let removed = self.state.active.remove(0);
                    self.state.push_scrollback(removed);
                    self.state.row = self.state.row.saturating_sub(1);
                }
            } else {
                self.state.active.pop();
            }
        }
        while self.state.active.len() < rows_n {
            self.state.active.push(Line::blank(cols_n));
        }
        self.state.cols = cols_n;
        self.state.rows = rows_n;
        self.state.scroll_top = 0;
        self.state.scroll_bottom = rows_n - 1;
        self.state.col = self.state.col.min(cols_n - 1);
        self.state.row = self.state.row.min(rows_n - 1);
        self.state.pending_wrap = false;
        self.state.dirty_rows = vec![true; rows_n];
        self.state.dirty_full = true;
        self.scroll_offset = self.scroll_offset.min(self.scrollback_len());
    }

    pub fn scrollback_len(&self) -> usize {
        if self.state.alt.is_some() {
            0
        } else {
            self.state.scrollback.len()
        }
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    pub fn set_scroll_offset(&mut self, lines_from_bottom: usize) {
        let clamped = lines_from_bottom.min(self.scrollback_len());
        if clamped != self.scroll_offset {
            self.scroll_offset = clamped;
            self.state.mark_all_dirty();
        }
    }

    pub fn title(&self) -> &str {
        &self.state.title
    }

    pub fn drain_osc_events(&mut self) -> Vec<OscEvent> {
        std::mem::take(&mut self.state.osc_events)
    }

    pub fn drain_responses(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.state.responses)
    }

    pub fn application_cursor_keys(&self) -> bool {
        self.state.app_cursor
    }

    pub fn bracketed_paste_mode(&self) -> bool {
        self.state.bracketed_paste
    }

    pub fn mouse_tracking_enabled(&self) -> bool {
        self.state.mouse_tracking
    }

    pub fn mouse_sgr_enabled(&self) -> bool {
        self.state.mouse_sgr
    }

    pub fn is_alt_screen(&self) -> bool {
        self.state.alt.is_some()
    }

    pub fn drain_committed_scrollback_chars(&mut self) -> usize {
        std::mem::take(&mut self.state.committed_scrollback_chars)
    }

    fn viewport_top_abs(&self) -> usize {
        self.state
            .total_lines()
            .saturating_sub(self.state.rows + self.scroll_offset)
    }

    /// Sets selection in viewport coordinates `(col, row)`.
    pub fn set_selection(&mut self, start: (u16, usize), end: (u16, usize)) {
        let top = self.viewport_top_abs();
        self.selection = Some(SelectionBounds {
            start: (top + start.1, start.0 as usize),
            end: (top + end.1, end.0 as usize),
        });
        self.state.mark_all_dirty();
    }

    pub fn clear_selection(&mut self) {
        if self.selection.take().is_some() {
            self.state.mark_all_dirty();
        }
    }

    pub fn selected_text(&self) -> String {
        let Some(bounds) = self.selection else {
            return String::new();
        };
        let ((r0, c0), (r1, c1)) = bounds.normalized();
        let mut lines = Vec::new();
        for abs_row in r0..=r1 {
            let Some(line) = self.state.line_at(abs_row) else {
                continue;
            };
            let start_c = if abs_row == r0 { c0 } else { 0 };
            let end_c = if abs_row == r1 {
                c1.min(line.cells.len().saturating_sub(1))
            } else {
                line.cells.len().saturating_sub(1)
            };
            let mut s = String::new();
            for cell in line.cells.get(start_c..=end_c).unwrap_or(&[]) {
                if cell.span > 0 {
                    s.push(cell.ch);
                }
            }
            lines.push(if abs_row == r1 {
                s
            } else {
                s.trim_end().to_string()
            });
        }
        lines.join("\n")
    }

    pub fn render_frame(&mut self) -> RenderFrame {
        let dirty = if self.state.dirty_full {
            RenderDirty::Full
        } else if self.state.dirty_rows.iter().any(|&d| d) {
            RenderDirty::Partial
        } else {
            RenderDirty::Clean
        };

        let top = self.viewport_top_abs();
        let mut rows_data = Vec::with_capacity(self.state.rows);
        for y in 0..self.state.rows {
            let abs_row = top + y;
            let row_dirty = self.state.dirty_rows.get(y).copied().unwrap_or(false);
            let mut cells = Vec::with_capacity(self.state.cols);
            if let Some(line) = self.state.line_at(abs_row) {
                for (x, cell) in line.cells.iter().enumerate() {
                    let mut flags = cell.flags;
                    if let Some(sel) = self.selection
                        && sel.contains(abs_row, x)
                    {
                        flags.selected = true;
                    }
                    let mut grapheme = SmallVec::new();
                    if cell.span > 0 {
                        grapheme.push(cell.ch);
                    }
                    cells.push(RenderCell {
                        grapheme,
                        cell_span: cell.span,
                        fg: cell.fg,
                        bg: cell.bg,
                        underline_color: None,
                        flags,
                    });
                }
            }
            rows_data.push(RenderRow {
                y: y as u16,
                dirty: row_dirty,
                cells,
            });
        }

        self.state.dirty_full = false;
        self.state.dirty_rows.fill(false);

        RenderFrame {
            cols: self.cols(),
            rows: self.rows(),
            dirty,
            cursor: CursorRenderState {
                visible: self.state.cursor_visible,
                viewport_visible: self.scroll_offset == 0 && self.state.cursor_visible,
                col: self.state.col as u16,
                row: self.state.row as u16,
                wide_tail: false,
                style: self.state.cursor_style,
                blinking: self.state.cursor_blinking,
                password_input: false,
            },
            default_fg: DEFAULT_FG,
            default_bg: DEFAULT_BG,
            cursor_color: None,
            rows_data,
        }
    }

    pub fn cursor_pos(&self) -> (u16, u16) {
        (self.state.col as u16, self.state.row as u16)
    }

    pub fn format_plain_active_screen(&self) -> String {
        let mut out = Vec::with_capacity(self.state.rows);
        for line in &self.state.active {
            let mut s = String::with_capacity(self.state.cols);
            for cell in &line.cells {
                if cell.span > 0 {
                    s.push(cell.ch);
                }
            }
            out.push(s.trim_end().to_string());
        }
        out.join("\n")
    }

    pub fn format_plain_tail(&self, tail_lines: usize) -> Vec<String> {
        let total = self.state.total_lines();
        let count = tail_lines.min(total);
        let start = total.saturating_sub(count);
        let mut out = Vec::with_capacity(count);
        for abs_row in start..total {
            if let Some(line) = self.state.line_at(abs_row) {
                let mut s = String::with_capacity(self.state.cols);
                for cell in &line.cells {
                    if cell.span > 0 {
                        s.push(cell.ch);
                    }
                }
                out.push(s.trim_end().to_string());
            }
        }
        while out.last().is_some_and(|l| l.is_empty()) && out.len() > 1 {
            out.pop();
        }
        out
    }

    pub fn format_vt_replay(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str("\x1b[2J\x1b[H");
        if !self.state.title.is_empty() {
            let _ = write!(out, "\x1b]0;{}\x07", self.state.title);
        }
        for (r, line) in self.state.active.iter().enumerate() {
            if r > 0 {
                out.push_str("\r\n");
            }
            let last_non_default = line
                .cells
                .iter()
                .rposition(|c| c.ch != ' ' || c.bg.is_some() || c.flags != CellFlags::default());
            let Some(end) = last_non_default else {
                continue;
            };
            let mut cur_fg = DEFAULT_FG;
            let mut cur_bg: Option<Rgb> = None;
            let mut cur_bold = false;
            for cell in &line.cells[..=end] {
                if cell.span == 0 {
                    continue;
                }
                if cell.fg != cur_fg || cell.bg != cur_bg || cell.flags.bold != cur_bold {
                    out.push_str("\x1b[0");
                    if cell.flags.bold {
                        out.push_str(";1");
                    }
                    if cell.fg != DEFAULT_FG {
                        let _ = write!(out, ";38;2;{};{};{}", cell.fg.r, cell.fg.g, cell.fg.b);
                    }
                    if let Some(bg) = cell.bg {
                        let _ = write!(out, ";48;2;{};{};{}", bg.r, bg.g, bg.b);
                    }
                    out.push('m');
                    cur_fg = cell.fg;
                    cur_bg = cell.bg;
                    cur_bold = cell.flags.bold;
                }
                out.push(cell.ch);
            }
            if cur_fg != DEFAULT_FG || cur_bg.is_some() || cur_bold {
                out.push_str("\x1b[0m");
            }
        }
        let _ = write!(out, "\x1b[{};{}H", self.state.row + 1, self.state.col + 1);
        out.into_bytes()
    }
}
