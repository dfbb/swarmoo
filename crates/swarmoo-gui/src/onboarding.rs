use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, RichText};
use swarmoo_core::{BindingScope, JrpgTheme, Locale, ProjectSpec, SafetyMode, i18n};

use crate::controller::{
    FocusTarget, GuiController, NavTab, infer_project_name_from_path, natural_sort_key,
};
use crate::theme::{
    ACCENT, BG_SURFACE, BORDER_SUBTLE, DANGER, SKY, SUCCESS, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, WARNING, badge, card_frame, confirm_danger_button, primary_cta,
    segmented_control,
};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct DroppedImport {
    pub skill_dirs: Vec<PathBuf>,
    pub projects: Vec<ProjectSpec>,
}

fn has_direct_skill_child(dir: &Path) -> bool {
    std::fs::read_dir(dir).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                return false;
            }
            let p = entry.path();
            p.is_dir() && p.join("SKILL.md").exists()
        })
    })
}

fn make_project_spec(dir: &Path) -> ProjectSpec {
    let name = infer_project_name_from_path(&dir.display().to_string());
    ProjectSpec {
        id: None,
        name: if name.is_empty() {
            "project".into()
        } else {
            name
        },
        primary_repo_path: dir.to_path_buf(),
        readonly_repos: vec![],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::Office,
        template_source: None,
        config_json: None,
        spawn_admin: false,
    }
}

/// Classifies Finder-dropped or multi-selected folders into skill dirs/packs vs 1..N project repos.
pub fn classify_dropped_paths(paths: &[PathBuf]) -> DroppedImport {
    let mut out = DroppedImport::default();
    for path in paths {
        if !path.is_dir() {
            continue;
        }
        if path.join("SKILL.md").exists() || has_direct_skill_child(path) {
            out.skill_dirs.push(path.clone());
            continue;
        }
        if path.join(".git").exists() {
            out.projects.push(make_project_spec(path));
            continue;
        }
        let has_single_repo_marker = [
            "Cargo.toml",
            "package.json",
            "pyproject.toml",
            "go.mod",
            "Makefile",
            "src",
            "crates",
        ]
        .iter()
        .any(|m| path.join(m).exists());
        let mut child_dirs: Vec<PathBuf> = std::fs::read_dir(path)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name();
                if n.to_string_lossy().starts_with('.') {
                    return None;
                }
                let p = e.path();
                p.is_dir().then_some(p)
            })
            .collect();
        child_dirs.sort_by_key(|p| natural_sort_key(&p.file_name().unwrap_or_default().to_string_lossy()));
        let has_git_child = child_dirs.iter().any(|c| c.join(".git").exists());
        if has_git_child || (!has_single_repo_marker && child_dirs.len() >= 2) {
            for child in child_dirs {
                out.projects.push(make_project_spec(&child));
            }
        } else {
            out.projects.push(make_project_spec(path));
        }
    }
    out
}

pub fn handle_dropped_paths(ctrl: &mut GuiController, paths: &[PathBuf]) {
    let classified = classify_dropped_paths(paths);
    if !classified.skill_dirs.is_empty() {
        let layer = if ctrl.drafts.cap_selected_layer == swarmoo_core::AssetLayer::Project
            && ctrl.active_project().is_some()
        {
            swarmoo_core::AssetLayer::Project
        } else {
            swarmoo_core::AssetLayer::Global
        };
        for dir in classified.skill_dirs {
            ctrl.import_skill_dir(dir, layer);
        }
        ctrl.open_capabilities();
    }
    if !classified.projects.is_empty() {
        if classified.projects.len() == 1 {
            ctrl.navigate_after_project_create = Some(NavTab::Kanban);
            ctrl.upsert_project(classified.projects[0].clone());
        } else {
            ctrl.batch_upsert_projects(classified.projects);
            ctrl.on_tab_selected(NavTab::Kanban);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathStatus {
    Empty,
    GitRepo,
    Directory,
    NotFound,
}

fn inspect_path_status(raw: &str) -> PathStatus {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathStatus::Empty;
    }
    let p = Path::new(trimmed);
    if !p.is_dir() {
        return PathStatus::NotFound;
    }
    if p.join(".git").exists() {
        PathStatus::GitRepo
    } else {
        PathStatus::Directory
    }
}

/// Zero-guidance cold-start Launchpad shown whenever 0 projects exist.
/// Replaces the broken empty Bots screen with a calm 1-step project starter.
pub fn render_welcome_launchpad(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.add_space(24.0);
        let max_w = ui.available_width().min(720.0);
        let side_pad = ((ui.available_width() - max_w) * 0.5).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(side_pad);
            ui.vertical(|ui| {
                ui.set_width(max_w);

                // Calm hero header.
                ui.label(
                    RichText::new(i18n::t(loc, "welcome.title"))
                        .size(26.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(i18n::t(loc, "welcome.subtitle"))
                        .size(14.0)
                        .color(TEXT_SECONDARY),
                );
                ui.add_space(18.0);

                // Main single-step onboarding card.
                render_create_project_card(ctrl, ui, true);

                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    let is_zh = loc == Locale::Zh;
                    if ui.button(i18n::t(loc, "projects.batch_import")).clicked()
                        && let Some(dirs) = rfd::FileDialog::new().pick_folders()
                    {
                        handle_dropped_paths(ctrl, &dirs);
                    }
                    ui.label(
                        RichText::new(if is_zh {
                            "支持拖拽项目目录、工作区文件夹或 SKILL.md 技能包到窗口"
                        } else {
                            "Tip: drag & drop project repos, a workspace folder, or SKILL.md packs onto the window"
                        })
                        .small()
                        .color(TEXT_MUTED),
                    );
                });

                ui.add_space(16.0);

                // 3-pillar mental model overview (concise, zero jargon).
                ui.columns(3, |cols| {
                    let pillars = [
                        (
                            i18n::t(loc, "welcome.feat1_title"),
                            i18n::t(loc, "welcome.feat1_desc"),
                            SUCCESS,
                        ),
                        (
                            i18n::t(loc, "welcome.feat2_title"),
                            i18n::t(loc, "welcome.feat2_desc"),
                            SKY,
                        ),
                        (
                            i18n::t(loc, "welcome.feat3_title"),
                            i18n::t(loc, "welcome.feat3_desc"),
                            ACCENT,
                        ),
                    ];
                    for (idx, (title, desc, col)) in pillars.into_iter().enumerate() {
                        egui::Frame::new()
                            .fill(BG_SURFACE)
                            .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(12))
                            .show(&mut cols[idx], |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.set_min_height(92.0);
                                ui.label(RichText::new(title).strong().color(col));
                                ui.add_space(4.0);
                                ui.label(RichText::new(desc).small().color(TEXT_SECONDARY));
                            });
                    }
                });
            });
        });
    });
}

/// Projects management panel (when >=1 project exists, or opened explicitly via Manage).
pub fn render_projects_panel(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let projects = ctrl.snapshot.projects.clone();
    if projects.is_empty() {
        render_welcome_launchpad(ctrl, ui);
        return;
    }

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading(i18n::t(loc, "nav.projects"));
            badge(ui, format!("{}", projects.len()), ACCENT);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(i18n::t(loc, "projects.batch_import")).clicked()
                    && let Some(dirs) = rfd::FileDialog::new().pick_folders()
                {
                    handle_dropped_paths(ctrl, &dirs);
                }
                let toggle_lbl = if ctrl.show_new_project_form {
                    format!("− {}", i18n::t(loc, "projects.new"))
                } else {
                    format!("+ {}", i18n::t(loc, "projects.new"))
                };
                if ui
                    .add(crate::theme::accent_button(toggle_lbl))
                    .clicked()
                {
                    ctrl.show_new_project_form = !ctrl.show_new_project_form;
                    if ctrl.show_new_project_form {
                        ctrl.focus_next = Some(FocusTarget::ProjectRepoPath);
                    }
                }
            });
        });
        ui.add_space(8.0);

        // Pinned at TOP so + New Project is NEVER buried below 10+ project cards!
        if ctrl.show_new_project_form {
            render_create_project_card(ctrl, ui, false);
            ui.add_space(10.0);
        }

        for proj in projects {
            let selected = ctrl.selected_project_id.as_deref() == Some(proj.id.as_str());
            let bot_count = ctrl
                .snapshot
                .bots
                .iter()
                .filter(|b| b.project_id == proj.id)
                .count();
            let task_count = ctrl
                .snapshot
                .tasks
                .iter()
                .filter(|t| t.project_id == proj.id)
                .count();

            card_frame(selected).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let title = RichText::new(&proj.name)
                        .strong()
                        .size(15.0)
                        .color(TEXT_PRIMARY);
                    if ui.selectable_label(selected, title).clicked() {
                        ctrl.select_project(proj.id.clone());
                    }
                    let bots_lbl = if is_zh {
                        format!("{bot_count} 个 Bot")
                    } else if bot_count == 1 {
                        "1 bot".into()
                    } else {
                        format!("{bot_count} bots")
                    };
                    let tasks_lbl = if is_zh {
                        format!("{task_count} 个任务")
                    } else if task_count == 1 {
                        "1 task".into()
                    } else {
                        format!("{task_count} tasks")
                    };
                    badge(ui, bots_lbl, SUCCESS);
                    badge(ui, tasks_lbl, SKY);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let del_key = format!("del_proj:{}", proj.id);
                        if confirm_danger_button(ui, &mut ctrl.confirm_delete_key, &del_key, loc) {
                            ctrl.delete_project(proj.id.clone());
                        }
                        if ui
                            .add(crate::theme::accent_button(i18n::t(loc, "projects.open")))
                            .clicked()
                        {
                            ctrl.select_project(proj.id.clone());
                            ctrl.on_tab_selected(NavTab::Kanban);
                        }
                    });
                });
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(proj.primary_repo_path.display().to_string())
                            .monospace()
                            .small()
                            .color(TEXT_MUTED),
                    );
                    ui.label(RichText::new("·").small().color(TEXT_MUTED));
                    ui.label(
                        RichText::new(i18n::theme_label(loc, proj.jrpg_theme))
                            .small()
                            .color(TEXT_MUTED),
                    );
                    ui.label(RichText::new("·").small().color(TEXT_MUTED));
                    ui.label(
                        RichText::new(i18n::safety_mode_label(loc, proj.safety_mode))
                            .small()
                            .color(if proj.safety_mode == SafetyMode::Yolo {
                                WARNING
                            } else {
                                TEXT_MUTED
                            }),
                    );
                });
            });
            ui.add_space(6.0);
        }

        if !ctrl.show_new_project_form {
            ui.add_space(6.0);
        }

        if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
            ui.add_space(12.0);
            ui.label(
                RichText::new(if is_zh {
                    "当前项目能力绑定"
                } else {
                    "Active Project Capabilities"
                })
                .strong()
                .color(TEXT_PRIMARY),
            );
            ui.add_space(4.0);
            crate::capabilities_view::render_binding_chips_bar(
                ctrl,
                ui,
                BindingScope::Project(pid.clone()),
                &pid,
            );
        }

        ui.add_space(12.0);
        egui::CollapsingHeader::new(if is_zh {
            "项目模板 ZIP（导出 / 导入）"
        } else {
            "Project Template ZIP (Export / Import)"
        })
        .id_salt("proj_template_zip")
        .default_open(false)
        .show(ui, |ui| {
            card_frame(false).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label("ZIP:");
                    ui.add(
                        egui::TextEdit::singleline(&mut ctrl.drafts.template_path)
                            .desired_width(340.0)
                            .hint_text("/path/to/template.zip"),
                    );
                    if ui.button(i18n::t(loc, "action.browse")).clicked()
                        && let Some(file) = rfd::FileDialog::new().pick_file()
                    {
                        ctrl.drafts.template_path = file.display().to_string();
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button(i18n::t(loc, "action.export")).clicked()
                        && let Some(pid) = ctrl.active_project().map(|p| p.id.clone())
                        && !ctrl.drafts.template_path.trim().is_empty()
                    {
                        ctrl.export_template(pid, PathBuf::from(ctrl.drafts.template_path.trim()));
                    }
                    ui.label(if is_zh { "目标路径:" } else { "Target Repo:" });
                    ui.add(
                        egui::TextEdit::singleline(&mut ctrl.drafts.template_repo)
                            .desired_width(240.0)
                            .hint_text("/path/to/repo"),
                    );
                    if ui.button(i18n::t(loc, "action.import")).clicked()
                        && !ctrl.drafts.template_path.trim().is_empty()
                        && !ctrl.drafts.template_repo.trim().is_empty()
                    {
                        ctrl.import_template(
                            PathBuf::from(ctrl.drafts.template_path.trim()),
                            PathBuf::from(ctrl.drafts.template_repo.trim()),
                        );
                    }
                });
            });
        });
    });
}

fn render_create_project_card(ctrl: &mut GuiController, ui: &mut egui::Ui, is_welcome: bool) {
    let loc = ctrl.locale;
    let mut submit_now = false;

    card_frame(is_welcome).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.label(
            RichText::new(if is_welcome {
                i18n::t(loc, "welcome.step1_title")
            } else {
                i18n::t(loc, "projects.new")
            })
            .strong()
            .size(15.0)
            .color(TEXT_PRIMARY),
        );
        ui.add_space(10.0);

        let full_w = ui.available_width();
        let label_w = 88.0;
        let browse_w = 108.0;
        let path_w = (full_w - label_w - browse_w - 24.0).max(220.0);

        // Row 1: Repo Path + Browse + auto-derive Name
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(label_w, 28.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(i18n::t(loc, "projects.repo_path"))
                                .color(TEXT_SECONDARY),
                        );
                    },
                );
                let prev_repo = ctrl.drafts.proj_repo.clone();
                let repo_resp = ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.proj_repo)
                        .desired_width(path_w)
                        .min_size(egui::vec2(path_w, 28.0))
                        .font(egui::FontId::monospace(12.5))
                        .hint_text(i18n::t(loc, "welcome.path_placeholder")),
                );
                if ctrl.focus_next == Some(FocusTarget::ProjectRepoPath) {
                    repo_resp.request_focus();
                    ctrl.focus_next = None;
                }
                if ctrl.drafts.proj_repo != prev_repo && !ctrl.proj_name_manually_edited {
                    let inferred = infer_project_name_from_path(&ctrl.drafts.proj_repo);
                    if !inferred.is_empty() {
                        ctrl.drafts.proj_name = inferred;
                    }
                }
                if repo_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_now = true;
                }
                if ui
                    .add_sized(
                        [browse_w, 28.0],
                        egui::Button::new(i18n::t(loc, "action.browse")),
                    )
                    .clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    let path_str = dir.display().to_string();
                    ctrl.drafts.proj_repo = path_str.clone();
                    if !ctrl.proj_name_manually_edited || ctrl.drafts.proj_name.trim().is_empty() {
                        let inferred = infer_project_name_from_path(&path_str);
                        if !inferred.is_empty() {
                            ctrl.drafts.proj_name = inferred;
                        }
                    }
                }
            });
        });

        // Inline path verification status
        let path_status = inspect_path_status(&ctrl.drafts.proj_repo);
        if path_status != PathStatus::Empty {
            ui.horizontal(|ui| {
                ui.add_space(label_w + 8.0);
                let (icon, msg, color) = match path_status {
                    PathStatus::GitRepo => ("✓", i18n::t(loc, "welcome.path_git_ok"), SUCCESS),
                    PathStatus::Directory => ("✓", i18n::t(loc, "welcome.path_dir_ok"), SKY),
                    PathStatus::NotFound => ("⚠", i18n::t(loc, "welcome.path_missing"), WARNING),
                    PathStatus::Empty => ("", "", TEXT_MUTED),
                };
                ui.label(RichText::new(format!("{icon} {msg}")).small().color(color));
            });
        }

        ui.add_space(6.0);

        // Row 2: Project Name (auto-filled, left-aligned, matching path width)
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(label_w, 28.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.label(RichText::new(i18n::t(loc, "projects.name")).color(TEXT_SECONDARY));
                },
            );
            let name_w = path_w;
            let name_resp = ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.proj_name)
                    .desired_width(name_w)
                    .min_size(egui::vec2(name_w, 28.0))
                    .hint_text(i18n::t(loc, "welcome.name_placeholder")),
            );
            if name_resp.changed() {
                ctrl.proj_name_manually_edited = !ctrl.drafts.proj_name.trim().is_empty();
            }
            if name_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit_now = true;
            }
        });

        ui.add_space(8.0);

        egui::CollapsingHeader::new(i18n::t(loc, "ui.advanced"))
            .id_salt(if is_welcome {
                "welcome_proj_adv"
            } else {
                "new_project_advanced"
            })
            .default_open(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let theme = ctrl.drafts.proj_theme.get_or_insert(JrpgTheme::Office);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t(loc, "projects.theme")).color(TEXT_SECONDARY));
                    let opts = [
                        (
                            JrpgTheme::HeroesDemonLord,
                            i18n::theme_label(loc, JrpgTheme::HeroesDemonLord),
                        ),
                        (JrpgTheme::Office, i18n::theme_label(loc, JrpgTheme::Office)),
                        (
                            JrpgTheme::Classroom,
                            i18n::theme_label(loc, JrpgTheme::Classroom),
                        ),
                    ];
                    segmented_control(ui, theme, &opts);
                });
                ui.add_space(4.0);
                let safety = ctrl.drafts.proj_safety.get_or_insert(SafetyMode::Tiered);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t(loc, "projects.safety")).color(TEXT_SECONDARY));
                    let opts = [
                        (
                            SafetyMode::Tiered,
                            i18n::safety_mode_label(loc, SafetyMode::Tiered),
                        ),
                        (
                            SafetyMode::Yolo,
                            i18n::safety_mode_label(loc, SafetyMode::Yolo),
                        ),
                    ];
                    segmented_control(ui, safety, &opts);
                });
                ui.label(
                    RichText::new(i18n::safety_mode_hint(loc, *safety))
                        .small()
                        .color(if *safety == SafetyMode::Yolo {
                            WARNING
                        } else {
                            TEXT_MUTED
                        }),
                );
                ui.add_space(4.0);
                ui.checkbox(
                    &mut ctrl.drafts.proj_spawn_admin,
                    i18n::t(loc, "projects.spawn_admin"),
                );
            });

        ui.add_space(10.0);

        let repo_trimmed = ctrl.drafts.proj_repo.trim().to_string();
        let resolved_name = if !ctrl.drafts.proj_name.trim().is_empty() {
            ctrl.drafts.proj_name.trim().to_string()
        } else {
            infer_project_name_from_path(&repo_trimmed)
        };
        let can_create = !repo_trimmed.is_empty() && !resolved_name.is_empty();
        let cta_label = if is_welcome {
            i18n::t(loc, "welcome.create_cta")
        } else {
            i18n::t(loc, "action.create")
        };

        ui.horizontal(|ui| {
            let clicked = primary_cta(
                ui,
                cta_label,
                can_create,
                i18n::t(loc, "welcome.create_hint"),
            )
            .clicked();
            if !can_create {
                ui.label(
                    RichText::new(i18n::t(loc, "welcome.create_hint"))
                        .small()
                        .color(TEXT_MUTED),
                );
            }
            if (clicked || submit_now) && can_create {
                let theme_val = ctrl.drafts.proj_theme.unwrap_or(JrpgTheme::Office);
                let safety_val = ctrl.drafts.proj_safety.unwrap_or(SafetyMode::Tiered);
                let spawn_admin = ctrl.drafts.proj_spawn_admin;
                ctrl.drafts.proj_name.clear();
                ctrl.drafts.proj_repo.clear();
                ctrl.drafts.proj_spawn_admin = false;
                ctrl.proj_name_manually_edited = false;
                ctrl.show_new_project_form = false;
                ctrl.navigate_after_project_create = Some(if spawn_admin {
                    NavTab::Bots
                } else {
                    NavTab::Kanban
                });
                ctrl.upsert_project(ProjectSpec {
                    id: None,
                    name: resolved_name,
                    primary_repo_path: PathBuf::from(repo_trimmed),
                    readonly_repos: vec![],
                    safety_mode: safety_val,
                    jrpg_theme: theme_val,
                    template_source: None,
                    config_json: None,
                    spawn_admin,
                });
            }
        });
        let _ = (Color32::TRANSPARENT, DANGER);
    });
}
