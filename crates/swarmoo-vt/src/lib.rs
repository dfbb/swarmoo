pub mod input;
pub mod render;
mod vte_backend;

pub use input::{
    KeyAction, KeyCode, KeyEncoder, KeyInput, Mods, MouseAction, MouseButton, MouseEncoder,
    MouseInput, default_palette_256, encode_paste, encode_paste_with_mode,
};
pub use render::{
    CellFlags, CursorRenderState, CursorStyle, RenderCell, RenderDirty, RenderFrame, RenderRow,
    UnderlineStyle,
};
pub use vte_backend::{OscEvent, Terminal};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

impl From<ghostty_vt_sys::GhosttyColorRgb> for Rgb {
    fn from(c: ghostty_vt_sys::GhosttyColorRgb) -> Self {
        Self::new(c.r, c.g, c.b)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum VtError {
    #[error("vt operation failed with code {0}")]
    Backend(i32),
}

pub fn vt_build_id() -> &'static str {
    ghostty_vt_sys::SWARMOO_VT_BUILD_ID
}

pub fn has_libghostty_vt() -> bool {
    ghostty_vt_sys::HAS_LIBGHOSTTY_VT
}

pub fn format_plain_active_screen(term: &Terminal) -> String {
    term.format_plain_active_screen()
}

pub fn format_vt_replay(term: &Terminal) -> Vec<u8> {
    term.format_vt_replay()
}
