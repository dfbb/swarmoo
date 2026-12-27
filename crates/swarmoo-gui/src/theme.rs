use std::path::Path;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame, Layout,
    Margin, RichText, Stroke, TextWrapMode, Visuals,
};
use swarmoo_core::{BotState, EngineKind, Locale, TaskStatus, i18n};

use crate::assets::{JETBRAINS_MONO_BOLD, JETBRAINS_MONO_REGULAR};
use crate::controller::{ToastLevel, ToastMessage};

// Cohesive semantic dark palette.
pub const BG_APP: Color32 = Color32::from_rgb(13, 17, 23);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(18, 23, 32);
pub const BG_BAR: Color32 = Color32::from_rgb(16, 21, 29);
pub const BG_SURFACE: Color32 = Color32::from_rgb(22, 28, 39);
pub const BG_SURFACE_HOVER: Color32 = Color32::from_rgb(30, 38, 53);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(28, 36, 50);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 54, 72);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(68, 84, 110);

pub const ACCENT: Color32 = Color32::from_rgb(59, 130, 246);
pub const ACCENT_FILL: Color32 = Color32::from_rgb(37, 99, 235);
pub const SUCCESS: Color32 = Color32::from_rgb(52, 211, 153);
pub const WARNING: Color32 = Color32::from_rgb(245, 158, 11);
pub const DANGER: Color32 = Color32::from_rgb(248, 113, 113);
pub const PURPLE: Color32 = Color32::from_rgb(167, 139, 250);
pub const SKY: Color32 = Color32::from_rgb(56, 189, 248);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 246, 252);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(192, 204, 220);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(139, 154, 175);
pub const TEXT_DIM: Color32 = Color32::from_rgb(104, 119, 140);

pub const TOAST_ANCHOR_OFFSET: egui::Vec2 = egui::vec2(-16.0, -68.0);

pub fn engine_display(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::ClaudeCode => "Claude Code",
        EngineKind::Codex => "Codex",
        EngineKind::Agy => "AGY",
        EngineKind::OpenCode => "OpenCode",
        EngineKind::Pi => "Pi",
        EngineKind::DshTui => "dsh-tui",
    }
}

pub fn engine_short(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::ClaudeCode => "Claude",
        EngineKind::Codex => "Codex",
        EngineKind::Agy => "AGY",
        EngineKind::OpenCode => "OpenCode",
        EngineKind::Pi => "Pi",
        EngineKind::DshTui => "dsh",
    }
}

pub fn engine_color(engine: EngineKind) -> Color32 {
    match engine {
        EngineKind::Codex => SUCCESS,
        EngineKind::ClaudeCode => WARNING,
        EngineKind::Agy => SKY,
        EngineKind::OpenCode => PURPLE,
        EngineKind::Pi => Color32::from_rgb(244, 114, 182),
        EngineKind::DshTui => TEXT_MUTED,
    }
}

pub fn state_color(state: BotState) -> Color32 {
    match state {
        BotState::Idle => SUCCESS,
        BotState::Thinking | BotState::WaitingHuman => WARNING,
        BotState::Coding | BotState::Running | BotState::Communicating => SKY,
        BotState::Reviewing => PURPLE,
        BotState::Done => TEXT_MUTED,
        BotState::Error => DANGER,
        BotState::Sleeping => Color32::from_rgb(129, 140, 248),
    }
}

pub fn task_status_color(status: TaskStatus) -> Color32 {
    match status {
        TaskStatus::Done => SUCCESS,
        TaskStatus::Blocked | TaskStatus::Escalated => DANGER,
        TaskStatus::InProgress | TaskStatus::Ratcheting => SKY,
        TaskStatus::ReadyForReview | TaskStatus::Reviewing | TaskStatus::RaceJudging => PURPLE,
        TaskStatus::Rework => WARNING,
        TaskStatus::Pending => TEXT_MUTED,
    }
}

pub fn format_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string())
}

pub fn apply_swarmoo_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_APP;
    visuals.panel_fill = BG_SIDEBAR;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.extreme_bg_color = Color32::from_rgb(10, 13, 19);
    visuals.selection.bg_fill = ACCENT_FILL;
    visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(147, 197, 253));
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(28, 36, 50);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 49, 68);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.bg_fill = Color32::from_rgb(48, 62, 86);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.window_corner_radius = CornerRadius::same(8);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals);

    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.spacing.item_spacing = egui::vec2(8.0, 7.0);
        s.spacing.button_padding = egui::vec2(10.0, 6.0);
        s.spacing.interact_size.y = 28.0;
        s.text_styles.insert(
            egui::TextStyle::Body,
            egui::FontId::new(13.5, FontFamily::Proportional),
        );
        s.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::new(13.0, FontFamily::Proportional),
        );
        s.text_styles.insert(
            egui::TextStyle::Small,
            egui::FontId::new(12.2, FontFamily::Proportional),
        );
        s.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::new(18.0, FontFamily::Proportional),
        );
        s.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::new(12.5, FontFamily::Monospace),
        );
    });
}

fn load_system_ui_proportional_font() -> Option<Vec<u8>> {
    let candidates: &[&str] = &[
        // macOS native San Francisco / Helvetica Neue
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/HelveticaNeue.ttc",
        // Windows
        "C:\\Windows\\Fonts\\segoeui.ttf",
        // Linux
        "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in candidates {
        if Path::new(path).is_file()
            && let Ok(bytes) = std::fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

fn load_system_cjk_font() -> Option<Vec<u8>> {
    let candidates: &[&str] = &[
        // macOS crisp CJK
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/Library/Fonts/Arial Unicode.ttf",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        // Windows
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        // Linux
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    ];
    for path in candidates {
        if Path::new(path).is_file()
            && let Ok(bytes) = std::fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

fn load_system_symbol_font() -> Option<Vec<u8>> {
    let candidates: &[&str] = &[
        "/System/Library/Fonts/Apple Symbols.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in candidates {
        if Path::new(path).is_file()
            && let Ok(bytes) = std::fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

/// Installs native proportional UI typography (SFNS + CJK) for readable chrome and prose,
/// while preserving embedded JetBrains Mono strictly for terminals, code editors, and diffs.
pub fn install_embedded_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "jetbrains_regular".into(),
        Arc::new(FontData::from_static(JETBRAINS_MONO_REGULAR)),
    );
    fonts.font_data.insert(
        "jetbrains_bold".into(),
        Arc::new(FontData::from_static(JETBRAINS_MONO_BOLD)),
    );
    let has_ui_prop = if let Some(bytes) = load_system_ui_proportional_font() {
        fonts
            .font_data
            .insert("system_ui_prop".into(), Arc::new(FontData::from_owned(bytes)));
        true
    } else {
        false
    };
    let has_cjk = if let Some(cjk_bytes) = load_system_cjk_font() {
        fonts
            .font_data
            .insert("system_cjk".into(), Arc::new(FontData::from_owned(cjk_bytes)));
        true
    } else {
        false
    };
    let has_symbols = if let Some(sym_bytes) = load_system_symbol_font() {
        fonts.font_data.insert(
            "system_symbols".into(),
            Arc::new(FontData::from_owned(sym_bytes)),
        );
        true
    } else {
        false
    };

    // Monospace family: JetBrains Mono first -> CJK -> Symbols.
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    mono.insert(0, "jetbrains_regular".into());
    let mut mono_idx = 1;
    if has_cjk {
        mono.insert(mono_idx, "system_cjk".into());
        mono_idx += 1;
    }
    if has_symbols {
        mono.insert(mono_idx, "system_symbols".into());
    }

    // Proportional family: native system sans-serif -> CJK -> egui default proportional -> Symbols.
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    let mut prop_idx = 0;
    if has_ui_prop {
        prop.insert(prop_idx, "system_ui_prop".into());
        prop_idx += 1;
    }
    if has_cjk {
        prop.insert(prop_idx, "system_cjk".into());
        prop_idx += 1;
    }
    if has_symbols {
        prop.insert(prop_idx, "system_symbols".into());
    }

    let mut bold_chain = vec!["jetbrains_bold".into(), "jetbrains_regular".into()];
    if has_cjk {
        bold_chain.push("system_cjk".into());
    }
    if has_symbols {
        bold_chain.push("system_symbols".into());
    }
    if let Some(mono_list) = fonts.families.get(&FontFamily::Monospace) {
        for f in mono_list {
            if !bold_chain.contains(f) {
                bold_chain.push(f.clone());
            }
        }
    }
    fonts
        .families
        .insert(FontFamily::Name("jetbrains_bold".into()), bold_chain);
    ctx.set_fonts(fonts);
}

pub fn card_frame(highlighted: bool) -> Frame {
    Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(
            1.0,
            if highlighted { ACCENT } else { BORDER_SUBTLE },
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

pub fn subtle_card_frame(selected: bool) -> Frame {
    Frame::new()
        .fill(if selected {
            Color32::from_rgb(28, 41, 64)
        } else {
            Color32::from_rgb(19, 25, 35)
        })
        .stroke(Stroke::new(
            1.0,
            if selected {
                ACCENT
            } else {
                Color32::from_rgb(38, 47, 64)
            },
        ))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(9))
}

/// Renders a card with a crisp semantic left accent border (e.g. Blocker=Red, Approval=Amber).
pub fn accent_card(
    ui: &mut egui::Ui,
    stripe_color: Color32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let resp = Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin {
            left: 14,
            right: 12,
            top: 10,
            bottom: 10,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
    let r = resp.response.rect;
    let stripe = egui::Rect::from_min_max(
        egui::pos2(r.min.x + 1.0, r.min.y + 4.0),
        egui::pos2(r.min.x + 4.5, r.max.y - 4.0),
    );
    ui.painter()
        .rect_filled(stripe, CornerRadius::same(2), stripe_color);
}

pub fn accent_button(text: impl Into<String>) -> egui::Button<'static> {
    accent_button_if(text, true)
}

pub fn accent_button_if(text: impl Into<String>, enabled: bool) -> egui::Button<'static> {
    if enabled {
        egui::Button::new(RichText::new(text.into()).color(Color32::WHITE).strong())
            .fill(ACCENT_FILL)
            .stroke(Stroke::new(1.0, ACCENT))
            .corner_radius(CornerRadius::same(6))
    } else {
        egui::Button::new(RichText::new(text.into()).color(Color32::from_rgb(138, 152, 174)))
            .fill(Color32::from_rgb(32, 40, 54))
            .stroke(Stroke::new(1.0, Color32::from_rgb(52, 63, 82)))
            .corner_radius(CornerRadius::same(6))
    }
}

/// Primary CTA button that automatically shows an explanatory hover tooltip when disabled.
pub fn primary_cta(
    ui: &mut egui::Ui,
    text: impl Into<String>,
    enabled: bool,
    disabled_hint: &str,
) -> egui::Response {
    let resp = ui.add_enabled(enabled, accent_button_if(text, enabled));
    if !enabled && !disabled_hint.is_empty() {
        resp.on_disabled_hover_text(disabled_hint)
    } else {
        resp
    }
}

/// Single-line non-wrapping pill badge. Never crushes vertically into 1-char strips.
pub fn badge(ui: &mut egui::Ui, text: impl Into<String>, color: Color32) {
    let label = text.into();
    Frame::new()
        .fill(color.linear_multiply(0.18))
        .stroke(Stroke::new(1.0, color.linear_multiply(0.55)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(label).small().strong().color(color))
                    .wrap_mode(TextWrapMode::Extend),
            );
        });
}

/// Styled segmented control with crisp container background and unmistakable button affordance.
/// Shrink-wraps tightly in BOTH left-to-right AND right-to-left toolbars (never stretches across available_width!).
pub fn segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    let is_rtl = ui.layout().main_dir() == egui::Direction::RightToLeft;
    Frame::new()
        .fill(Color32::from_rgb(16, 21, 30))
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let mut render_btn = |ui: &mut egui::Ui, val: &T, label: &str| {
                let active = *current == *val;
                let btn = egui::Button::new(
                    RichText::new(label)
                        .small()
                        .strong()
                        .color(if active { Color32::WHITE } else { TEXT_SECONDARY }),
                )
                .fill(if active {
                    ACCENT_FILL
                } else {
                    Color32::TRANSPARENT
                })
                .stroke(if active {
                    Stroke::new(1.0, ACCENT)
                } else {
                    Stroke::NONE
                })
                .corner_radius(CornerRadius::same(4))
                .min_size(egui::vec2(0.0, 24.0));
                if ui.add(btn).clicked() && !active {
                    *current = *val;
                    changed = true;
                }
            };
            if is_rtl {
                for (val, label) in options.iter().rev() {
                    render_btn(ui, val, label);
                }
            } else {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (val, label) in options {
                        render_btn(ui, val, label);
                    }
                });
            }
        });
    changed
}

/// Left-aligned sidebar navigation row with optional right-aligned count pill and active accent bar.
pub fn sidebar_nav_row(
    ui: &mut egui::Ui,
    label: &str,
    count_badge: Option<(String, Color32)>,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let desired = egui::vec2(ui.available_width(), 30.0);
    let (rect, resp) = ui.allocate_exact_size(
        desired,
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let bg = if selected {
        Color32::from_rgb(30, 58, 110)
    } else if enabled && resp.hovered() {
        BG_SURFACE_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let border = if selected {
        Stroke::new(1.0, Color32::from_rgb(59, 130, 246).linear_multiply(0.75))
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, CornerRadius::same(6), bg, border, egui::StrokeKind::Inside);

    if selected {
        let bar = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + 2.0, rect.min.y + 6.0),
            egui::pos2(rect.min.x + 5.0, rect.max.y - 6.0),
        );
        ui.painter()
            .rect_filled(bar, CornerRadius::same(2), ACCENT);
    }

    let text_color = if !enabled {
        TEXT_DIM
    } else if selected {
        Color32::WHITE
    } else {
        TEXT_SECONDARY
    };

    let content_rect = rect.shrink2(egui::vec2(10.0, 0.0));
    let label_rect = if let Some((badge_txt, badge_col)) = count_badge {
        if badge_txt == "●" {
            let dot_center = egui::pos2(content_rect.max.x - 6.0, content_rect.center().y);
            ui.painter().circle_filled(dot_center, 3.5, badge_col);
            egui::Rect::from_min_max(
                content_rect.min,
                egui::pos2((content_rect.max.x - 16.0).max(content_rect.min.x), content_rect.max.y),
            )
        } else {
            let est_w = (badge_txt.chars().count() as f32 * 7.5 + 16.0).clamp(24.0, 56.0);
            let badge_rect = egui::Rect::from_min_max(
                egui::pos2((content_rect.max.x - est_w).max(content_rect.min.x), content_rect.min.y),
                content_rect.max,
            );
            let mut bchild = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(badge_rect)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            Frame::new()
                .fill(badge_col.linear_multiply(0.22))
                .stroke(Stroke::new(1.0, badge_col.linear_multiply(0.55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(6, 1))
                .show(&mut bchild, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(badge_txt)
                                .small()
                                .strong()
                                .color(badge_col),
                        )
                        .selectable(false)
                        .wrap_mode(TextWrapMode::Extend),
                    );
                });
            egui::Rect::from_min_max(
                content_rect.min,
                egui::pos2((badge_rect.min.x - 6.0).max(content_rect.min.x), content_rect.max.y),
            )
        }
    } else {
        content_rect
    };

    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(label_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.add(
        egui::Label::new(
            RichText::new(label)
                .color(text_color)
                .strong(),
        )
        .selectable(false)
        .truncate(),
    );
    resp
}

/// Inline 2-click safety confirmation for destructive actions (no jarring modal popup).
pub fn confirm_danger_button(
    ui: &mut egui::Ui,
    pending_key: &mut Option<String>,
    item_key: &str,
    loc: Locale,
) -> bool {
    confirm_danger_action_button(
        ui,
        pending_key,
        item_key,
        i18n::t(loc, "action.delete"),
        i18n::t(loc, "action.confirm_delete"),
        true,
        loc,
    )
}

/// Inline 2-click safety confirmation for custom-labeled destructive actions (e.g. Reset Override).
pub fn confirm_danger_action_button(
    ui: &mut egui::Ui,
    pending_key: &mut Option<String>,
    item_key: &str,
    idle_label: &str,
    confirm_label: &str,
    enabled: bool,
    loc: Locale,
) -> bool {
    let is_armed = enabled && pending_key.as_deref() == Some(item_key);
    if is_armed {
        let mut confirmed = false;
        if ui
            .add(
                egui::Button::new(
                    RichText::new(confirm_label)
                        .small()
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(Color32::from_rgb(185, 28, 28))
                .stroke(Stroke::new(1.0, DANGER))
                .corner_radius(CornerRadius::same(5)),
            )
            .clicked()
        {
            *pending_key = None;
            confirmed = true;
        }
        if ui
            .small_button(i18n::t(loc, "action.cancel"))
            .clicked()
        {
            *pending_key = None;
        }
        confirmed
    } else {
        if ui
            .add_enabled(
                enabled,
                egui::Button::new(RichText::new(idle_label).color(if enabled {
                    DANGER
                } else {
                    TEXT_DIM
                })),
            )
            .clicked()
        {
            *pending_key = Some(item_key.to_string());
        }
        false
    }
}

/// Floating bottom-right toast overlay (auto-dismissed via controller timer).
pub fn render_toast_overlay(ctx: &egui::Context, toast: &mut Option<ToastMessage>, now_secs: f64) {
    let Some(t) = toast.clone() else {
        return;
    };
    let ttl = match t.level {
        ToastLevel::Error => 8.0,
        ToastLevel::Warning => 6.0,
        ToastLevel::Success | ToastLevel::Info => 4.2,
    };
    if t.created_at_secs > 0.0 && now_secs - t.created_at_secs > ttl {
        *toast = None;
        return;
    }
    let accent = match t.level {
        ToastLevel::Success => SUCCESS,
        ToastLevel::Info => SKY,
        ToastLevel::Warning => WARNING,
        ToastLevel::Error => DANGER,
    };
    let mut dismiss = false;
    egui::Area::new(egui::Id::unique("swarmoo_toast_overlay"))
        .anchor(egui::Align2::RIGHT_BOTTOM, TOAST_ANCHOR_OFFSET)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            Frame::new()
                .fill(Color32::from_rgb(20, 27, 38))
                .stroke(Stroke::new(1.2, accent.linear_multiply(0.85)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: Color32::from_black_alpha(120),
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").color(accent));
                        ui.label(
                            RichText::new(&t.text)
                                .color(TEXT_PRIMARY)
                                .size(13.0),
                        );
                        if ui
                            .add(
                                egui::Button::new(RichText::new("×").color(TEXT_MUTED))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            dismiss = true;
                        }
                    });
                });
        });
    if dismiss {
        *toast = None;
    }
}
