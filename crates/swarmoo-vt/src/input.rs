use crate::{Rgb, Terminal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Release,
    Press,
    Repeat,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods(pub u16);

impl Mods {
    pub const SHIFT: u16 = 1;
    pub const CTRL: u16 = 2;
    pub const ALT: u16 = 4;
    pub const SUPER: u16 = 8;
    pub const CAPS_LOCK: u16 = 16;
    pub const NUM_LOCK: u16 = 32;

    pub const fn contains(self, flag: u16) -> bool {
        (self.0 & flag) != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInput {
    pub action: KeyAction,
    pub key: KeyCode,
    pub mods: Mods,
    pub utf8: String,
}

#[derive(Debug, Clone, Default)]
pub struct KeyEncoder {
    app_cursor: bool,
}

impl KeyEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync_from_terminal(&mut self, term: &Terminal) {
        self.app_cursor = term.application_cursor_keys();
    }

    pub fn encode(&self, input: &KeyInput) -> Vec<u8> {
        if input.action == KeyAction::Release {
            return Vec::new();
        }
        let ctrl = input.mods.contains(Mods::CTRL);
        let alt = input.mods.contains(Mods::ALT);
        let mut out = Vec::new();
        if alt {
            out.push(0x1b);
        }

        match input.key {
            KeyCode::Enter => out.push(b'\r'),
            KeyCode::Backspace => out.push(0x7f),
            KeyCode::Tab => {
                if input.mods.contains(Mods::SHIFT) {
                    out.extend_from_slice(b"\x1b[Z");
                } else {
                    out.push(b'\t');
                }
            }
            KeyCode::Escape => out.push(0x1b),
            KeyCode::Up => out.extend_from_slice(if self.app_cursor { b"\x1bOA" } else { b"\x1b[A" }),
            KeyCode::Down => {
                out.extend_from_slice(if self.app_cursor { b"\x1bOB" } else { b"\x1b[B" })
            }
            KeyCode::Right => {
                out.extend_from_slice(if self.app_cursor { b"\x1bOC" } else { b"\x1b[C" })
            }
            KeyCode::Left => {
                out.extend_from_slice(if self.app_cursor { b"\x1bOD" } else { b"\x1b[D" })
            }
            KeyCode::Home => {
                out.extend_from_slice(if self.app_cursor { b"\x1bOH" } else { b"\x1b[H" })
            }
            KeyCode::End => out.extend_from_slice(if self.app_cursor { b"\x1bOF" } else { b"\x1b[F" }),
            KeyCode::PageUp => out.extend_from_slice(b"\x1b[5~"),
            KeyCode::PageDown => out.extend_from_slice(b"\x1b[6~"),
            KeyCode::Delete => out.extend_from_slice(b"\x1b[3~"),
            KeyCode::Char(c) if ctrl && c.is_ascii_alphabetic() => {
                let code = (c.to_ascii_lowercase() as u8) - b'a' + 1;
                out.push(code);
            }
            KeyCode::Char(' ') if ctrl => out.push(0),
            KeyCode::Char(c) => {
                if !input.utf8.is_empty() {
                    out.extend_from_slice(input.utf8.as_bytes());
                } else {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    WheelUp,
    WheelDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseInput {
    pub action: MouseAction,
    pub button: Option<MouseButton>,
    pub mods: Mods,
    pub col: u16,
    pub row: u16,
}

#[derive(Debug, Clone, Default)]
pub struct MouseEncoder {
    tracking: bool,
    sgr: bool,
}

impl MouseEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync_from_terminal(&mut self, term: &Terminal) {
        self.tracking = term.mouse_tracking_enabled();
        self.sgr = term.mouse_sgr_enabled();
    }

    pub fn encode(&self, input: &MouseInput) -> Vec<u8> {
        if !self.tracking || !self.sgr {
            return Vec::new();
        }
        let mut cb: u8 = match input.button {
            Some(MouseButton::Left) => 0,
            Some(MouseButton::Middle) => 1,
            Some(MouseButton::Right) => 2,
            Some(MouseButton::WheelUp) => 64,
            Some(MouseButton::WheelDown) => 65,
            None => 3,
        };
        if input.action == MouseAction::Motion {
            cb |= 32;
        }
        if input.mods.contains(Mods::SHIFT) {
            cb |= 4;
        }
        if input.mods.contains(Mods::ALT) {
            cb |= 8;
        }
        if input.mods.contains(Mods::CTRL) {
            cb |= 16;
        }
        let suffix = if input.action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        format!("\x1b[<{cb};{};{}{suffix}", input.col + 1, input.row + 1).into_bytes()
    }
}

pub fn encode_paste(text: &str) -> Vec<u8> {
    encode_paste_with_mode(text, true)
}

pub fn encode_paste_with_mode(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(text.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

pub fn default_palette_256() -> [Rgb; 256] {
    let mut pal = [Rgb::new(0, 0, 0); 256];
    let base16 = [
        Rgb::new(0, 0, 0),
        Rgb::new(205, 49, 49),
        Rgb::new(13, 188, 121),
        Rgb::new(229, 229, 16),
        Rgb::new(36, 114, 200),
        Rgb::new(188, 63, 188),
        Rgb::new(17, 168, 205),
        Rgb::new(229, 229, 229),
        Rgb::new(102, 102, 102),
        Rgb::new(241, 76, 76),
        Rgb::new(35, 209, 139),
        Rgb::new(245, 245, 67),
        Rgb::new(59, 142, 234),
        Rgb::new(214, 112, 214),
        Rgb::new(41, 184, 219),
        Rgb::new(255, 255, 255),
    ];
    pal[..16].copy_from_slice(&base16);
    let levels = [0u8, 95, 135, 175, 215, 255];
    for idx in 16..232 {
        let n = idx - 16;
        let r = levels[(n / 36) % 6];
        let g = levels[(n / 6) % 6];
        let b = levels[n % 6];
        pal[idx] = Rgb::new(r, g, b);
    }
    for idx in 232..256 {
        let v = 8 + ((idx - 232) as u8) * 10;
        pal[idx] = Rgb::new(v, v, v);
    }
    pal
}
