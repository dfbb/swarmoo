use std::io::Read;

use flate2::read::ZlibDecoder;
use swarmoo_core::{BotState, JrpgTheme};

pub const JETBRAINS_MONO_REGULAR: &[u8] =
    include_bytes!("../../../font/JetBrainsMono-Regular.ttf");
pub const JETBRAINS_MONO_BOLD: &[u8] = include_bytes!("../../../font/JetBrainsMono-Bold.ttf");

const ATLAS_ZLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/jrpg_atlas.bgra.zlib"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasRegion {
    pub offset: usize,
    pub len: usize,
    pub width: u32,
    pub height: u32,
}

include!(concat!(env!("OUT_DIR"), "/jrpg_atlas_layout.rs"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BubbleKind {
    Chat,
    Approval,
    Blocker,
    Deliverable,
}

impl BubbleKind {
    pub const fn index(self) -> usize {
        match self {
            Self::Chat => 0,
            Self::Approval => 1,
            Self::Blocker => 2,
            Self::Deliverable => 3,
        }
    }
}

pub const fn theme_index(theme: JrpgTheme) -> usize {
    match theme {
        JrpgTheme::HeroesDemonLord => 0,
        JrpgTheme::Office => 1,
        JrpgTheme::Classroom => 2,
    }
}

pub const fn state_index(state: BotState) -> usize {
    match state {
        BotState::Idle => 0,
        BotState::Thinking => 1,
        BotState::Coding => 2,
        BotState::Running => 3,
        BotState::Communicating => 4,
        BotState::Reviewing => 5,
        BotState::WaitingHuman => 6,
        BotState::Done => 7,
        BotState::Error => 8,
        BotState::Sleeping => 9,
    }
}

pub const fn theme_backdrop_region(theme: JrpgTheme) -> AtlasRegion {
    THEME_BACKDROPS[theme_index(theme)]
}

pub const fn human_sprite_region(frame: usize) -> AtlasRegion {
    HUMAN_FRAMES[frame % 2]
}

pub const fn bot_sprite_region(theme: JrpgTheme, state: BotState, frame: usize) -> AtlasRegion {
    let idx = (theme_index(theme) * 10 + state_index(state)) * 2 + (frame % 2);
    BOT_FRAMES[idx]
}

pub const fn expression_icon_region(state: BotState) -> AtlasRegion {
    EXPRESSION_ICONS[state_index(state)]
}

pub const fn bubble_sprite_region(kind: BubbleKind) -> AtlasRegion {
    BUBBLE_SPRITES[kind.index()]
}

#[derive(Debug, Clone)]
pub struct SpriteAtlas {
    bgra8: Vec<u8>,
}

impl SpriteAtlas {
    pub fn load_embedded() -> anyhow::Result<Self> {
        let mut decoder = ZlibDecoder::new(ATLAS_ZLIB);
        let mut bgra8 = Vec::with_capacity(TOTAL_RAW_BYTES);
        decoder.read_to_end(&mut bgra8)?;
        if bgra8.len() != TOTAL_RAW_BYTES {
            anyhow::bail!(
                "sprite atlas size mismatch: got {} bytes, expected {}",
                bgra8.len(),
                TOTAL_RAW_BYTES
            );
        }
        Ok(Self { bgra8 })
    }

    pub fn bgra8(&self) -> &[u8] {
        &self.bgra8
    }

    pub const fn raw_compressed_len(&self) -> usize {
        ATLAS_ZLIB.len()
    }

    pub const fn theme_backdrop(&self, theme: JrpgTheme) -> AtlasRegion {
        THEME_BACKDROPS[theme_index(theme)]
    }

    pub const fn human_sprite(&self, frame: usize) -> AtlasRegion {
        HUMAN_FRAMES[frame % 2]
    }

    pub const fn bot_sprite(&self, theme: JrpgTheme, state: BotState, frame: usize) -> AtlasRegion {
        let idx = (theme_index(theme) * 10 + state_index(state)) * 2 + (frame % 2);
        BOT_FRAMES[idx]
    }

    pub const fn expression_icon(&self, state: BotState) -> AtlasRegion {
        EXPRESSION_ICONS[state_index(state)]
    }

    pub const fn bubble_sprite(&self, kind: BubbleKind) -> AtlasRegion {
        BUBBLE_SPRITES[kind.index()]
    }

    pub fn region_bgra(&self, region: AtlasRegion) -> &[u8] {
        &self.bgra8[region.offset..region.offset + region.len]
    }

    pub fn region_color_image(&self, region: AtlasRegion) -> egui::ColorImage {
        let bgra = self.region_bgra(region);
        let mut pixels = Vec::with_capacity((region.width * region.height) as usize);
        for px in bgra.chunks_exact(4) {
            pixels.push(egui::Color32::from_rgba_unmultiplied(
                px[2], px[1], px[0], px[3],
            ));
        }
        egui::ColorImage::new([region.width as usize, region.height as usize], pixels)
    }
}
