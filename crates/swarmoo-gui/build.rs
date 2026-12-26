use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

use flate2::Compression;
use flate2::write::ZlibEncoder;

const THEME_BG_W: u32 = 160;
const THEME_BG_H: u32 = 96;
const HUMAN_W: u32 = 24;
const HUMAN_H: u32 = 24;
const BOT_W: u32 = 24;
const BOT_H: u32 = 24;
const BUBBLE_W: u32 = 16;
const BUBBLE_H: u32 = 16;

const NUM_THEMES: usize = 3;
const NUM_STATES: usize = 10;
const NUM_FRAMES: usize = 2;
const NUM_BUBBLES: usize = 4;

#[derive(Clone, Copy)]
struct Rgba(u8, u8, u8, u8);

const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba(r, g, b, 255)
}

const TRANSPARENT: Rgba = Rgba(0, 0, 0, 0);

struct Canvas {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            bgra: vec![0u8; (w * h * 4) as usize],
        }
    }

    fn set(&mut self, x: i32, y: i32, c: Rgba) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let idx = ((y as u32 * self.w + x as u32) * 4) as usize;
        self.bgra[idx] = c.2; // B
        self.bgra[idx + 1] = c.1; // G
        self.bgra[idx + 2] = c.0; // R
        self.bgra[idx + 3] = c.3; // A
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        for py in y..y + h {
            for px in x..x + w {
                self.set(px, py, c);
            }
        }
    }

    fn border_rect(&mut self, x: i32, y: i32, w: i32, h: i32, fill: Rgba, border: Rgba) {
        self.rect(x, y, w, h, fill);
        self.rect(x, y, w, 1, border);
        self.rect(x, y + h - 1, w, 1, border);
        self.rect(x, y, 1, h, border);
        self.rect(x + w - 1, y, 1, h, border);
    }

    fn checker(&mut self, x: i32, y: i32, w: i32, h: i32, tile: i32, a: Rgba, b: Rgba) {
        for py in y..y + h {
            for px in x..x + w {
                let c = if ((px / tile) + (py / tile)) % 2 == 0 {
                    a
                } else {
                    b
                };
                self.set(px, py, c);
            }
        }
    }
}

fn draw_theme_backdrop(theme: usize) -> Canvas {
    let mut c = Canvas::new(THEME_BG_W, THEME_BG_H);
    match theme {
        // 0: Heroes vs. Demon Lord (勇者打魔王)
        0 => {
            // Twilight sky gradient (left brighter, right volcanic dusk).
            for y in 0..38 {
                for x in 0..160 {
                    let t = x as f32 / 160.0;
                    let v = y as f32 / 38.0;
                    let r = (36.0 + 78.0 * t + 28.0 * v) as u8;
                    let g = (52.0 - 20.0 * t + 20.0 * v) as u8;
                    let b = (110.0 - 52.0 * t + 10.0 * v) as u8;
                    c.set(x, y, rgb(r, g, b));
                }
            }
            // Distant mountain ridge.
            for x in 0..160 {
                let ridge = 32 - (((x * 7) % 19) as i32 - 9).abs() / 2;
                c.rect(x, ridge, 1, 38 - ridge, rgb(48, 38, 66));
            }
            // Stars on hero side, ember glow on castle side.
            for &(sx, sy) in &[(12, 8), (28, 14), (44, 6), (62, 11), (79, 9)] {
                c.set(sx, sy, rgb(245, 240, 200));
            }
            // Meadow ground and volcanic stones.
            c.checker(0, 38, 108, 58, 8, rgb(44, 112, 62), rgb(52, 126, 70));
            c.checker(108, 38, 52, 58, 8, rgb(58, 42, 48), rgb(70, 48, 54));
            // Stone quest path from hero camp to demon gate.
            c.rect(18, 60, 96, 12, rgb(164, 148, 118));
            c.rect(18, 62, 96, 8, rgb(186, 170, 138));
            for sx in (22..110).step_by(12) {
                c.rect(sx, 62, 1, 8, rgb(134, 118, 92));
            }
            // Demon Lord castle silhouette on the right.
            c.border_rect(116, 18, 36, 48, rgb(42, 30, 48), rgb(22, 14, 28));
            c.border_rect(126, 8, 16, 20, rgb(52, 36, 58), rgb(22, 14, 28));
            // Crenellations.
            for bx in (116..152).step_by(6) {
                c.rect(bx, 14, 4, 4, rgb(42, 30, 48));
            }
            // Glowing magma gate & eyes.
            c.rect(128, 48, 12, 18, rgb(208, 72, 38));
            c.rect(130, 50, 8, 16, rgb(248, 152, 56));
            c.rect(130, 16, 3, 2, rgb(255, 80, 60));
            c.rect(135, 16, 3, 2, rgb(255, 80, 60));
            // Torches & hero banner.
            c.rect(108, 50, 2, 10, rgb(92, 62, 36));
            c.rect(107, 46, 4, 4, rgb(255, 170, 54));
            c.rect(108, 44, 2, 2, rgb(255, 232, 120));
            c.rect(16, 42, 2, 18, rgb(130, 96, 56));
            c.rect(18, 42, 10, 7, rgb(56, 142, 232));
            c.rect(21, 44, 4, 3, rgb(250, 214, 86));
            // Trees on left top edge.
            for &(tx, ty) in &[(10, 28), (40, 26), (72, 28)] {
                c.rect(tx + 4, ty + 10, 3, 6, rgb(92, 60, 36));
                c.rect(tx, ty + 2, 11, 9, rgb(28, 86, 48));
                c.rect(tx + 2, ty, 7, 4, rgb(46, 128, 66));
            }
        }
        // 1: Office Simulator (办公室模拟)
        1 => {
            // Back wall.
            c.rect(0, 0, 160, 34, rgb(216, 222, 232));
            c.rect(0, 32, 160, 3, rgb(176, 184, 198));
            // Panoramic skyline window.
            c.border_rect(10, 4, 54, 24, rgb(118, 178, 228), rgb(82, 92, 108));
            c.rect(16, 14, 8, 13, rgb(86, 112, 148));
            c.rect(27, 10, 10, 17, rgb(70, 94, 130));
            c.rect(40, 16, 9, 11, rgb(96, 120, 154));
            c.rect(52, 12, 8, 15, rgb(76, 102, 136));
            // Whiteboard with Kanban sticky notes.
            c.border_rect(74, 5, 48, 22, rgb(244, 247, 250), rgb(96, 108, 124));
            c.rect(78, 9, 8, 6, rgb(252, 214, 96));
            c.rect(89, 9, 8, 6, rgb(116, 214, 168));
            c.rect(100, 9, 8, 6, rgb(120, 184, 248));
            c.rect(111, 9, 7, 6, rgb(248, 146, 146));
            c.rect(78, 17, 12, 4, rgb(244, 192, 112));
            c.rect(94, 17, 10, 4, rgb(164, 220, 244));
            // Coffee bar counter.
            c.border_rect(130, 16, 22, 18, rgb(138, 98, 66), rgb(82, 56, 36));
            c.border_rect(134, 9, 10, 8, rgb(64, 70, 82), rgb(36, 40, 48));
            c.rect(147, 13, 3, 3, rgb(240, 240, 244));
            // Warm wooden office floor.
            c.checker(0, 35, 160, 61, 8, rgb(198, 168, 130), rgb(186, 156, 118));
            // Work desks grid.
            for &(dx, dy) in &[(20, 48), (68, 48), (116, 48), (44, 72), (96, 72)] {
                c.border_rect(dx, dy, 28, 14, rgb(228, 232, 238), rgb(112, 122, 138));
                c.rect(dx + 8, dy + 2, 12, 4, rgb(42, 54, 72));
                c.rect(dx + 9, dy + 3, 10, 2, rgb(86, 194, 238));
            }
            // Potted plants.
            for &(px, py) in &[(4, 42), (146, 42)] {
                c.rect(px + 2, py + 7, 7, 6, rgb(168, 96, 64));
                c.rect(px, py, 11, 8, rgb(52, 148, 86));
                c.rect(px + 2, py - 2, 7, 4, rgb(76, 182, 104));
            }
        }
        // 2: Classroom (上课教室)
        _ => {
            // Cream classroom wall.
            c.rect(0, 0, 160, 34, rgb(236, 228, 204));
            c.rect(0, 31, 160, 4, rgb(166, 132, 92));
            // Classic green chalkboard with chalk writing.
            c.border_rect(38, 4, 84, 24, rgb(38, 84, 60), rgb(138, 96, 56));
            c.rect(44, 9, 26, 2, rgb(236, 240, 232));
            c.rect(44, 14, 18, 2, rgb(236, 240, 232));
            c.rect(68, 14, 12, 2, rgb(252, 224, 132));
            c.rect(88, 9, 24, 2, rgb(180, 226, 244));
            c.rect(88, 15, 16, 2, rgb(236, 240, 232));
            c.rect(40, 25, 80, 2, rgb(172, 124, 72));
            // Side windows with daylight sky.
            for &wx in &[8, 130] {
                c.border_rect(wx, 5, 22, 20, rgb(156, 212, 246), rgb(118, 98, 72));
                c.rect(wx + 10, 5, 2, 20, rgb(118, 98, 72));
                c.rect(wx, 14, 22, 2, rgb(118, 98, 72));
            }
            // Checker tiled floor.
            c.checker(0, 35, 160, 61, 8, rgb(216, 206, 186), rgb(202, 192, 172));
            // Teacher podium.
            c.border_rect(66, 36, 28, 10, rgb(156, 108, 66), rgb(96, 62, 34));
            // Student desks.
            for &dy in &[54, 74] {
                for &dx in &[18, 56, 94, 126] {
                    c.border_rect(dx, dy, 22, 12, rgb(204, 162, 108), rgb(124, 88, 48));
                    c.rect(dx + 4, dy + 2, 14, 4, rgb(244, 244, 238));
                }
            }
        }
    }
    c
}

fn draw_human(frame: usize) -> Canvas {
    let mut c = Canvas::new(HUMAN_W, HUMAN_H);
    let bob = if frame == 1 { -1 } else { 0 };
    // Golden Super-Bot aura sparkles.
    let aura = if frame == 0 {
        rgb(255, 226, 96)
    } else {
        rgb(255, 246, 172)
    };
    let aura_pts = if frame == 0 {
        [(3, 5), (20, 6), (2, 16), (21, 15), (11, 1)]
    } else {
        [(4, 3), (19, 4), (3, 18), (20, 17), (12, 0)]
    };
    for (x, y) in aura_pts {
        c.rect(x, y, 2, 2, aura);
    }
    // Royal cape.
    c.rect(6, 13 + bob, 12, 9, rgb(192, 36, 56));
    c.rect(7, 14 + bob, 10, 7, rgb(224, 52, 72));
    // Torso armor.
    c.border_rect(7, 12 + bob, 10, 8, rgb(244, 198, 72), rgb(96, 68, 22));
    c.rect(10, 14 + bob, 4, 3, rgb(92, 212, 252));
    // Head.
    c.border_rect(7, 5 + bob, 10, 8, rgb(252, 218, 184), rgb(72, 48, 34));
    c.rect(9, 8 + bob, 2, 2, rgb(32, 36, 48));
    c.rect(13, 8 + bob, 2, 2, rgb(32, 36, 48));
    // Crown.
    c.rect(7, 3 + bob, 10, 2, rgb(255, 214, 56));
    c.rect(7, 1 + bob, 2, 2, rgb(255, 214, 56));
    c.rect(11, 1 + bob, 2, 2, rgb(255, 240, 120));
    c.rect(15, 1 + bob, 2, 2, rgb(255, 214, 56));
    // Boots.
    c.rect(8, 20 + bob, 3, 3, rgb(86, 54, 34));
    c.rect(13, 20 + bob, 3, 3, rgb(86, 54, 34));
    c
}

fn draw_state_badge(c: &mut Canvas, state: usize, frame: usize) {
    let shift = if frame == 1 { -1 } else { 0 };
    // Clear top-right badge backing when state has an active glyph.
    match state {
        // Idle: calm dot
        0 => {
            c.border_rect(17, 2 + shift, 5, 4, rgb(212, 222, 232), rgb(72, 82, 98));
            c.set(19, 3 + shift, rgb(98, 118, 138));
        }
        // Thinking: pulsing thought cloud
        1 => {
            c.border_rect(15, 1 + shift, 8, 6, rgb(246, 248, 255), rgb(78, 96, 152));
            let dx = if frame == 0 { 0 } else { 1 };
            c.set(17 + dx, 3 + shift, rgb(96, 128, 232));
            c.set(19 + dx, 3 + shift, rgb(96, 128, 232));
        }
        // Coding: glowing mini terminal
        2 => {
            c.border_rect(15, 2 + shift, 8, 6, rgb(24, 36, 48), rgb(64, 216, 186));
            c.rect(17, 4 + shift, 2, 1, rgb(88, 242, 198));
            c.rect(17, 6 + shift, if frame == 0 { 4 } else { 2 }, 1, rgb(144, 248, 224));
        }
        // Running: amber lightning / gear spark
        3 => {
            let glow = if frame == 0 {
                rgb(252, 184, 48)
            } else {
                rgb(255, 232, 96)
            };
            c.rect(18, 1 + shift, 3, 2, glow);
            c.rect(17, 3 + shift, 4, 2, glow);
            c.rect(18, 5 + shift, 2, 3, rgb(242, 132, 32));
        }
        // Communicating: speech wave arcs
        4 => {
            c.border_rect(15, 1 + shift, 8, 6, rgb(64, 206, 244), rgb(24, 92, 138));
            c.rect(17, 3 + shift, 4, 1, rgb(255, 255, 255));
            if frame == 1 {
                c.rect(17, 5 + shift, 2, 1, rgb(255, 255, 255));
            }
        }
        // Reviewing: purple magnifier lens
        5 => {
            c.border_rect(15, 1 + shift, 6, 6, rgb(212, 188, 252), rgb(118, 58, 198));
            c.rect(20, 6 + shift, 2, 2, rgb(92, 52, 148));
            c.set(17, 3 + shift, rgb(255, 255, 255));
        }
        // WaitingHuman: high-contrast orange/gold alert '!'
        6 => {
            c.border_rect(16, 1 + shift, 7, 8, rgb(252, 138, 36), rgb(96, 36, 12));
            c.rect(19, 2 + shift, 1, 3, rgb(255, 250, 212));
            c.set(19, 7 + shift, rgb(255, 250, 212));
        }
        // Done: emerald checkmark + sparkle
        7 => {
            c.border_rect(15, 1 + shift, 8, 7, rgb(42, 186, 108), rgb(18, 86, 48));
            c.set(17, 4 + shift, rgb(255, 255, 255));
            c.set(18, 5 + shift, rgb(255, 255, 255));
            c.set(19, 4 + shift, rgb(255, 255, 255));
            c.set(20, 3 + shift, rgb(255, 255, 255));
            c.set(21, 2 + shift, rgb(255, 255, 255));
        }
        // Error: crimson 'X'
        8 => {
            c.border_rect(15, 1 + shift, 8, 7, rgb(214, 48, 56), rgb(92, 14, 22));
            c.set(17, 2 + shift, rgb(255, 240, 240));
            c.set(20, 2 + shift, rgb(255, 240, 240));
            c.set(18, 3 + shift, rgb(255, 240, 240));
            c.set(19, 3 + shift, rgb(255, 240, 240));
            c.set(18, 4 + shift, rgb(255, 240, 240));
            c.set(19, 4 + shift, rgb(255, 240, 240));
            c.set(17, 5 + shift, rgb(255, 240, 240));
            c.set(20, 5 + shift, rgb(255, 240, 240));
        }
        // Sleeping: indigo 'Zzz'
        _ => {
            c.rect(16, 1 + shift, 4, 1, rgb(146, 168, 252));
            c.set(18, 2 + shift, rgb(146, 168, 252));
            c.set(17, 3 + shift, rgb(146, 168, 252));
            c.rect(16, 4 + shift, 4, 1, rgb(146, 168, 252));
            c.rect(20, 5 + shift, 3, 1, rgb(196, 210, 255));
            c.set(21, 6 + shift, rgb(196, 210, 255));
            c.rect(20, 7 + shift, 3, 1, rgb(196, 210, 255));
        }
    }
}

fn draw_bot(theme: usize, state: usize, frame: usize) -> Canvas {
    let mut c = Canvas::new(BOT_W, BOT_H);
    let bob = if frame == 1 && state != 9 { -1 } else { 0 };
    let (outfit, trim, hat, skin) = match theme {
        // Heroes vs Demon Lord: blue-teal tunic, gold trim, steel helm
        0 => (
            rgb(48, 128, 206),
            rgb(236, 188, 66),
            rgb(152, 168, 188),
            rgb(248, 212, 178),
        ),
        // Office: crisp white shirt, coral tie, dark hair
        1 => (
            rgb(228, 234, 244),
            rgb(226, 86, 78),
            rgb(56, 62, 78),
            rgb(244, 206, 174),
        ),
        // Classroom: emerald blazer, amber ribbon, chestnut hair
        _ => (
            rgb(46, 148, 108),
            rgb(246, 198, 92),
            rgb(112, 72, 48),
            rgb(252, 218, 186),
        ),
    };
    let outline = rgb(28, 32, 42);
    // Soft ground shadow.
    c.rect(6, 21, 12, 2, rgb(0, 0, 0));
    // Torso.
    c.border_rect(6, 13 + bob, 12, 7, outfit, outline);
    c.rect(11, 14 + bob, 2, 5, trim);
    // Arms (raised slightly when Running/Done/WaitingHuman).
    let arm_y = if matches!(state, 3 | 6 | 7) {
        11 + bob
    } else if state == 2 && frame == 1 {
        14 + bob
    } else {
        14 + bob
    };
    c.rect(4, arm_y, 2, 4, outfit);
    c.rect(18, arm_y, 2, 4, outfit);
    // Head + theme hair/helmet.
    c.border_rect(6, 6 + bob, 12, 8, skin, outline);
    c.rect(6, 4 + bob, 12, 3, hat);
    c.rect(5, 6 + bob, 2, 3, hat);
    c.rect(17, 6 + bob, 2, 3, hat);
    // Theme accent on top of head.
    match theme {
        0 => c.rect(10, 2 + bob, 4, 2, rgb(232, 68, 72)), // helmet plume
        1 => c.rect(6, 7 + bob, 2, 2, rgb(76, 86, 108)), // headset mic
        _ => c.rect(9, 13 + bob, 6, 2, rgb(246, 198, 92)), // school collar
    }
    // Eyes reflecting state.
    match state {
        9 => {
            // Closed sleeping eyes.
            c.rect(8, 10 + bob, 3, 1, outline);
            c.rect(13, 10 + bob, 3, 1, outline);
        }
        8 => {
            // X-eyes on error.
            c.set(8, 9 + bob, rgb(208, 36, 48));
            c.set(10, 9 + bob, rgb(208, 36, 48));
            c.set(9, 10 + bob, rgb(208, 36, 48));
            c.set(13, 9 + bob, rgb(208, 36, 48));
            c.set(15, 9 + bob, rgb(208, 36, 48));
            c.set(14, 10 + bob, rgb(208, 36, 48));
        }
        1 => {
            // Looking up while thinking.
            c.rect(9, 8 + bob, 2, 2, outline);
            c.rect(13, 8 + bob, 2, 2, outline);
        }
        _ => {
            c.rect(9, 9 + bob, 2, 2, outline);
            c.rect(13, 9 + bob, 2, 2, outline);
        }
    }
    // Feet.
    c.rect(7, 20 + bob, 3, 2, outline);
    c.rect(14, 20 + bob, 3, 2, outline);
    // Distinct per-state badge.
    draw_state_badge(&mut c, state, frame);
    let _ = TRANSPARENT;
    c
}

fn draw_bubble(kind: usize) -> Canvas {
    let mut c = Canvas::new(BUBBLE_W, BUBBLE_H);
    let (fill, border, glyph) = match kind {
        // Chat
        0 => (rgb(62, 188, 242), rgb(24, 78, 128), rgb(255, 255, 255)),
        // Approval
        1 => (rgb(248, 176, 52), rgb(124, 68, 12), rgb(38, 24, 8)),
        // Blocker
        2 => (rgb(228, 62, 68), rgb(104, 16, 22), rgb(255, 244, 244)),
        // Deliverable
        _ => (rgb(52, 198, 120), rgb(18, 92, 52), rgb(255, 255, 255)),
    };
    c.border_rect(1, 2, 14, 10, fill, border);
    // Bubble tail.
    c.rect(4, 12, 4, 2, fill);
    c.rect(3, 12, 1, 2, border);
    c.rect(8, 12, 1, 1, border);
    c.rect(4, 14, 3, 1, border);
    match kind {
        0 => {
            c.rect(4, 6, 2, 2, glyph);
            c.rect(7, 6, 2, 2, glyph);
            c.rect(10, 6, 2, 2, glyph);
        }
        1 => {
            c.rect(7, 4, 2, 4, glyph);
            c.rect(7, 9, 2, 2, glyph);
        }
        2 => {
            c.rect(5, 4, 2, 2, glyph);
            c.rect(9, 4, 2, 2, glyph);
            c.rect(7, 6, 2, 2, glyph);
            c.rect(5, 8, 2, 2, glyph);
            c.rect(9, 8, 2, 2, glyph);
        }
        _ => {
            c.set(4, 7, glyph);
            c.set(5, 8, glyph);
            c.set(6, 9, glyph);
            c.set(7, 8, glyph);
            c.set(8, 7, glyph);
            c.set(9, 6, glyph);
            c.set(10, 5, glyph);
        }
    }
    c
}

fn push_region(raw: &mut Vec<u8>, canvas: &Canvas) -> (usize, usize, u32, u32) {
    let offset = raw.len();
    let len = canvas.bgra.len();
    raw.extend_from_slice(&canvas.bgra);
    (offset, len, canvas.w, canvas.h)
}

fn fmt_region(r: (usize, usize, u32, u32)) -> String {
    format!(
        "AtlasRegion {{ offset: {}, len: {}, width: {}, height: {} }}",
        r.0, r.1, r.2, r.3
    )
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let mut raw = Vec::new();
    let mut theme_regions = Vec::with_capacity(NUM_THEMES);
    for t in 0..NUM_THEMES {
        theme_regions.push(push_region(&mut raw, &draw_theme_backdrop(t)));
    }

    let mut human_regions = Vec::with_capacity(NUM_FRAMES);
    for f in 0..NUM_FRAMES {
        human_regions.push(push_region(&mut raw, &draw_human(f)));
    }

    let mut bot_regions = Vec::with_capacity(NUM_THEMES * NUM_STATES * NUM_FRAMES);
    for t in 0..NUM_THEMES {
        for s in 0..NUM_STATES {
            for f in 0..NUM_FRAMES {
                bot_regions.push(push_region(&mut raw, &draw_bot(t, s, f)));
            }
        }
    }

    let mut bubble_regions = Vec::with_capacity(NUM_BUBBLES);
    for b in 0..NUM_BUBBLES {
        bubble_regions.push(push_region(&mut raw, &draw_bubble(b)));
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&raw).expect("zlib encode atlas");
    let compressed = encoder.finish().expect("zlib finish atlas");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("jrpg_atlas.bgra.zlib"), &compressed)
        .expect("write jrpg_atlas.bgra.zlib");

    let mut meta = String::new();
    let _ = writeln!(meta, "pub const TOTAL_RAW_BYTES: usize = {};", raw.len());
    let _ = writeln!(meta, "pub const THEME_BG_W: u32 = {THEME_BG_W};");
    let _ = writeln!(meta, "pub const THEME_BG_H: u32 = {THEME_BG_H};");
    let _ = writeln!(meta, "pub const HUMAN_SPRITE_W: u32 = {HUMAN_W};");
    let _ = writeln!(meta, "pub const HUMAN_SPRITE_H: u32 = {HUMAN_H};");
    let _ = writeln!(meta, "pub const BOT_SPRITE_W: u32 = {BOT_W};");
    let _ = writeln!(meta, "pub const BOT_SPRITE_H: u32 = {BOT_H};");
    let _ = writeln!(meta, "pub const BUBBLE_W: u32 = {BUBBLE_W};");
    let _ = writeln!(meta, "pub const BUBBLE_H: u32 = {BUBBLE_H};");

    let _ = writeln!(meta, "pub const THEME_BACKDROPS: [AtlasRegion; {NUM_THEMES}] = [");
    for r in theme_regions {
        let _ = writeln!(meta, "    {},", fmt_region(r));
    }
    let _ = writeln!(meta, "];");

    let _ = writeln!(meta, "pub const HUMAN_FRAMES: [AtlasRegion; {NUM_FRAMES}] = [");
    for r in human_regions {
        let _ = writeln!(meta, "    {},", fmt_region(r));
    }
    let _ = writeln!(meta, "];");

    let _ = writeln!(
        meta,
        "pub const BOT_FRAMES: [AtlasRegion; {}] = [",
        NUM_THEMES * NUM_STATES * NUM_FRAMES
    );
    for r in bot_regions {
        let _ = writeln!(meta, "    {},", fmt_region(r));
    }
    let _ = writeln!(meta, "];");

    let _ = writeln!(meta, "pub const BUBBLE_SPRITES: [AtlasRegion; {NUM_BUBBLES}] = [");
    for r in bubble_regions {
        let _ = writeln!(meta, "    {},", fmt_region(r));
    }
    let _ = writeln!(meta, "];");

    fs::write(out_dir.join("jrpg_atlas_layout.rs"), meta).expect("write jrpg_atlas_layout.rs");
}
