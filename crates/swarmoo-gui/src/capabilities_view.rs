use std::path::PathBuf;

use eframe::egui::{self, Align, Color32, Layout, RichText};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, CapabilityAsset, CapabilityBinding, CapabilityKind,
    Locale, SkillActivationMode, SkillBindingEntry, SkillScriptTrust, VersionPin, i18n,
};

use crate::controller::{CapabilitiesSubTab, GuiController, parse_version_pin};
use crate::theme::{
    ACCENT, DANGER, PURPLE, SKY, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING,
    accent_button, badge, card_frame, confirm_danger_action_button, primary_cta, segmented_control,
    subtle_card_frame,
};

fn layer_color(layer: AssetLayer) -> Color32 {
    match layer {
        AssetLayer::Builtin => TEXT_MUTED,
        AssetLayer::Global => SKY,
        AssetLayer::Project => SUCCESS,
    }
}

/// Human-readable BindingScope label (NEVER dumps raw Rust `Project("proj-...")` UUIDs!).
pub fn format_binding_scope(ctrl: &GuiController, scope: &BindingScope) -> String {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    match scope {
        BindingScope::Global => i18n::asset_layer_label(loc, AssetLayer::Global).to_string(),
        BindingScope::Project(pid) => {
            let name = ctrl
                .snapshot
                .projects
                .iter()
                .find(|p| &p.id == pid)
                .map(|p| p.name.as_str())
                .unwrap_or(pid.as_str());
            if is_zh {
                format!("项目: {name}")
            } else {
                format!("Project: {name}")
            }
        }
        BindingScope::Role(role) => {
            let rlbl = i18n::bot_role_label(loc, *role);
            if is_zh {
                format!("角色: {rlbl}")
            } else {
                format!("Role: {rlbl}")
            }
        }
        BindingScope::Bot(bid) => {
            let bname = ctrl
                .snapshot
                .bots
                .iter()
                .find(|b| &b.id == bid)
                .map(|b| b.nickname.as_str())
                .unwrap_or(bid.as_str());
            if is_zh {
                format!("机器人: {bname}")
            } else {
                format!("Bot: {bname}")
            }
        }
        BindingScope::Task(tid) => {
            let ttitle = ctrl
                .snapshot
                .tasks
                .iter()
                .find(|t| &t.id == tid)
                .map(|t| t.title.as_str())
                .unwrap_or(tid.as_str());
            if is_zh {
                format!("任务: {ttitle}")
            } else {
                format!("Task: {ttitle}")
            }
        }
    }
}

pub(crate) fn render_capabilities_panel(ctrl: &mut GuiController, ui: &mut egui::Ui) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;

    // Top bar: styled segmented Skills/Prompts/Scenarios + instant search + layer filter + +New
    ui.horizontal_wrapped(|ui| {
        let mut sub = ctrl.capabilities_subtab;
        let sub_opts = [
            (
                CapabilitiesSubTab::Skills,
                CapabilitiesSubTab::Skills.label(loc),
            ),
            (
                CapabilitiesSubTab::Prompts,
                CapabilitiesSubTab::Prompts.label(loc),
            ),
            (
                CapabilitiesSubTab::Scenarios,
                CapabilitiesSubTab::Scenarios.label(loc),
            ),
        ];
        if segmented_control(ui, &mut sub, &sub_opts) {
            ctrl.on_capabilities_subtab(sub);
        }

        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(&mut ctrl.drafts.cap_query)
                .desired_width(210.0)
                .hint_text(i18n::t(loc, "cap.filter_hint")),
        );

        let mut layer_opt = ctrl.drafts.cap_layer_filter;
        if segmented_control(
            ui,
            &mut layer_opt,
            &[
                (None, i18n::t(loc, "tasks.all_lanes")),
                (
                    Some(AssetLayer::Builtin),
                    i18n::asset_layer_label(loc, AssetLayer::Builtin),
                ),
                (
                    Some(AssetLayer::Global),
                    i18n::asset_layer_label(loc, AssetLayer::Global),
                ),
                (
                    Some(AssetLayer::Project),
                    i18n::asset_layer_label(loc, AssetLayer::Project),
                ),
            ],
        ) {
            ctrl.drafts.cap_layer_filter = layer_opt;
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button(i18n::t(loc, "status.refresh")).clicked() {
                ctrl.list_capabilities();
                ctrl.list_capability_bindings();
            }
            if ui.add(accent_button(i18n::t(loc, "cap.new_asset"))).clicked() {
                ctrl.start_new_capability_draft();
            }
        });
    });

    // Tucked-away Import Skill Folder drawer (only on Skills tab, never stealing primary blue CTA!)
    if ctrl.capabilities_subtab == CapabilitiesSubTab::Skills {
        ui.add_space(4.0);
        egui::CollapsingHeader::new(if is_zh {
            "从本地目录导入 SKILL.md 文件夹"
        } else {
            "Import local SKILL.md folder"
        })
        .id_salt("cap_import_drawer")
        .default_open(false)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.cap_import_dir)
                        .desired_width(300.0)
                        .font(egui::FontId::monospace(12.5))
                        .hint_text("/path/to/skill-dir"),
                );
                if ui.button(i18n::t(loc, "action.browse")).clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    ctrl.drafts.cap_import_dir = dir.display().to_string();
                }
                let can_imp = !ctrl.drafts.cap_import_dir.trim().is_empty();
                if primary_cta(
                    ui,
                    i18n::t(loc, "action.import"),
                    can_imp,
                    if is_zh {
                        "请先选择包含 SKILL.md 的目录"
                    } else {
                        "Select a folder containing SKILL.md first"
                    },
                )
                .clicked()
                {
                    let layer = match ctrl.drafts.cap_selected_layer {
                        AssetLayer::Project => AssetLayer::Project,
                        _ => AssetLayer::Global,
                    };
                    let src = PathBuf::from(ctrl.drafts.cap_import_dir.trim());
                    ctrl.import_skill_dir(src, layer);
                }
            });
        });
    }

    ui.add_space(8.0);
    let kind = ctrl.capabilities_subtab.kind();
    let list: Vec<_> = ctrl.filtered_capabilities().into_iter().cloned().collect();

    // Auto-select the first asset if nothing is selected yet (eliminates blank dead editor on entry!)
    if ctrl.drafts.cap_selected_id.trim().is_empty()
        && !ctrl.cap_editor_dirty
        && ctrl.drafts.cap_editor_content.is_empty()
        && let Some(first) = list.first()
    {
        ctrl.drafts.cap_selected_id = first.id.clone();
        if matches!(first.layer, AssetLayer::Global | AssetLayer::Project) {
            ctrl.drafts.cap_selected_layer = first.layer;
        }
        ctrl.get_capability(first.kind, first.id.clone(), VersionPin::Latest);
        ctrl.list_capability_versions(first.kind, first.id.clone(), first.layer);
    }

    let pane_h = (ui.available_height() - 10.0).max(320.0);
    let active_pid = ctrl.active_project().map(|p| p.id.clone());

    ui.columns(3, |cols| {
        // Column 1: Library cards (clean Layout::top_down(Align::Min) — ZERO justified word rivers!)
        cols[0].horizontal(|ui| {
            ui.label(RichText::new(i18n::t(loc, "cap.library")).strong().color(TEXT_PRIMARY));
            badge(ui, list.len().to_string(), SKY);
        });
        cols[0].add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("cap_list_scroll")
            .max_height((pane_h - 32.0).max(200.0))
            .show(&mut cols[0], |ui| {
                if list.is_empty() {
                    ui.label(
                        RichText::new(if is_zh {
                            "没有匹配的资产。"
                        } else {
                            "No matching assets."
                        })
                        .small()
                        .color(TEXT_MUTED),
                    );
                }
                for item in &list {
                    let selected = ctrl.drafts.cap_selected_id == item.id;
                    let card_resp = subtle_card_frame(selected)
                        .show(ui, |ui| {
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                ui.set_width((ui.available_width()).max(120.0));
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(&item.display_name)
                                            .strong()
                                            .color(if selected {
                                                Color32::WHITE
                                            } else {
                                                TEXT_PRIMARY
                                            }),
                                    );
                                    badge(
                                        ui,
                                        i18n::asset_layer_label(loc, item.layer),
                                        layer_color(item.layer),
                                    );
                                    ui.label(
                                        RichText::new(format!("@v{}", item.version))
                                            .monospace()
                                            .small()
                                            .color(TEXT_MUTED),
                                    );
                                });
                                if !item.description.is_empty() {
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(&item.description)
                                            .small()
                                            .color(TEXT_SECONDARY),
                                    );
                                }
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    if let Some(mode) = item.default_mode {
                                        let mode_lbl = match mode {
                                            SkillActivationMode::OnDemand => {
                                                if is_zh { "按需" } else { "OnDemand" }
                                            }
                                            SkillActivationMode::Always => {
                                                if is_zh { "常驻" } else { "Always" }
                                            }
                                        };
                                        badge(ui, mode_lbl, SKY);
                                    }
                                    if let Some(lane) = item.default_lane {
                                        badge(ui, i18n::risk_lane_label(loc, lane), PURPLE);
                                    }
                                    if item.hit_count > 0 {
                                        ui.label(
                                            RichText::new(if is_zh {
                                                format!("被引用 {} 次", item.hit_count)
                                            } else {
                                                format!("{} pulls", item.hit_count)
                                            })
                                            .small()
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                    if item.has_scripts
                                        && item.script_trust != Some(SkillScriptTrust::Trusted)
                                    {
                                        badge(
                                            ui,
                                            if is_zh { "未信任脚本" } else { "Untrusted Scripts" },
                                            WARNING,
                                        );
                                    }
                                    // 1-click Bind button right on Skill & Scenario cards!
                                    if matches!(
                                        item.kind,
                                        CapabilityKind::Skill | CapabilityKind::Scenario
                                    ) && let Some(pid) = &active_pid
                                    {
                                        if ui
                                            .small_button(i18n::t(loc, "cap.bind_now"))
                                            .clicked()
                                        {
                                            let scope = BindingScope::Project(pid.clone());
                                            let mut binding =
                                                existing_or_new_binding(ctrl, &scope, pid);
                                            if item.kind == CapabilityKind::Skill {
                                                if !binding
                                                    .skill_ops
                                                    .iter()
                                                    .any(|s| s.skill_id == item.id)
                                                {
                                                    binding.skill_ops.push(SkillBindingEntry {
                                                        skill_id: item.id.clone(),
                                                        op: BindOp::Add {
                                                            mode: item.default_mode.unwrap_or(
                                                                SkillActivationMode::OnDemand,
                                                            ),
                                                            version: VersionPin::Latest,
                                                        },
                                                    });
                                                }
                                            } else if !binding.scenarios.contains(&item.id) {
                                                binding.scenarios.push(item.id.clone());
                                            }
                                            ctrl.upsert_capability_binding(binding);
                                        }
                                    }
                                });
                            });
                        })
                        .response
                        .interact(egui::Sense::click());

                    if card_resp.clicked() {
                        ctrl.drafts.cap_selected_id = item.id.clone();
                        ctrl.cap_editor_dirty = false;
                        if matches!(item.layer, AssetLayer::Global | AssetLayer::Project) {
                            ctrl.drafts.cap_selected_layer = item.layer;
                        }
                        ctrl.get_capability(item.kind, item.id.clone(), VersionPin::Latest);
                        ctrl.list_capability_versions(item.kind, item.id.clone(), item.layer);
                    }
                    ui.add_space(6.0);
                }
            });

        // Column 2: Structured Editor, Script Trust Gate & Append-Only Version History
        // Editor body sits inside a bounded ScrollArea so the Save/Reset/History footer is ALWAYS visible!
        cols[1].horizontal(|ui| {
            ui.label(RichText::new(i18n::t(loc, "cap.editor")).strong().color(TEXT_PRIMARY));
            if ctrl.cap_editor_dirty {
                badge(ui, i18n::t(loc, "cap.unsaved"), WARNING);
            }
        });
        cols[1].add_space(4.0);
        let editor_box_h = (pane_h - 230.0).clamp(160.0, 360.0);
        card_frame(false).show(&mut cols[1], |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label("ID:");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut ctrl.drafts.cap_selected_id)
                            .desired_width(160.0)
                            .font(egui::FontId::monospace(12.5))
                            .hint_text("asset-id"),
                    )
                    .changed()
                {
                    ctrl.cap_editor_dirty = true;
                }
                segmented_control(
                    ui,
                    &mut ctrl.drafts.cap_selected_layer,
                    &[
                        (
                            AssetLayer::Global,
                            i18n::asset_layer_label(loc, AssetLayer::Global),
                        ),
                        (
                            AssetLayer::Project,
                            i18n::asset_layer_label(loc, AssetLayer::Project),
                        ),
                    ],
                );
            });

            if let Some(selected_item) = list.iter().find(|i| i.id == ctrl.drafts.cap_selected_id)
                && selected_item.layer == AssetLayer::Builtin
            {
                ui.label(
                    RichText::new(if is_zh {
                        "内置资产：点击保存将创建全局/项目级覆盖，不会修改内置默认版本。"
                    } else {
                        "Built-in asset: saving creates a Global or Project override without altering built-in defaults."
                    })
                    .small()
                    .color(TEXT_MUTED),
                );
            }

            if kind == CapabilityKind::Prompt {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(if is_zh {
                        "YAML frontmatter 会在注入 Hot Memory 前自动校验并剥离。"
                    } else {
                        "YAML frontmatter is validated and stripped before Hot Memory injection."
                    })
                    .small()
                    .color(TEXT_MUTED),
                );
                if let Some(CapabilityAsset::Prompt(p)) = &ctrl.selected_capability
                    && p.frontmatter.read_only
                {
                    badge(ui, if is_zh { "只读" } else { "Read-Only" }, WARNING);
                }
            }

            if let Some(CapabilityAsset::Skill(s)) = ctrl.selected_capability.clone() {
                ui.add_space(4.0);
                let ref_lbl = format!("references ({})", s.references.len());
                let scr_lbl = format!("scripts ({})", s.scripts.len());
                segmented_control(
                    ui,
                    &mut ctrl.drafts.cap_skill_file_tab,
                    &[
                        (0u8, "SKILL.md"),
                        (1u8, ref_lbl.as_str()),
                        (2u8, scr_lbl.as_str()),
                    ],
                );
                if !s.scripts.is_empty() {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let trusted = s.script_trust == SkillScriptTrust::Trusted;
                        badge(
                            ui,
                            if trusted {
                                if is_zh { "脚本已信任" } else { "Scripts Trusted" }
                            } else if is_zh {
                                "脚本未信任"
                            } else {
                                "Scripts Untrusted"
                            },
                            if trusted { SUCCESS } else { WARNING },
                        );
                        let btn_lbl = if trusted {
                            if is_zh { "撤销信任" } else { "Revoke Trust" }
                        } else if is_zh {
                            "信任脚本"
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
                    ui.label(RichText::new(path).monospace().small().strong());
                    egui::ScrollArea::vertical()
                        .id_salt("cap_skill_subfile_scroll")
                        .max_height(editor_box_h)
                        .show(ui, |ui| {
                            let mut preview = content.clone();
                            ui.add(
                                egui::TextEdit::multiline(&mut preview)
                                    .code_editor()
                                    .interactive(false)
                                    .desired_rows(12)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                }
            }

            if kind != CapabilityKind::Skill || ctrl.drafts.cap_skill_file_tab == 0 {
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("cap_code_editor_scroll")
                    .max_height(editor_box_h)
                    .show(ui, |ui| {
                        let ed_resp = ui.add(
                            egui::TextEdit::multiline(&mut ctrl.drafts.cap_editor_content)
                                .code_editor()
                                .desired_rows(12)
                                .desired_width(f32::INFINITY),
                        );
                        if ed_resp.changed() {
                            ctrl.cap_editor_dirty = true;
                        }
                    });
            }

            ui.add_space(6.0);
            let can_save = !ctrl.drafts.cap_selected_id.trim().is_empty();
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.cap_save_note)
                        .desired_width(105.0)
                        .hint_text(if is_zh { "版本备注..." } else { "Version note..." }),
                );
                if primary_cta(
                    ui,
                    format!("{} (⌘S)", i18n::t(loc, "action.save")),
                    can_save,
                    if is_zh {
                        "请先选择或新建一个资产"
                    } else {
                        "Select or create an asset first"
                    },
                )
                .clicked()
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
                let reset_key = format!("reset_cap:{}", ctrl.drafts.cap_selected_id.trim());
                if confirm_danger_action_button(
                    ui,
                    &mut ctrl.confirm_delete_key,
                    &reset_key,
                    i18n::t(loc, "cap.reset_override"),
                    i18n::t(loc, "cap.confirm_reset"),
                    can_save,
                    loc,
                ) {
                    ctrl.delete_capability_override(
                        kind,
                        ctrl.drafts.cap_selected_id.trim().to_string(),
                        ctrl.drafts.cap_selected_layer,
                    );
                    ctrl.cap_editor_dirty = false;
                }
            });

            ui.add_space(6.0);
            egui::CollapsingHeader::new(format!(
                "{} ({})",
                i18n::t(loc, "cap.version_history"),
                ctrl.capability_versions.len()
            ))
            .id_salt("cap_versions_drawer")
            .default_open(false)
            .show(ui, |ui| {
                let vers = ctrl.capability_versions.clone();
                for ver in vers.iter().rev() {
                    ui.horizontal_wrapped(|ui| {
                        badge(ui, format!("@v{}", ver.version), TEXT_MUTED);
                        if let Some(note) = &ver.note {
                            ui.label(RichText::new(note).small().color(TEXT_SECONDARY));
                        }
                        if ui
                            .small_button(format!(
                                "{} @v{}",
                                i18n::t(loc, "action.rollback"),
                                ver.version
                            ))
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

        // Column 3: Active Bindings & Effective Context Preview
        cols[2].label(RichText::new(i18n::t(loc, "cap.bindings")).strong().color(TEXT_PRIMARY));
        cols[2].add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("cap_bindings_scroll")
            .max_height((pane_h - 32.0).max(200.0))
            .show(&mut cols[2], |ui| {
                if let Some(pid) = active_pid.clone() {
                    render_binding_chips_bar(ctrl, ui, BindingScope::Project(pid.clone()), &pid);
                } else {
                    render_binding_chips_bar(ctrl, ui, BindingScope::Global, "");
                }
            });
    });
    let _ = DANGER;
}

pub(crate) fn render_binding_chips_bar(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    scope: BindingScope,
    project_id: &str,
) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let scope_label = format_binding_scope(ctrl, &scope);
    let available_skills: Vec<String> = ctrl
        .capabilities
        .iter()
        .filter(|c| c.kind == CapabilityKind::Skill)
        .map(|c| c.id.clone())
        .collect();

    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            badge(ui, &scope_label, SKY);
            if !project_id.is_empty()
                && ui
                    .small_button(i18n::t(loc, "cap.preview_ctx"))
                    .clicked()
            {
                ctrl.preview_capabilities(project_id.to_string(), BotRole::Worker, None, None);
            }
        });

        let matching: Vec<_> = ctrl
            .capability_bindings
            .iter()
            .filter(|b| b.project_id == project_id && b.scope == scope)
            .cloned()
            .collect();

        if matching.is_empty() {
            ui.add_space(4.0);
            ui.label(
                RichText::new(if is_zh {
                    "尚未绑定额外技能。可在左侧列表点击「+ 绑定」或从下方选择。"
                } else {
                    "No extra bindings yet. Click '+ Bind' on any card or pick a skill below."
                })
                .small()
                .color(TEXT_MUTED),
            );
        } else {
            ui.add_space(4.0);
            for b in matching {
                ui.horizontal_wrapped(|ui| {
                    if let Some(p) = &b.prompt_override {
                        badge(ui, format!("prompt:{p}"), PURPLE);
                    }
                    for sc in &b.scenarios {
                        badge(ui, format!("scenario:{sc}"), SUCCESS);
                    }
                    for sk in &b.skill_ops {
                        let lbl = match &sk.op {
                            BindOp::Add { mode, version } => match version {
                                VersionPin::Latest => format!("+{} ({mode:?})", sk.skill_id),
                                VersionPin::Pinned(v) => format!("+{}@v{v} ({mode:?})", sk.skill_id),
                            },
                            BindOp::Disable => format!("-{}", sk.skill_id),
                        };
                        badge(ui, lbl, ACCENT);
                    }
                    if ui.small_button("×").clicked() {
                        ctrl.delete_capability_binding(b.id);
                    }
                });
            }
        }

        ui.add_space(8.0);
        // Dropdown picker for existing skills (never forces users to memorize raw skill IDs!)
        ui.horizontal_wrapped(|ui| {
            let selected_txt = if ctrl.drafts.bind_skill_id.is_empty() {
                if is_zh { "选择技能..." } else { "Pick skill..." }
            } else {
                ctrl.drafts.bind_skill_id.as_str()
            };
            egui::ComboBox::from_id_salt(("bind_skill_picker", project_id, &scope_label))
                .width(156.0)
                .selected_text(selected_txt)
                .show_ui(ui, |ui| {
                    for sid in &available_skills {
                        ui.selectable_value(&mut ctrl.drafts.bind_skill_id, sid.clone(), sid);
                    }
                });

            segmented_control(
                ui,
                &mut ctrl.drafts.bind_skill_mode,
                &[
                    (
                        SkillActivationMode::OnDemand,
                        if is_zh { "按需" } else { "OnDemand" },
                    ),
                    (
                        SkillActivationMode::Always,
                        if is_zh { "常驻" } else { "Always" },
                    ),
                ],
            );
            ui.add(
                egui::TextEdit::singleline(&mut ctrl.drafts.bind_skill_version)
                    .desired_width(52.0)
                    .font(egui::FontId::monospace(12.0))
                    .hint_text("@vN"),
            )
            .on_hover_text(if is_zh {
                "可选：固定版本（如 @v2），留空则跟随最新"
            } else {
                "Optional: pin version (e.g. @v2); leave blank for latest"
            });
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let has_skill = !ctrl.drafts.bind_skill_id.trim().is_empty();
            if primary_cta(
                ui,
                if is_zh { "+ 绑定技能" } else { "+ Add Skill" },
                has_skill,
                if is_zh { "请先选择一个技能" } else { "Pick a skill above first" },
            )
            .clicked()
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
                ctrl.drafts.bind_skill_version.clear();
                ctrl.upsert_capability_binding(binding);
            }
            if ui
                .add_enabled(
                    has_skill,
                    egui::Button::new(if is_zh { "禁用该技能" } else { "Disable" }),
                )
                .clicked()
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
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let mut open = ctrl.show_preview_modal;
    egui::Window::new(i18n::t(loc, "cap.preview_ctx"))
        .open(&mut open)
        .default_width(660.0)
        .show(ctx, |ui| {
            let b = &preview.bundle;
            ui.horizontal_wrapped(|ui| {
                badge(
                    ui,
                    format!("{}@v{}", b.prompt_id, b.prompt_version),
                    layer_color(b.prompt_layer),
                );
                badge(ui, i18n::risk_lane_label(loc, b.effective_lane), PURPLE);
                if b.policy.read_only {
                    badge(ui, if is_zh { "只读" } else { "Read-Only" }, WARNING);
                }
                badge(ui, format!("{:?}", b.policy.model_slot), SKY);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button(i18n::t(loc, "action.copy")).clicked() {
                        ui.ctx().copy_text(preview.hot_context_md.clone());
                    }
                });
            });

            ui.add_space(6.0);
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
            ui.label(
                RichText::new(if is_zh {
                    format!("常驻技能 ({})", b.always_skills.len())
                } else {
                    format!("Always Skills ({})", b.always_skills.len())
                })
                .strong(),
            );
            ui.horizontal_wrapped(|ui| {
                for s in &b.always_skills {
                    badge(ui, format!("{}@v{}", s.id, s.version), SUCCESS);
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(if is_zh {
                    format!("按需技能索引 ({})", b.on_demand_skills.len())
                } else {
                    format!("On-Demand Index ({})", b.on_demand_skills.len())
                })
                .strong(),
            );
            for s in &b.on_demand_skills {
                ui.label(
                    RichText::new(format!("• {}@v{}: {}", s.id, s.version, s.description))
                        .small()
                        .color(TEXT_SECONDARY),
                );
            }
            if !b.ratchets.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(if is_zh {
                        format!("锁定自动校验 ({})", b.ratchets.len())
                    } else {
                        format!("Frozen Ratchets ({})", b.ratchets.len())
                    })
                    .strong(),
                );
                for r in &b.ratchets {
                    ui.label(
                        RichText::new(format!("• {}: {} ({}s)", r.id, r.command, r.timeout_secs))
                            .monospace()
                            .small()
                            .color(TEXT_SECONDARY),
                    );
                }
            }
            ui.add_space(6.0);
            egui::CollapsingHeader::new(if is_zh {
                "查看编译后的 hot_context.md（已剥离 frontmatter）"
            } else {
                "Compiled hot_context.md (frontmatter stripped)"
            })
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
