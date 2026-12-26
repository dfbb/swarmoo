use smallvec::SmallVec;

use crate::Rgb;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderDirty {
    Clean,
    Partial,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStyle {
    Bar,
    Block,
    Underline,
    BlockHollow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorRenderState {
    pub visible: bool,
    pub viewport_visible: bool,
    pub col: u16,
    pub row: u16,
    pub wide_tail: bool,
    pub style: CursorStyle,
    pub blinking: bool,
    pub password_input: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellFlags {
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub blink: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub underline: UnderlineStyle,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCell {
    pub grapheme: SmallVec<[char; 4]>,
    pub cell_span: u8,
    pub fg: Rgb,
    pub bg: Option<Rgb>,
    pub underline_color: Option<Rgb>,
    pub flags: CellFlags,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderRow {
    pub y: u16,
    pub dirty: bool,
    pub cells: Vec<RenderCell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderFrame {
    pub cols: u16,
    pub rows: u16,
    pub dirty: RenderDirty,
    pub cursor: CursorRenderState,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor_color: Option<Rgb>,
    pub rows_data: Vec<RenderRow>,
}
