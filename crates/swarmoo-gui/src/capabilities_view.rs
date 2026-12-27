use std::path::PathBuf;

use eframe::egui::{self, Color32, RichText};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, CapabilityAsset, CapabilityBinding, CapabilityKind,
    SkillActivationMode, SkillBindingEntry, SkillScriptTrust, VersionPin,
};

use crate::app::{accent_button, badge, card_frame};
use crate::controller::{CapabilitiesSubTab, GuiController, parse_version_pin};

fn layer_color(layer: AssetLayer) -> Color32 {
    match layer {
        AssetLayer::Builtin => Color32::from_rgb(148, 163, 184),
        AssetLayer::Global => Color32::from_rgb(56, 189, 248),
        AssetLayer::Project => Color32::from_rgb(52, 211, 153),
    }
}

pub(crate) fn render_capabilities_panel(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;

    // Top sub-view switcher + instant search + layer filter + import action.
    ui.horizontal_wrapped(|ui| {
        for sub in CapabilitiesSubTab::ALL {
            let sel = ctrl.capabilities_subtab == sub;
            if ui.selectable_label(sel, sub.label(loc)).clicked() {
                ctrl.on_capabilities_subtab(sub);
            }
        }
        ui.separator();
        ui.add(
            egui::TextEdit::singleline(&mut ctrl.drafts.cap_query)
                .desired_width(180.0)
                .hint_text("Filter id / name / body..."),
        );
        if ui.small_button("Filter").clicked() {
            ctrl.list_capabilities();
        }
        egui::ComboBox::from_id_salt("cap_layer_filter")
            .width(90.0)
            .selected_text(match ctrl.drafts.cap_layer_filter {
                None => "All",
                Some(AssetLayer::Builtin) => "Builtin",
                Some(AssetLayer::Global) => "Global",
                Some(AssetLayer::Project) => "Project",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut ctrl.drafts.cap_layer_filter, None, "All");
                ui.selectable_value(
                    &mut ctrl.drafts.cap_layer_filter,
                    Some(AssetLayer::Builtin),
                    "Builtin",
                );
                ui.selectable_value(
                    &mut ctrl.drafts.cap_layer_filter,
                    Some(AssetLayer::Global),
                    "Global",
                );
                ui.selectable_value(
                    &mut ctrl.drafts.cap_layer_filter,
                    Some(AssetLayer::Project),
                    "Project",
                );
            });
        if ui.small_button("Refresh").clicked() {
            ctrl.list_capabilities();
            ctrl.list_capability_bindings();
        }
    });

    if ctrl.capabilities_subtab == CapabilitiesSubTab::Skills {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Import SKILL.md folder:").small());
            ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.cap_import_dir)
                    .desired_width(240.0)
                    .hint_text("/path/to/skill-dir"),
            );
            if ui.small_button("Browse").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                ctrl.drafts.cap_import_dir = dir.display().to_string();
            }
            if ui.add(accent_button("Import Folder")).clicked()
                && !ctrl.drafts.cap_import_dir.trim().is_empty()
            {
                let layer = match ctrl.drafts.cap_selected_layer {
                    AssetLayer::Project => AssetLayer::Project,
                    _ => AssetLayer::Global,
                };
                let src = PathBuf::from(ctrl.drafts.cap_import_dir.trim());
                ctrl.import_skill_dir(src, layer);
            }
        });
    }

    ui.add_space(6.0);
    let kind = ctrl.capabilities_subtab.kind();

    ui.columns(3, |cols| {
        // Left column: instant-filtered asset cards.
        cols[0].label(RichText::new("Library").strong());
        let list: Vec<_> = ctrl.filtered_capabilities().into_iter().cloned().collect();
        egui::ScrollArea::vertical()
            .id_salt("cap_list_scroll")
            .max_height(460.0)
            .show(&mut cols[0], |ui| {
                if list.is_empty() {
                    ui.label(
                        RichText::new("No matching assets.")
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                }
                for item in list {
                    let selected = ctrl.drafts.cap_selected_id == item.id;
                    card_frame(selected).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .selectable_label(selected, RichText::new(&item.display_name).strong())
                                .clicked()
                            {
                                ctrl.drafts.cap_selected_id = item.id.clone();
                                if matches!(item.layer, AssetLayer::Global | AssetLayer::Project) {
                                    ctrl.drafts.cap_selected_layer = item.layer;
                                }
                                ctrl.get_capability(item.kind, item.id.clone(), VersionPin::Latest);
                                ctrl.list_capability_versions(item.kind, item.id.clone(), item.layer);
                            }
                            badge(ui, format!("{:?}", item.layer), layer_color(item.layer));
                            badge(
                                ui,
                                format!("@v{}", item.version),
                                Color32::from_rgb(148, 163, 184),
                            );
                        });
                        if !item.description.is_empty() {
                            ui.label(
                                RichText::new(&item.description)
                                    .small()
                                    .color(Color32::from_rgb(180, 192, 206)),
                            );
                        }
                        ui.horizontal_wrapped(|ui| {
                            if let Some(mode) = item.default_mode {
                                badge(ui, format!("{mode:?}"), Color32::from_rgb(96, 165, 250));
                            }
                            if let Some(lane) = item.default_lane {
                                badge(ui, format!("{lane:?}"), Color32::from_rgb(167, 139, 250));
                            }
                            if item.hit_count > 0 {
                                ui.label(
                                    RichText::new(format!("{} pulls", item.hit_count))
                                        .small()
                                        .color(Color32::from_rgb(148, 163, 184)),
                                );
                            }
                            if item.has_scripts
                                && item.script_trust != Some(SkillScriptTrust::Trusted)
                            {
                                badge(ui, "Untrusted Scripts", Color32::from_rgb(245, 158, 11));
                            }
                        });
                    });
                    ui.add_space(4.0);
                }
            });

        // Center column: structured editor, script trust gate & append-only version history.
        cols[1].label(RichText::new("Editor & History").strong());
        egui::ScrollArea::vertical()
            .id_salt("cap_editor_scroll")
            .max_height(460.0)
            .show(&mut cols[1], |ui| {
                card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label("ID:");
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.cap_selected_id)
                                .desired_width(140.0),
                        );
                        egui::ComboBox::from_id_salt("cap_target_layer")
                            .width(84.0)
                            .selected_text(format!("{:?}", ctrl.drafts.cap_selected_layer))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut ctrl.drafts.cap_selected_layer,
                                    AssetLayer::Global,
                                    "Global",
                                );
                                ui.selectable_value(
                                    &mut ctrl.drafts.cap_selected_layer,
                                    AssetLayer::Project,
                                    "Project",
                                );
                            });
                    });

                    if kind == CapabilityKind::Prompt {
                        ui.label(
                            RichText::new("YAML frontmatter is validated and stripped before Hot Memory injection.")
                                .small()
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                        if let Some(CapabilityAsset::Prompt(p)) = &ctrl.selected_capability
                            && p.frontmatter.read_only
                        {
                            badge(ui, "Read-Only", Color32::from_rgb(245, 158, 11));
                        }
                    }

                    if let Some(CapabilityAsset::Skill(s)) = ctrl.selected_capability.clone() {
                        ui.horizontal_wrapped(|ui| {
                            ui.selectable_value(&mut ctrl.drafts.cap_skill_file_tab, 0, "SKILL.md");
                            ui.selectable_value(
                                &mut ctrl.drafts.cap_skill_file_tab,
                                1,
                                format!("references ({})", s.references.len()),
                            );
                            ui.selectable_value(
                                &mut ctrl.drafts.cap_skill_file_tab,
                                2,
                                format!("scripts ({})", s.scripts.len()),
                            );
                        });
                        if !s.scripts.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                let trusted = s.script_trust == SkillScriptTrust::Trusted;
                                let color = if trusted {
                                    Color32::from_rgb(52, 211, 153)
                                } else {
                                    Color32::from_rgb(245, 158, 11)
                                };
                                badge(ui, if trusted { "Trusted" } else { "Untrusted" }, color);
                                let btn_lbl = if trusted {
                                    "Revoke Trust"
                                } else {
                                    "Trust Scripts"
                                };
                                if ui.small_button(btn_lbl).clicked() {
                                    ctrl.set_skill_script_trust(s.id.clone(), s.layer, !trusted);
                                }
                            });
                        }
                        if ctrl.drafts.cap_skill_file_tab == 1 {
                            for rel in &s.references {
                                if ui.small_button(rel).clicked() {
                                    ctrl.read_skill_file(s.id.clone(), Some(rel.clone()));
                                }
                            }
                        } else if ctrl.drafts.cap_skill_file_tab == 2 {
                            for rel in &s.scripts {
                                if ui.small_button(rel).clicked() {
                                    ctrl.read_skill_file(s.id.clone(), Some(rel.clone()));
                                }
                            }
                        }
                        if ctrl.drafts.cap_skill_file_tab != 0
                            && let Some((sid, path, content)) = &ctrl.selected_skill_file
                            && sid == &s.id
                        {
                            ui.label(RichText::new(path).small().strong());
                            let mut preview = content.clone();
                            ui.add(
                                egui::TextEdit::multiline(&mut preview)
                                    .code_editor()
                                    .interactive(false)
                                    .desired_rows(10)
                                    .desired_width(f32::INFINITY),
                            );
                        }
                    }

                    if kind != CapabilityKind::Skill || ctrl.drafts.cap_skill_file_tab == 0 {
                        ui.add(
                            egui::TextEdit::multiline(&mut ctrl.drafts.cap_editor_content)
                                .code_editor()
                                .desired_rows(14)
                                .desired_width(f32::INFINITY),
                        );
                    }

                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut ctrl.drafts.cap_save_note)
                                .desired_width(140.0)
                                .hint_text("Version note..."),
                        );
                        if ui.add(accent_button("Save")).clicked()
                            && !ctrl.drafts.cap_selected_id.trim().is_empty()
                        {
                            let note = (!ctrl.drafts.cap_save_note.trim().is_empty())
                                .then(|| ctrl.drafts.cap_save_note.trim().to_string());
                            ctrl.save_capability(
                                kind,
                                ctrl.drafts.cap_selected_id.trim().to_string(),
                                ctrl.drafts.cap_selected_layer,
                                ctrl.drafts.cap_editor_content.clone(),
                                note,
                            );
                        }
                        if ui.button("Reset Override").clicked()
                            && !ctrl.drafts.cap_selected_id.trim().is_empty()
                        {
                            ctrl.delete_capability_override(
                                kind,
                                ctrl.drafts.cap_selected_id.trim().to_string(),
                                ctrl.drafts.cap_selected_layer,
                            );
                        }
                    });
                });

                ui.add_space(6.0);
                egui::CollapsingHeader::new(format!(
                    "Version History ({})",
                    ctrl.capability_versions.len()
                ))
                .id_salt("cap_versions_drawer")
                .default_open(false)
                .show(ui, |ui| {
                    let vers = ctrl.capability_versions.clone();
                    for ver in vers.iter().rev() {
                        ui.horizontal_wrapped(|ui| {
                            badge(
                                ui,
                                format!("@v{}", ver.version),
                                Color32::from_rgb(148, 163, 184),
                            );
                            if let Some(note) = &ver.note {
                                ui.label(RichText::new(note).small());
                            }
                            if ui
                                .small_button(format!("Rollback to @v{}", ver.version))
                                .clicked()
                            {
                                ctrl.rollback_capability(
                                    ver.kind,
                                    ver.id.clone(),
                                    ver.layer,
                                    ver.version,
                                );
                            }
                        });
                    }
                });
            });

        // Right column: effective context preview + active chip bindings.
        cols[2].label(RichText::new("Bindings & Preview").strong());
        egui::ScrollArea::vertical()
            .id_salt("cap_bindings_scroll")
            .max_height(460.0)
            .show(&mut cols[2], |ui| {
                if let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                    render_binding_chips_bar(
                        ctrl,
                        ui,
                        BindingScope::Project(pid.clone()),
                        &pid,
                    );
                } else {
                    render_binding_chips_bar(ctrl, ui, BindingScope::Global, "");
                }
            });
    });
}

pub(crate) fn render_binding_chips_bar(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    scope: BindingScope,
    project_id: &str,
) {
    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            badge(ui, format!("{scope:?}"), Color32::from_rgb(56, 189, 248));
            if ui.small_button("Preview Effective Context").clicked() && !project_id.is_empty() {
                ctrl.preview_capabilities(project_id.to_string(), BotRole::Worker, None, None);
            }
        });

        let matching: Vec<_> = ctrl
            .capability_bindings
            .iter()
            .filter(|b| b.project_id == project_id && b.scope == scope)
            .cloned()
            .collect();
        for b in matching {
            ui.horizontal_wrapped(|ui| {
                if let Some(p) = &b.prompt_override {
                    badge(ui, format!("prompt:{p}"), Color32::from_rgb(167, 139, 250));
                }
                for sc in &b.scenarios {
                    badge(ui, format!("scenario:{sc}"), Color32::from_rgb(52, 211, 153));
                }
                for sk in &b.skill_ops {
                    let lbl = match &sk.op {
                        BindOp::Add { mode, version } => match version {
                            VersionPin::Latest => format!("+{} ({mode:?})", sk.skill_id),
                            VersionPin::Pinned(v) => format!("+{}@v{v} ({mode:?})", sk.skill_id),
                        },
                        BindOp::Disable => format!("-{}", sk.skill_id),
                    };
                    badge(ui, lbl, Color32::from_rgb(96, 165, 250));
                }
                if ui.small_button("×").clicked() {
                    ctrl.delete_capability_binding(b.id);
                }
            });
        }

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.bind_skill_id)
                    .desired_width(110.0)
                    .hint_text("skill-id"),
            );
            egui::ComboBox::from_id_salt(("bind_mode", project_id))
                .width(86.0)
                .selected_text(format!("{:?}", ctrl.drafts.bind_skill_mode))
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut ctrl.drafts.bind_skill_mode,
                        SkillActivationMode::Always,
                        "Always",
                    );
                    ui.selectable_value(
                        &mut ctrl.drafts.bind_skill_mode,
                        SkillActivationMode::OnDemand,
                        "OnDemand",
                    );
                });
            ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.bind_skill_version)
                    .desired_width(50.0)
                    .hint_text("@vN"),
            );
            if ui.small_button("+ Add Skill").clicked()
                && !ctrl.drafts.bind_skill_id.trim().is_empty()
            {
                let skill_id = ctrl.drafts.bind_skill_id.trim().to_string();
                let version = parse_version_pin(&ctrl.drafts.bind_skill_version);
                let mut binding = existing_or_new_binding(ctrl, &scope, project_id);
                binding.skill_ops.push(SkillBindingEntry {
                    skill_id,
                    op: BindOp::Add {
                        mode: ctrl.drafts.bind_skill_mode,
                        version,
                    },
                });
                ctrl.drafts.bind_skill_id.clear();
                ctrl.upsert_capability_binding(binding);
            }
            if ui.small_button("Disable").clicked()
                && !ctrl.drafts.bind_skill_id.trim().is_empty()
            {
                let skill_id = ctrl.drafts.bind_skill_id.trim().to_string();
                let mut binding = existing_or_new_binding(ctrl, &scope, project_id);
                binding.skill_ops.push(SkillBindingEntry {
                    skill_id,
                    op: BindOp::Disable,
                });
                ctrl.drafts.bind_skill_id.clear();
                ctrl.upsert_capability_binding(binding);
            }
        });
    });
}

fn existing_or_new_binding(
    ctrl: &GuiController,
    scope: &BindingScope,
    project_id: &str,
) -> CapabilityBinding {
    if let Some(existing) = ctrl
        .capability_bindings
        .iter()
        .find(|b| b.project_id == project_id && &b.scope == scope)
    {
        return existing.clone();
    }
    let scope_slug = format!("{scope:?}")
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    CapabilityBinding {
        id: format!("bind-{project_id}-{scope_slug}"),
        project_id: project_id.to_string(),
        scope: scope.clone(),
        prompt_override: None,
        prompt_version: VersionPin::Latest,
        scenarios: Vec::new(),
        skill_ops: Vec::new(),
        updated_at: 0,
    }
}

pub(crate) fn render_preview_modal(ctrl: &mut GuiController, ctx: &egui::Context) {
    if !ctrl.show_preview_modal {
        return;
    }
    let Some(preview) = ctrl.capability_preview.clone() else {
        ctrl.show_preview_modal = false;
        return;
    };
    let mut open = ctrl.show_preview_modal;
    egui::Window::new("Effective Context Preview")
        .open(&mut open)
        .default_width(640.0)
        .show(ctx, |ui| {
            let b = &preview.bundle;
            ui.horizontal_wrapped(|ui| {
                badge(
                    ui,
                    format!("{}@v{}", b.prompt_id, b.prompt_version),
                    layer_color(b.prompt_layer),
                );
                badge(ui, format!("{:?}", b.effective_lane), Color32::from_rgb(167, 139, 250));
                if b.policy.read_only {
                    badge(ui, "Read-Only", Color32::from_rgb(245, 158, 11));
                }
                badge(ui, format!("{:?}", b.policy.model_slot), Color32::from_rgb(96, 165, 250));
            });

            let ratio = if preview.budget_tokens == 0 {
                0.0
            } else {
                (preview.estimated_tokens as f32 / preview.budget_tokens as f32).clamp(0.0, 1.0)
            };
            ui.add(
                egui::ProgressBar::new(ratio).text(format!(
                    "{} / {} tokens",
                    preview.estimated_tokens, preview.budget_tokens
                )),
            );

            ui.separator();
            ui.label(RichText::new(format!("Always Skills ({})", b.always_skills.len())).strong());
            ui.horizontal_wrapped(|ui| {
                for s in &b.always_skills {
                    badge(ui, format!("{}@v{}", s.id, s.version), Color32::from_rgb(52, 211, 153));
                }
            });
            ui.label(
                RichText::new(format!("On-Demand Index ({})", b.on_demand_skills.len())).strong(),
            );
            for s in &b.on_demand_skills {
                ui.label(RichText::new(format!("- {}@v{}: {}", s.id, s.version, s.description)).small());
            }
            if !b.ratchets.is_empty() {
                ui.label(RichText::new(format!("Frozen Ratchets ({})", b.ratchets.len())).strong());
                for r in &b.ratchets {
                    ui.label(
                        RichText::new(format!("- {}: {} ({}s)", r.id, r.command, r.timeout_secs))
                            .small(),
                    );
                }
            }
            egui::CollapsingHeader::new("Compiled hot_context.md (frontmatter stripped)")
                .default_open(false)
                .show(ui, |ui| {
                    let mut md = preview.hot_context_md.clone();
                    ui.add(
                        egui::TextEdit::multiline(&mut md)
                            .code_editor()
                            .interactive(false)
                            .desired_rows(12)
                            .desired_width(f32::INFINITY),
                    );
                });
        });
    ctrl.show_preview_modal = open;
}
