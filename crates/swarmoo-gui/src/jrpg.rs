use std::collections::HashMap;

use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2};
use swarmoo_core::{Bot, BotRole, BotState, JrpgTheme, Locale, i18n};

use crate::assets::{
    AtlasRegion, BubbleKind, SpriteAtlas, bot_sprite_region, bubble_sprite_region,
    human_sprite_region, theme_backdrop_region,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl MapRect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    fn to_egui(self) -> Rect {
        Rect::from_min_size(Pos2::new(self.x, self.y), Vec2::new(self.w, self.h))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BubbleMessage {
    pub id: String,
    pub kind: BubbleKind,
    pub from_bot_id: Option<String>,
    pub to_bot_id: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedHuman {
    pub rect: MapRect,
    pub sprite: AtlasRegion,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedBot {
    pub bot_id: String,
    pub nickname: String,
    pub role: BotRole,
    pub state: BotState,
    pub sprite: AtlasRegion,
    pub rect: MapRect,
    pub is_focused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedBubble {
    pub id: String,
    pub kind: BubbleKind,
    pub sprite: AtlasRegion,
    pub rect: MapRect,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MapLayout {
    pub theme: JrpgTheme,
    pub viewport: MapRect,
    pub backdrop: AtlasRegion,
    pub human: PlacedHuman,
    pub bots: Vec<PlacedBot>,
    pub bubbles: Vec<PlacedBubble>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapHit {
    FocusBot(String),
    OpenMessage { chat_or_inbox_id: String },
}

pub fn build_map_layout(
    theme: JrpgTheme,
    viewport: MapRect,
    bots: &[Bot],
    bubbles: &[BubbleMessage],
    focused_bot_id: Option<&str>,
    anim_tick: u64,
) -> MapLayout {
    let frame = (anim_tick % 2) as usize;
    let sprite_size = (viewport.h * 0.16).clamp(32.0, 64.0);
    let bubble_size = (sprite_size * 0.52).clamp(20.0, 34.0);

    // Place the Human Super-Bot prominently on the left-center staging zone.
    let human_rect = MapRect {
        x: viewport.x + viewport.w * 0.08,
        y: viewport.y + viewport.h * 0.54 - sprite_size * 0.5,
        w: sprite_size,
        h: sprite_size,
    };

    let cols = bots.len().max(1).min(5);
    let rows = (bots.len() + cols - 1) / cols;
    let grid_left = viewport.x + viewport.w * 0.25;
    let grid_w = (viewport.w * 0.68).max(sprite_size);
    let grid_top = viewport.y + viewport.h * 0.38;
    let grid_h = (viewport.h * 0.50).max(sprite_size);

    let mut placed_bots = Vec::with_capacity(bots.len());
    let mut bot_centers: HashMap<&str, (f32, f32)> = HashMap::new();
    for (idx, bot) in bots.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let col_frac = if cols <= 1 {
            0.5
        } else {
            col as f32 / (cols - 1) as f32
        };
        let row_frac = if rows <= 1 {
            0.5
        } else {
            row as f32 / (rows - 1) as f32
        };
        let cx = grid_left + col_frac * grid_w;
        let cy = grid_top + row_frac * grid_h;
        let rect = MapRect {
            x: cx - sprite_size * 0.5,
            y: cy - sprite_size * 0.5,
            w: sprite_size,
            h: sprite_size,
        };
        bot_centers.insert(bot.id.as_str(), rect.center());
        placed_bots.push(PlacedBot {
            bot_id: bot.id.clone(),
            nickname: bot.nickname.clone(),
            role: bot.role,
            state: bot.state,
            sprite: bot_sprite_region(theme, bot.state, frame),
            rect,
            is_focused: focused_bot_id == Some(bot.id.as_str()),
        });
    }

    let human_center = human_rect.center();
    let float_offset = if frame == 0 { -6.0 } else { -12.0 };
    let mut placed_bubbles = Vec::with_capacity(bubbles.len());
    for (idx, msg) in bubbles.iter().enumerate() {
        let start = msg
            .from_bot_id
            .as_deref()
            .and_then(|id| bot_centers.get(id).copied())
            .unwrap_or((viewport.x + viewport.w * 0.55, viewport.y + viewport.h * 0.45));
        let end = msg
            .to_bot_id
            .as_deref()
            .and_then(|id| bot_centers.get(id).copied())
            .unwrap_or(human_center);
        let t = 0.45 + ((idx as f32 * 0.17) % 0.3) - 0.15;
        let bx = start.0 + (end.0 - start.0) * t - bubble_size * 0.5;
        let by = start.1 + (end.1 - start.1) * t - sprite_size * 0.72 + float_offset
            - (idx % 3) as f32 * (bubble_size * 0.55);
        let bx = bx.clamp(viewport.x + 8.0, (viewport.x + viewport.w - bubble_size - 8.0).max(viewport.x));
        let by = by.clamp(viewport.y + 8.0, (viewport.y + viewport.h - bubble_size - 8.0).max(viewport.y));
        placed_bubbles.push(PlacedBubble {
            id: msg.id.clone(),
            kind: msg.kind,
            sprite: bubble_sprite_region(msg.kind),
            rect: MapRect {
                x: bx,
                y: by,
                w: bubble_size,
                h: bubble_size,
            },
            label: msg.label.clone(),
        });
    }

    MapLayout {
        theme,
        viewport,
        backdrop: theme_backdrop_region(theme),
        human: PlacedHuman {
            rect: human_rect,
            sprite: human_sprite_region(frame),
        },
        bots: placed_bots,
        bubbles: placed_bubbles,
    }
}

pub fn hit_test_map(layout: &MapLayout, x: f32, y: f32) -> Option<MapHit> {
    // Flying bubbles sit in the foreground layer so users can click them even near Bots.
    for bubble in layout.bubbles.iter().rev() {
        if bubble.rect.contains(x, y) {
            return Some(MapHit::OpenMessage {
                chat_or_inbox_id: bubble.id.clone(),
            });
        }
    }
    for bot in layout.bots.iter().rev() {
        if bot.rect.contains(x, y) {
            return Some(MapHit::FocusBot(bot.bot_id.clone()));
        }
    }
    None
}

#[derive(Default)]
pub struct SpriteTextureCache {
    textures: HashMap<(usize, usize), TextureHandle>,
}

impl SpriteTextureCache {
    fn get_or_load(
        &mut self,
        ctx: &egui::Context,
        atlas: &SpriteAtlas,
        region: AtlasRegion,
    ) -> TextureHandle {
        self.textures
            .entry((region.offset, region.len))
            .or_insert_with(|| {
                let image = atlas.region_color_image(region);
                ctx.load_texture(
                    format!("jrpg_{}_{}", region.offset, region.len),
                    image,
                    TextureOptions::NEAREST,
                )
            })
            .clone()
    }
}

pub fn render_jrpg_map(
    ui: &mut Ui,
    atlas: &SpriteAtlas,
    cache: &mut SpriteTextureCache,
    layout: &MapLayout,
    locale: Locale,
) -> Option<MapHit> {
    let rect = layout.viewport.to_egui();
    let response = ui.allocate_rect(rect, egui::Sense::click());
    let painter = ui.painter_at(rect);

    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let bg_tex = cache.get_or_load(ui.ctx(), atlas, layout.backdrop);
    painter.image(bg_tex.id(), rect, uv, Color32::WHITE);

    // Draw theme header pill.
    painter.rect_filled(
        Rect::from_min_size(rect.min + Vec2::new(8.0, 8.0), Vec2::new(176.0, 22.0)),
        4.0,
        Color32::from_rgba_unmultiplied(18, 22, 32, 200),
    );
    painter.text(
        rect.min + Vec2::new(16.0, 19.0),
        egui::Align2::LEFT_CENTER,
        i18n::theme_label(locale, layout.theme),
        egui::FontId::proportional(13.0),
        Color32::from_rgb(244, 240, 220),
    );

    // Draw Human Super-Bot.
    let human_tex = cache.get_or_load(ui.ctx(), atlas, layout.human.sprite);
    let human_rect = layout.human.rect.to_egui();
    painter.image(human_tex.id(), human_rect, uv, Color32::WHITE);
    painter.text(
        Pos2::new(human_rect.center().x, human_rect.max.y + 8.0),
        egui::Align2::CENTER_CENTER,
        "HUMAN ★",
        egui::FontId::monospace(10.0),
        Color32::from_rgb(255, 224, 112),
    );

    // Draw Bots and state badges.
    for bot in &layout.bots {
        let bot_rect = bot.rect.to_egui();
        if bot.is_focused {
            painter.rect_stroke(
                bot_rect.expand(3.0),
                4.0,
                Stroke::new(2.0, Color32::from_rgb(92, 222, 255)),
                StrokeKind::Outside,
            );
        }
        let tex = cache.get_or_load(ui.ctx(), atlas, bot.sprite);
        painter.image(tex.id(), bot_rect, uv, Color32::WHITE);
        let label = format!("{} · {}", bot.nickname, i18n::bot_state_label(locale, bot.state));
        painter.text(
            Pos2::new(bot_rect.center().x, bot_rect.max.y + 8.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::monospace(10.0),
            Color32::WHITE,
        );
    }

    // Draw flying message bubbles.
    for bubble in &layout.bubbles {
        let tex = cache.get_or_load(ui.ctx(), atlas, bubble.sprite);
        painter.image(tex.id(), bubble.rect.to_egui(), uv, Color32::WHITE);
    }

    if response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        return hit_test_map(layout, pos.x, pos.y);
    }
    None
}
