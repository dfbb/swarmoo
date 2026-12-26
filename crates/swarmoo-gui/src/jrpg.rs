use std::collections::HashMap;

use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2};
use swarmoo_core::{Bot, BotRole, BotState, EngineKind, JrpgTheme, Locale, i18n};

use crate::assets::{
    AtlasRegion, BubbleKind, SpriteAtlas, bot_sprite_region, bubble_sprite_region,
    expression_icon_region, human_sprite_region, theme_backdrop_region,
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
    pub engine: EngineKind,
    pub role: BotRole,
    pub state: BotState,
    pub sprite: AtlasRegion,
    pub expression: AtlasRegion,
    pub rect: MapRect,
    pub expression_rect: MapRect,
    pub is_focused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedBubble {
    pub id: String,
    pub kind: BubbleKind,
    pub sprite: AtlasRegion,
    pub rect: MapRect,
    pub label: String,
    pub anchored: bool,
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
    let t = anim_tick as f32;
    let sprite_size = (viewport.h * 0.27).clamp(42.0, 58.0);
    let expr_size = (sprite_size * 0.44).clamp(20.0, 26.0);
    let bubble_size = (sprite_size * 0.52).clamp(22.0, 28.0);

    // Place the Human Super-Bot prominently on the left-center staging zone with subtle breathing bob.
    let human_bob = -((anim_tick % 2) as f32) * 1.5;
    let human_rect = MapRect {
        x: viewport.x + viewport.w * 0.08,
        y: (viewport.y + viewport.h * 0.56 - sprite_size * 0.5 + human_bob)
            .clamp(viewport.y + 30.0, (viewport.y + viewport.h - sprite_size - 22.0).max(viewport.y + 30.0)),
        w: sprite_size,
        h: sprite_size,
    };

    let cols = bots.len().max(1).min(5);
    let rows = (bots.len() + cols - 1) / cols;
    let grid_left = viewport.x + viewport.w * 0.26;
    let grid_w = (viewport.w * 0.64).max(sprite_size);
    let grid_top = viewport.y + viewport.h * 0.44;
    let grid_h = (viewport.h * 0.36).max(sprite_size);

    let min_x = viewport.x + 16.0;
    let max_x = (viewport.x + viewport.w - sprite_size - 16.0).max(min_x);
    let min_y = viewport.y + 30.0;
    let max_y = (viewport.y + viewport.h - sprite_size - 22.0).max(min_y);

    let mut placed_bots = Vec::with_capacity(bots.len());
    let mut bot_rects: HashMap<&str, MapRect> = HashMap::new();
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
        let phase = idx as f32 * 1.7 + 0.4;
        let max_wander = if cols <= 1 {
            28.0
        } else {
            (grid_w / cols as f32 * 0.22).clamp(10.0, 26.0)
        };
        let (dx, dy) = match bot.state {
            BotState::Coding | BotState::Running | BotState::Communicating | BotState::Reviewing => (
                (t * 0.42 + phase).sin() * max_wander,
                -((t * 0.84 + phase).sin().abs()) * 4.5,
            ),
            BotState::Thinking => (
                (t * 0.28 + phase).sin() * (max_wander * 0.7),
                -((t * 0.56 + phase).sin().abs()) * 2.5,
            ),
            BotState::WaitingHuman => (0.0, -((t * 0.9 + phase).sin().abs()) * 6.0),
            BotState::Idle => (
                (t * 0.16 + phase).sin() * (max_wander * 0.5),
                -((t * 0.32 + phase).sin().abs()) * 1.8,
            ),
            BotState::Sleeping | BotState::Done | BotState::Error => (0.0, 0.0),
        };
        let cx = grid_left + col_frac * grid_w + dx;
        let cy = grid_top + row_frac * grid_h + dy;
        let rect = MapRect {
            x: (cx - sprite_size * 0.5).clamp(min_x, max_x),
            y: (cy - sprite_size * 0.5).clamp(min_y, max_y),
            w: sprite_size,
            h: sprite_size,
        };
        let expr_bob = if matches!(bot.state, BotState::WaitingHuman | BotState::Error) {
            -((t * 1.1 + phase).sin().abs()) * 3.0
        } else {
            -((t * 0.5 + phase).sin().abs()) * 1.8
        };
        let expression_rect = MapRect {
            x: (rect.x + rect.w - expr_size * 0.42).clamp(
                viewport.x + 6.0,
                (viewport.x + viewport.w - expr_size - 6.0).max(viewport.x + 6.0),
            ),
            y: (rect.y - expr_size * 0.34 + expr_bob).clamp(
                viewport.y + 6.0,
                (viewport.y + viewport.h - expr_size - 6.0).max(viewport.y + 6.0),
            ),
            w: expr_size,
            h: expr_size,
        };
        bot_rects.insert(bot.id.as_str(), rect);
        placed_bots.push(PlacedBot {
            bot_id: bot.id.clone(),
            nickname: bot.nickname.clone(),
            engine: bot.engine,
            role: bot.role,
            state: bot.state,
            sprite: bot_sprite_region(theme, bot.state, frame),
            expression: expression_icon_region(bot.state),
            rect,
            expression_rect,
            is_focused: focused_bot_id == Some(bot.id.as_str()),
        });
    }

    // Anchor bubbles cleanly above their speaker/target sprite (or glide along from->to when both exist).
    let float_offset = if frame == 0 { -2.0 } else { -5.0 };
    let mut speaker_stack: HashMap<&str, usize> = HashMap::new();
    let mut placed_bubbles = Vec::with_capacity(bubbles.len());
    for (idx, msg) in bubbles.iter().enumerate() {
        let from_rect = msg.from_bot_id.as_deref().and_then(|id| {
            if id == "human" {
                Some(human_rect)
            } else {
                bot_rects.get(id).copied()
            }
        });
        let to_rect = msg.to_bot_id.as_deref().and_then(|id| {
            if id == "human" {
                Some(human_rect)
            } else {
                bot_rects.get(id).copied()
            }
        });
        let (bx, by, anchored) = match (from_rect, to_rect) {
            (Some(src), Some(dst)) if msg.from_bot_id != msg.to_bot_id => {
                // Smoothly glide message bubble from sender toward recipient above their heads.
                let progress = ((t * 0.08 + idx as f32 * 0.25) % 1.0).clamp(0.15, 0.85);
                let (sx, sy) = src.center();
                let (dx, dy) = dst.center();
                let x = sx + (dx - sx) * progress - bubble_size * 0.5;
                let arc = -(progress * std::f32::consts::PI).sin() * 8.0;
                let y = sy.min(dy) - sprite_size * 0.5 - bubble_size - 4.0 + arc;
                (x, y, false)
            }
            (Some(anchor), _) | (None, Some(anchor)) => {
                let key = msg
                    .from_bot_id
                    .as_deref()
                    .or(msg.to_bot_id.as_deref())
                    .unwrap_or("human");
                let stack_idx = *speaker_stack.get(key).unwrap_or(&0);
                speaker_stack.insert(key, stack_idx + 1);
                let x_shift = if stack_idx == 0 {
                    0.0
                } else {
                    ((stack_idx as f32) * (bubble_size + 4.0))
                        * if stack_idx % 2 == 1 { 1.0 } else { -1.0 }
                };
                let (ax, _) = anchor.center();
                (
                    ax - bubble_size * 0.5 + x_shift,
                    anchor.y - bubble_size - 4.0 + float_offset,
                    true,
                )
            }
            (None, None) => {
                let (hx, _) = human_rect.center();
                (
                    hx - bubble_size * 0.5 + idx as f32 * (bubble_size + 4.0),
                    human_rect.y - bubble_size - 4.0 + float_offset,
                    true,
                )
            }
        };
        let bx = bx.clamp(
            viewport.x + 8.0,
            (viewport.x + viewport.w - bubble_size - 8.0).max(viewport.x + 8.0),
        );
        let by = by.clamp(
            viewport.y + 4.0,
            (viewport.y + viewport.h - bubble_size - 8.0).max(viewport.y + 4.0),
        );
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
            anchored,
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
    pub fn get_or_load(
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
    // Aspect-ratio-preserving cover crop so pixel-art backdrops never stretch.
    let tex_aspect = layout.backdrop.width as f32 / layout.backdrop.height.max(1) as f32;
    let view_aspect = rect.width() / rect.height().max(1.0);
    let bg_uv = if view_aspect > tex_aspect {
        let vis_h = (tex_aspect / view_aspect).clamp(0.15, 1.0);
        let y0 = ((1.0 - vis_h) * 0.58).clamp(0.0, 1.0 - vis_h);
        Rect::from_min_max(Pos2::new(0.0, y0), Pos2::new(1.0, y0 + vis_h))
    } else {
        let vis_w = (view_aspect / tex_aspect).clamp(0.15, 1.0);
        let x0 = (1.0 - vis_w) * 0.5;
        Rect::from_min_max(Pos2::new(x0, 0.0), Pos2::new(x0 + vis_w, 1.0))
    };
    painter.image(bg_tex.id(), rect, bg_uv, Color32::WHITE);

    // Classic Dragon Quest royal-blue command-window title plaque.
    let dq_navy = Color32::from_rgba_unmultiplied(15, 28, 72, 232);
    let dq_ivory = Color32::from_rgb(245, 239, 224);
    let dq_gold = Color32::from_rgb(252, 214, 96);

    let theme_title = i18n::theme_label(locale, layout.theme);
    let theme_font = egui::FontId::proportional(12.5);
    let theme_galley = painter.layout_no_wrap(theme_title.to_string(), theme_font, dq_ivory);
    let pill_w = (theme_galley.size().x + 20.0).max(78.0);
    let theme_pill = Rect::from_min_size(rect.min + Vec2::new(10.0, 9.0), Vec2::new(pill_w, 22.0));
    painter.rect_filled(theme_pill, 3.0, dq_navy);
    painter.rect_stroke(theme_pill, 3.0, Stroke::new(1.5, dq_ivory), StrokeKind::Inside);
    painter.galley(
        Pos2::new(
            theme_pill.min.x + 10.0,
            theme_pill.center().y - theme_galley.size().y * 0.5,
        ),
        theme_galley,
        dq_ivory,
    );

    // Draw Human Super-Bot with grounded pixel shadow and Dragon Quest gold command nameplate.
    let human_tex = cache.get_or_load(ui.ctx(), atlas, layout.human.sprite);
    let human_rect = layout.human.rect.to_egui();
    let human_shadow = Rect::from_center_size(
        Pos2::new(human_rect.center().x, human_rect.max.y - 2.0),
        Vec2::new(human_rect.width() * 0.68, 8.0),
    );
    painter.rect_filled(
        human_shadow,
        4.0,
        Color32::from_rgba_unmultiplied(8, 12, 24, 130),
    );
    painter.image(human_tex.id(), human_rect, uv, Color32::WHITE);
    let human_pill = Rect::from_center_size(
        Pos2::new(human_rect.center().x, human_rect.max.y + 11.0),
        Vec2::new(72.0, 17.0),
    );
    painter.rect_filled(human_pill, 3.0, dq_navy);
    painter.rect_stroke(human_pill, 3.0, Stroke::new(1.5, dq_gold), StrokeKind::Inside);
    painter.text(
        human_pill.center(),
        egui::Align2::CENTER_CENTER,
        "★ HUMAN",
        egui::FontId::proportional(10.5),
        dq_gold,
    );

    // Draw Bots with ground shadows, DQ sprites, floating Dragon Quest expression icons, and DQ nameplates.
    for bot in &layout.bots {
        let bot_rect = bot.rect.to_egui();
        let engine_color = match bot.engine {
            EngineKind::Codex => Color32::from_rgb(52, 211, 153),
            EngineKind::ClaudeCode => Color32::from_rgb(245, 158, 11),
            EngineKind::Agy => Color32::from_rgb(56, 189, 248),
            EngineKind::OpenCode => Color32::from_rgb(167, 139, 250),
            EngineKind::Pi => Color32::from_rgb(244, 114, 182),
            EngineKind::DshTui => Color32::from_rgb(148, 163, 184),
        };
        let engine_short = match bot.engine {
            EngineKind::Codex => "Codex",
            EngineKind::ClaudeCode => "Claude",
            EngineKind::Agy => "AGY",
            EngineKind::OpenCode => "OpenCode",
            EngineKind::Pi => "Pi",
            EngineKind::DshTui => "dsh",
        };
        let shadow = Rect::from_center_size(
            Pos2::new(bot_rect.center().x, bot_rect.max.y - 2.0),
            Vec2::new(bot_rect.width() * 0.66, 8.0),
        );
        painter.rect_filled(
            shadow,
            4.0,
            Color32::from_rgba_unmultiplied(8, 12, 24, 128),
        );
        if bot.is_focused {
            painter.rect_stroke(
                shadow.expand2(Vec2::new(4.0, 2.0)),
                5.0,
                Stroke::new(2.0, dq_gold),
                StrokeKind::Outside,
            );
        }
        let tex = cache.get_or_load(ui.ctx(), atlas, bot.sprite);
        painter.image(tex.id(), bot_rect, uv, Color32::WHITE);

        // Floating Dragon Quest expression emote badge at upper-right shoulder.
        let expr_rect = bot.expression_rect.to_egui();
        let expr_tex = cache.get_or_load(ui.ctx(), atlas, bot.expression);
        painter.image(expr_tex.id(), expr_rect, uv, Color32::WHITE);

        let label = format!(
            "{} · {} · {}",
            bot.nickname,
            engine_short,
            i18n::bot_state_label(locale, bot.state)
        );
        let label_galley = painter.layout_no_wrap(label, egui::FontId::proportional(10.5), dq_ivory);
        let pill_w = (label_galley.size().x + 22.0).clamp(74.0, (rect.width() - 18.0).max(74.0));
        let cx = bot_rect.center().x.clamp(
            rect.min.x + pill_w * 0.5 + 8.0,
            (rect.max.x - pill_w * 0.5 - 8.0).max(rect.min.x + pill_w * 0.5 + 8.0),
        );
        let pill = Rect::from_center_size(
            Pos2::new(cx, bot_rect.max.y + 11.0),
            Vec2::new(pill_w, 17.5),
        );
        painter.rect_filled(pill, 3.0, dq_navy);
        painter.rect_stroke(
            pill,
            3.0,
            Stroke::new(1.5, if bot.is_focused { dq_gold } else { dq_ivory }),
            StrokeKind::Inside,
        );
        painter.circle_filled(
            Pos2::new(pill.min.x + 8.0, pill.center().y),
            3.0,
            engine_color,
        );
        painter.galley(
            Pos2::new(
                pill.min.x + 15.0,
                pill.center().y - label_galley.size().y * 0.5,
            ),
            label_galley,
            dq_ivory,
        );
    }

    // Draw aligned Dragon Quest flying message emblems above characters.
    for bubble in &layout.bubbles {
        let b_rect = bubble.rect.to_egui();
        let tex = cache.get_or_load(ui.ctx(), atlas, bubble.sprite);
        painter.image(tex.id(), b_rect, uv, Color32::WHITE);
    }

    // Outer classic Dragon Quest double-bordered RPG window frame.
    painter.rect_stroke(
        rect.shrink(1.0),
        4.0,
        Stroke::new(3.0, Color32::from_rgb(13, 27, 68)),
        StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect.shrink(3.5),
        3.0,
        Stroke::new(1.5, dq_ivory),
        StrokeKind::Inside,
    );

    if response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        return hit_test_map(layout, pos.x, pos.y);
    }
    None
}
