use std::path::PathBuf;

use eframe::egui::{self, Align, Color32, Layout, RichText};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, CapabilityAsset, CapabilityBinding, CapabilityKind,
    Locale, RiskLane, SkillActivationMode, SkillBindingEntry, SkillScriptTrust, TaskExecutionMode,
    TaskSpec, VersionPin, i18n,
};

use crate::controller::{
    BindingScopeKind, CapabilitiesSubTab, GuiController, parse_version_pin,
};
use crate::theme::{
    ACCENT, DANGER, PURPLE, SKY, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING,
    accent_button, badge, card_frame, confirm_danger_action_button, primary_cta, segmented_control,
    subtle_card_frame,
};

/// Uses non-overlapping 2-pane + docked bindings strip below 1120px content width (e.g. 1024x700).
pub fn should_use_two_pane_capabilities(avail_width: f32) -> bool {
    avail_width < 1120.0
}

/// Removes a single skill entry without wiping other skills, scenarios, or prompt overrides.
pub fn remove_skill_from_binding(binding: &mut CapabilityBinding, skill_id: &str) -> bool {
    let before = binding.skill_ops.len();
    binding.skill_ops.retain(|s| s.skill_id != skill_id);
    binding.skill_ops.len() != before
}

/// Removes a single scenario entry without wiping other binding entries.
pub fn remove_scenario_from_binding(binding: &mut CapabilityBinding, scenario_id: &str) -> bool {
    let before = binding.scenarios.len();
    binding.scenarios.retain(|s| s != scenario_id);
    binding.scenarios.len() != before
}

/// Clears only the prompt override without wiping skills or scenarios.
pub fn remove_prompt_from_binding(binding: &mut CapabilityBinding) -> bool {
    binding.prompt_override.take().is_some()
}

/// Toggles a bound skill's activation mode between `OnDemand` and `Always`.
pub fn toggle_skill_mode_in_binding(binding: &mut CapabilityBinding, skill_id: &str) -> bool {
    if let Some(entry) = binding.skill_ops.iter_mut().find(|s| s.skill_id == skill_id)
        && let BindOp::Add { mode, .. } = &mut entry.op
    {
        *mode = match *mode {
            SkillActivationMode::OnDemand => SkillActivationMode::Always,
            SkillActivationMode::Always => SkillActivationMode::OnDemand,
        };
        return true;
    }
    false
}

fn binding_is_empty(b: &CapabilityBinding) -> bool {
    b.prompt_override.is_none() && b.scenarios.is_empty() && b.skill_ops.is_empty()
}

fn persist_or_delete_binding(ctrl: &mut GuiController, binding: CapabilityBinding) {
    if binding_is_empty(&binding) {
        ctrl.delete_capability_binding(binding.id);
    } else {
        ctrl.upsert_capability_binding(binding);
    }
}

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
            if ui.add(accent_button(i18n::t(loc, "cap.new_asset"))).clicked() {
                ctrl.start_new_capability_draft();
            }
            if ctrl.capabilities_subtab == CapabilitiesSubTab::Skills {
                let imp_lbl = if ctrl.cap_import_open {
                    if is_zh { "收起导入" } else { "Close Import" }
                } else if is_zh {
                    "+ 导入"
                } else {
                    "+ Import"
                };
                if ui.button(imp_lbl).clicked() {
                    ctrl.cap_import_open = !ctrl.cap_import_open;
                }
            }
        });
    });

    // Collapsed by default so Library | Editor keeps full vertical height at 1024x700; auto-closes on import!
    if ctrl.capabilities_subtab == CapabilitiesSubTab::Skills && ctrl.cap_import_open {
        ui.add_space(4.0);
        card_frame(false).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let path_resp = ui.add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.cap_import_dir)
                        .desired_width((ui.available_width() - 320.0).clamp(180.0, 360.0))
                        .font(egui::FontId::monospace(12.5))
                        .hint_text(if is_zh {
                            "/path/to/skill 或 技能包目录 (如 3rd/matt)"
                        } else {
                            "/path/to/skill or pack dir (e.g. 3rd/matt)"
                        }),
                );
                let enter_submit = path_resp.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button(i18n::t(loc, "action.browse")).clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    ctrl.drafts.cap_import_dir = dir.display().to_string();
                }
                let mut imp_layer = match ctrl.drafts.cap_selected_layer {
                    AssetLayer::Project if ctrl.active_project().is_some() => AssetLayer::Project,
                    _ => AssetLayer::Global,
                };
                if ctrl.active_project().is_some()
                    && segmented_control(
                        ui,
                        &mut imp_layer,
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
                    )
                {
                    ctrl.drafts.cap_selected_layer = imp_layer;
                }
                let can_imp = !ctrl.drafts.cap_import_dir.trim().is_empty();
                let btn_clicked = primary_cta(
                    ui,
                    i18n::t(loc, "action.import"),
                    can_imp,
                    if is_zh {
                        "请先选择包含 SKILL.md 的目录或技能包目录"
                    } else {
                        "Select a SKILL.md folder or pack directory first"
                    },
                )
                .clicked();
                if (btn_clicked || enter_submit) && can_imp {
                    let src = PathBuf::from(ctrl.drafts.cap_import_dir.trim());
                    ctrl.import_skill_dir(src, imp_layer);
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

    let total_w = ui.available_width();
    let compact = should_use_two_pane_capabilities(total_w);
    let pane_h = (ui.available_height() - 10.0).max(280.0);
    let active_pid = ctrl.active_project().map(|p| p.id.clone());

    let (bind_scope, bind_pid) = active_binding_scope(ctrl, active_pid.as_deref());

    if compact {
        // Compact 1-line docked Active Bindings strip (expandable on demand) so Library | Editor keeps >= 360px at 1024x700!
        render_compact_bindings_strip(ctrl, ui, &bind_scope, &bind_pid);
        if ctrl.cap_compact_bindings_open {
            ui.add_space(4.0);
            render_binding_chips_bar_inner(ctrl, ui, bind_scope.clone(), &bind_pid, true);
        }
        ui.add_space(6.0);
        let list_h = (ui.available_height() - 6.0).max(240.0);
        let gap = 10.0;
        let left_w = ((total_w - gap) * 0.43).clamp(220.0, 380.0);
        let right_w = (total_w - left_w - gap).max(260.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(left_w, list_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(left_w);
                    render_library_pane(ctrl, ui, &list, list_h, &bind_scope, &bind_pid);
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                egui::vec2(right_w, list_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(right_w);
                    render_editor_pane(ctrl, ui, kind, &list, list_h);
                },
            );
        });
    } else {
        let gap = 10.0;
        let left_w = ((total_w - gap * 2.0) * 0.30).clamp(280.0, 380.0);
        let right_w = ((total_w - gap * 2.0) * 0.27).clamp(260.0, 350.0);
        let mid_w = (total_w - left_w - right_w - gap * 2.0).max(320.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(left_w, pane_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(left_w);
                    render_library_pane(ctrl, ui, &list, pane_h, &bind_scope, &bind_pid);
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                egui::vec2(mid_w, pane_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(mid_w);
                    render_editor_pane(ctrl, ui, kind, &list, pane_h);
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                egui::vec2(right_w, pane_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(right_w);
                    ui.label(
                        RichText::new(i18n::t(loc, "cap.bindings"))
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("cap_bindings_scroll")
                        .max_height((pane_h - 32.0).max(200.0))
                        .show(ui, |ui| {
                            render_binding_chips_bar_inner(ctrl, ui, bind_scope.clone(), &bind_pid, true);
                        });
                },
            );
        });
    }
    let _ = DANGER;
}

fn active_binding_scope(ctrl: &GuiController, active_pid: Option<&str>) -> (BindingScope, String) {
    match ctrl.cap_bind_scope_kind {
        BindingScopeKind::Global => (BindingScope::Global, String::new()),
        BindingScopeKind::Role => (
            BindingScope::Role(ctrl.cap_bind_role),
            active_pid.unwrap_or_default().to_string(),
        ),
        BindingScopeKind::Project => {
            if let Some(pid) = active_pid {
                (BindingScope::Project(pid.to_string()), pid.to_string())
            } else {
                (BindingScope::Global, String::new())
            }
        }
    }
}

fn render_library_pane(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    list: &[swarmoo_core::CapabilitySummary],
    pane_h: f32,
    bind_scope: &BindingScope,
    bind_pid: &str,
) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(i18n::t(loc, "cap.library"))
                .strong()
                .color(TEXT_PRIMARY),
        );
        badge(ui, list.len().to_string(), SKY);
    });
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt("cap_list_scroll")
        .max_height((pane_h - 32.0).max(160.0))
        .show(ui, |ui| {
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
            for item in list {
                let selected = ctrl.drafts.cap_selected_id == item.id;
                let scroll_here = ctrl.scroll_to_cap_id.as_deref() == Some(item.id.as_str());
                let is_bound = ctrl
                    .capability_bindings
                    .iter()
                    .any(|b| {
                        b.project_id == bind_pid
                            && &b.scope == bind_scope
                            && match item.kind {
                                CapabilityKind::Skill => b.skill_ops.iter().any(|s| {
                                    s.skill_id == item.id
                                        && matches!(s.op, BindOp::Add { .. })
                                }),
                                CapabilityKind::Scenario => b.scenarios.contains(&item.id),
                                CapabilityKind::Prompt => {
                                    b.prompt_override.as_deref() == Some(item.id.as_str())
                                }
                            }
                    });
                let frame_resp = subtle_card_frame(selected).show(ui, |ui| {
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.set_width(ui.available_width().max(120.0));
                        // Clickable header+description region (SIBLING of +Bind button -> zero click-shadowing!).
                        let header_resp = ui
                            .vertical(|ui| {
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
                            })
                            .response
                            .interact(egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if header_resp.clicked() {
                            ctrl.drafts.cap_selected_id = item.id.clone();
                            ctrl.cap_editor_dirty = false;
                            if matches!(item.layer, AssetLayer::Global | AssetLayer::Project) {
                                ctrl.drafts.cap_selected_layer = item.layer;
                            }
                            ctrl.get_capability(item.kind, item.id.clone(), VersionPin::Latest);
                            ctrl.list_capability_versions(item.kind, item.id.clone(), item.layer);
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
                            // 1-click Bind / Bound toggle (never shadowed by outer card interact!)
                            if matches!(
                                item.kind,
                                CapabilityKind::Skill | CapabilityKind::Scenario
                            ) {
                                let btn = if is_bound {
                                    egui::Button::new(
                                        RichText::new(if is_zh { "✓ 已绑定" } else { "✓ Bound" })
                                            .small()
                                            .color(Color32::from_rgb(167, 243, 208)),
                                    )
                                    .fill(Color32::from_rgb(6, 78, 59))
                                    .stroke(egui::Stroke::new(1.0, SUCCESS))
                                } else {
                                    egui::Button::new(
                                        RichText::new(i18n::t(loc, "cap.bind_now")).small(),
                                    )
                                };
                                if ui.add(btn).clicked() {
                                    let mut binding =
                                        existing_or_new_binding(ctrl, bind_scope, bind_pid);
                                    if is_bound {
                                        match item.kind {
                                            CapabilityKind::Skill => {
                                                remove_skill_from_binding(&mut binding, &item.id);
                                            }
                                            CapabilityKind::Scenario => {
                                                remove_scenario_from_binding(&mut binding, &item.id);
                                            }
                                            CapabilityKind::Prompt => {
                                                remove_prompt_from_binding(&mut binding);
                                            }
                                        }
                                        persist_or_delete_binding(ctrl, binding);
                                    } else {
                                        if item.kind == CapabilityKind::Skill {
                                            remove_skill_from_binding(&mut binding, &item.id);
                                            binding.skill_ops.push(SkillBindingEntry {
                                                skill_id: item.id.clone(),
                                                op: BindOp::Add {
                                                    mode: item.default_mode.unwrap_or(
                                                        SkillActivationMode::OnDemand,
                                                    ),
                                                    version: VersionPin::Latest,
                                                },
                                            });
                                        } else if !binding.scenarios.contains(&item.id) {
                                            binding.scenarios.push(item.id.clone());
                                        }
                                        ctrl.upsert_capability_binding(binding);
                                    }
                                }
                            }
                        });
                    });
                });
                if scroll_here {
                    frame_resp.response.scroll_to_me(Some(Align::Center));
                    ctrl.scroll_to_cap_id = None;
                }
                ui.add_space(6.0);
            }
        });
}

fn render_editor_pane(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    kind: CapabilityKind,
    list: &[swarmoo_core::CapabilitySummary],
    pane_h: f32,
) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(i18n::t(loc, "cap.editor"))
                .strong()
                .color(TEXT_PRIMARY),
        );
        if ctrl.cap_editor_dirty {
            badge(ui, i18n::t(loc, "cap.unsaved"), WARNING);
        }
    });
    ui.add_space(4.0);
    let editor_box_h = (pane_h - 215.0).clamp(110.0, 360.0);
    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label("ID:");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut ctrl.drafts.cap_selected_id)
                        .desired_width(150.0)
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

        let selected_summary = list.iter().find(|i| i.id == ctrl.drafts.cap_selected_id);
        let is_unmodified_builtin =
            selected_summary.is_some_and(|s| s.layer == AssetLayer::Builtin);
        if is_unmodified_builtin {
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
                                .desired_rows(10)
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
                            .desired_rows(10)
                            .desired_width(f32::INFINITY),
                    );
                    if ed_resp.changed() {
                        ctrl.cap_editor_dirty = true;
                    }
                });
        }

        ui.add_space(6.0);
        let can_save = !ctrl.drafts.cap_selected_id.trim().is_empty();
        let can_reset = can_save && !is_unmodified_builtin;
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
                can_reset,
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
}

fn render_compact_bindings_strip(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    scope: &BindingScope,
    project_id: &str,
) {
    let loc = ctrl.locale;
    let is_zh = loc == Locale::Zh;
    let scope_label = format_binding_scope(ctrl, scope);
    let matching: Vec<_> = ctrl
        .capability_bindings
        .iter()
        .filter(|b| b.project_id == project_id && &b.scope == scope)
        .cloned()
        .collect();
    let total_chips: usize = matching
        .iter()
        .map(|b| {
            usize::from(b.prompt_override.is_some()) + b.scenarios.len() + b.skill_ops.len()
        })
        .sum();
    subtle_card_frame(false).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            badge(ui, &scope_label, SKY);
            let mut shown = 0usize;
            for b in &matching {
                for sk in &b.skill_ops {
                    if shown >= 3 {
                        break;
                    }
                    let m = match &sk.op {
                        BindOp::Add { mode: SkillActivationMode::Always, .. } => {
                            if is_zh { "常驻" } else { "Always" }
                        }
                        BindOp::Add { .. } => {
                            if is_zh { "按需" } else { "OnDemand" }
                        }
                        BindOp::Disable => {
                            if is_zh { "禁用" } else { "Disabled" }
                        }
                    };
                    badge(ui, format!("{} · {m}", sk.skill_id), ACCENT);
                    if ui.small_button("×").clicked() {
                        let mut next = b.clone();
                        remove_skill_from_binding(&mut next, &sk.skill_id);
                        persist_or_delete_binding(ctrl, next);
                    }
                    shown += 1;
                }
            }
            if total_chips > shown {
                ui.label(
                    RichText::new(format!("+{}", total_chips - shown))
                        .small()
                        .color(TEXT_MUTED),
                );
            } else if total_chips == 0 {
                ui.label(
                    RichText::new(if is_zh { "未绑定技能" } else { "No bindings" })
                        .small()
                        .color(TEXT_MUTED),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !project_id.is_empty()
                    && ui.small_button(i18n::t(loc, "cap.preview_ctx")).clicked()
                {
                    let spec = preview_task_spec(project_id, ctrl.preview_lane);
                    ctrl.preview_capabilities(
                        project_id.to_string(),
                        ctrl.preview_role,
                        None,
                        spec,
                    );
                }
                let toggle_lbl = if ctrl.cap_compact_bindings_open {
                    if is_zh { "绑定 ▴" } else { "Bindings ▴" }
                } else if is_zh {
                    "绑定 ▾"
                } else {
                    "Bindings ▾"
                };
                if ui.small_button(toggle_lbl).clicked() {
                    ctrl.cap_compact_bindings_open = !ctrl.cap_compact_bindings_open;
                }
            });
        });
    });
}

pub(crate) fn render_binding_chips_bar(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    scope: BindingScope,
    project_id: &str,
) {
    render_binding_chips_bar_inner(ctrl, ui, scope, project_id, false);
}

fn render_binding_chips_bar_inner(
    ctrl: &mut GuiController,
    ui: &mut egui::Ui,
    scope: BindingScope,
    project_id: &str,
    show_scope_switcher: bool,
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
    let available_scenarios: Vec<String> = ctrl
        .capabilities
        .iter()
        .filter(|c| c.kind == CapabilityKind::Scenario)
        .map(|c| c.id.clone())
        .collect();
    let available_prompts: Vec<String> = ctrl
        .capabilities
        .iter()
        .filter(|c| c.kind == CapabilityKind::Prompt)
        .map(|c| c.id.clone())
        .collect();

    card_frame(false).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            // Scope switcher (Global | Project | Role) in Capabilities Studio.
            if show_scope_switcher {
                let mut scope_kind = ctrl.cap_bind_scope_kind;
                let scope_opts = [
                    (
                        BindingScopeKind::Global,
                        i18n::asset_layer_label(loc, AssetLayer::Global),
                    ),
                    (
                        BindingScopeKind::Project,
                        i18n::asset_layer_label(loc, AssetLayer::Project),
                    ),
                    (
                        BindingScopeKind::Role,
                        if is_zh { "角色" } else { "Role" },
                    ),
                ];
                if segmented_control(ui, &mut scope_kind, &scope_opts) {
                    ctrl.cap_bind_scope_kind = scope_kind;
                }
                if ctrl.cap_bind_scope_kind == BindingScopeKind::Role {
                    egui::ComboBox::from_id_salt(("bind_role_picker", project_id))
                        .width(96.0)
                        .selected_text(i18n::bot_role_label(loc, ctrl.cap_bind_role))
                        .show_ui(ui, |ui| {
                            for r in [BotRole::Worker, BotRole::Reviewer, BotRole::Planner, BotRole::Admin] {
                                ui.selectable_value(
                                    &mut ctrl.cap_bind_role,
                                    r,
                                    i18n::bot_role_label(loc, r),
                                );
                            }
                        });
                }
            }
            badge(ui, &scope_label, SKY);
            if !project_id.is_empty()
                && ui
                    .small_button(i18n::t(loc, "cap.preview_ctx"))
                    .clicked()
            {
                let spec = preview_task_spec(project_id, ctrl.preview_lane);
                ctrl.preview_capabilities(project_id.to_string(), ctrl.preview_role, None, spec);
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
                    "尚未绑定额外技能。可在列表点击「+ 绑定」或从下方选择。"
                } else {
                    "No extra bindings yet. Click '+ Bind' on any card or pick below."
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
                        if ui
                            .small_button("×")
                            .on_hover_text(if is_zh { "移除提示词覆盖" } else { "Remove prompt override" })
                            .clicked()
                        {
                            let mut next = b.clone();
                            remove_prompt_from_binding(&mut next);
                            persist_or_delete_binding(ctrl, next);
                        }
                    }
                    for sc in &b.scenarios {
                        badge(ui, format!("scenario:{sc}"), SUCCESS);
                        if ui
                            .small_button("×")
                            .on_hover_text(if is_zh { "移除此场景" } else { "Remove scenario" })
                            .clicked()
                        {
                            let mut next = b.clone();
                            remove_scenario_from_binding(&mut next, sc);
                            persist_or_delete_binding(ctrl, next);
                        }
                    }
                    for sk in &b.skill_ops {
                        let (lbl, can_toggle) = match &sk.op {
                            BindOp::Add { mode, version } => {
                                let m = match mode {
                                    SkillActivationMode::OnDemand => if is_zh { "按需" } else { "OnDemand" },
                                    SkillActivationMode::Always => if is_zh { "常驻" } else { "Always" },
                                };
                                let s = match version {
                                    VersionPin::Latest => format!("{} · {m}", sk.skill_id),
                                    VersionPin::Pinned(v) => format!("{}@v{v} · {m}", sk.skill_id),
                                };
                                (s, true)
                            }
                            BindOp::Disable => (format!("-{}", sk.skill_id), false),
                        };
                        if can_toggle {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(lbl).small().color(Color32::WHITE))
                                        .fill(Color32::from_rgb(30, 58, 138))
                                        .stroke(egui::Stroke::new(1.0, ACCENT)),
                                )
                                .on_hover_text(if is_zh {
                                    "点击切换 按需 ↔ 常驻"
                                } else {
                                    "Click to toggle OnDemand ↔ Always"
                                })
                                .clicked()
                            {
                                let mut next = b.clone();
                                if toggle_skill_mode_in_binding(&mut next, &sk.skill_id) {
                                    ctrl.upsert_capability_binding(next);
                                }
                            }
                        } else {
                            badge(ui, lbl, WARNING);
                        }
                        if ui
                            .small_button("×")
                            .on_hover_text(if is_zh { "仅移除此项" } else { "Remove this chip" })
                            .clicked()
                        {
                            let mut next = b.clone();
                            remove_skill_from_binding(&mut next, &sk.skill_id);
                            persist_or_delete_binding(ctrl, next);
                        }
                    }
                });
            }
        }

        ui.add_space(6.0);
        // Pickers for Skills, Scenarios, and Prompt overrides.
        ui.horizontal_wrapped(|ui| {
            let selected_txt = if ctrl.drafts.bind_skill_id.is_empty() {
                if is_zh { "选择技能..." } else { "Pick skill..." }
            } else {
                ctrl.drafts.bind_skill_id.as_str()
            };
            egui::ComboBox::from_id_salt(("bind_skill_picker", project_id, &scope_label))
                .width(136.0)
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
                    .desired_width(48.0)
                    .font(egui::FontId::monospace(12.0))
                    .hint_text("@vN"),
            )
            .on_hover_text(if is_zh {
                "可选：固定版本（如 @v2），留空则跟随最新"
            } else {
                "Optional: pin version (e.g. @v2); leave blank for latest"
            });

            let has_skill = !ctrl.drafts.bind_skill_id.trim().is_empty();
            if primary_cta(
                ui,
                if is_zh { "+ 绑定技能" } else { "+ Add Skill" },
                has_skill,
                if is_zh { "请先选择一个技能" } else { "Pick a skill first" },
            )
            .clicked()
            {
                let skill_id = ctrl.drafts.bind_skill_id.trim().to_string();
                let version = parse_version_pin(&ctrl.drafts.bind_skill_version);
                let mut binding = existing_or_new_binding(ctrl, &scope, project_id);
                remove_skill_from_binding(&mut binding, &skill_id);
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
                    egui::Button::new(if is_zh { "禁用" } else { "Disable" }),
                )
                .clicked()
            {
                let skill_id = ctrl.drafts.bind_skill_id.trim().to_string();
                let mut binding = existing_or_new_binding(ctrl, &scope, project_id);
                remove_skill_from_binding(&mut binding, &skill_id);
                binding.skill_ops.push(SkillBindingEntry {
                    skill_id,
                    op: BindOp::Disable,
                });
                ctrl.drafts.bind_skill_id.clear();
                ctrl.upsert_capability_binding(binding);
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let sc_lbl = if ctrl.cap_bind_scenario_id.is_empty() {
                if is_zh { "绑定场景..." } else { "Pick scenario..." }
            } else {
                ctrl.cap_bind_scenario_id.as_str()
            };
            egui::ComboBox::from_id_salt(("bind_scenario_picker", project_id, &scope_label))
                .width(126.0)
                .selected_text(sc_lbl)
                .show_ui(ui, |ui| {
                    for sc in &available_scenarios {
                        ui.selectable_value(&mut ctrl.cap_bind_scenario_id, sc.clone(), sc);
                    }
                });
            if ui
                .add_enabled(
                    !ctrl.cap_bind_scenario_id.trim().is_empty(),
                    egui::Button::new(if is_zh { "+ 场景" } else { "+ Scenario" }),
                )
                .clicked()
            {
                let sc = ctrl.cap_bind_scenario_id.trim().to_string();
                let mut binding = existing_or_new_binding(ctrl, &scope, project_id);
                if !binding.scenarios.contains(&sc) {
                    binding.scenarios.push(sc);
                }
                ctrl.cap_bind_scenario_id.clear();
                ctrl.upsert_capability_binding(binding);
            }

            let pr_lbl = if ctrl.cap_bind_prompt_id.is_empty() {
                if is_zh { "提示词覆盖..." } else { "Prompt override..." }
            } else {
                ctrl.cap_bind_prompt_id.as_str()
            };
            egui::ComboBox::from_id_salt(("bind_prompt_picker", project_id, &scope_label))
                .width(126.0)
                .selected_text(pr_lbl)
                .show_ui(ui, |ui| {
                    for pr in &available_prompts {
                        ui.selectable_value(&mut ctrl.cap_bind_prompt_id, pr.clone(), pr);
                    }
                });
            if ui
                .add_enabled(
                    !ctrl.cap_bind_prompt_id.trim().is_empty(),
                    egui::Button::new(if is_zh { "应用" } else { "Set" }),
                )
                .clicked()
            {
                let pr = ctrl.cap_bind_prompt_id.trim().to_string();
                let mut binding = existing_or_new_binding(ctrl, &scope, project_id);
                binding.prompt_override = Some(pr);
                ctrl.cap_bind_prompt_id.clear();
                ctrl.upsert_capability_binding(binding);
            }
        });
    });
}

fn preview_task_spec(project_id: &str, lane: RiskLane) -> Option<TaskSpec> {
    if lane == RiskLane::Standard {
        return None;
    }
    Some(TaskSpec {
        id: Some("preview".into()),
        project_id: project_id.to_string(),
        swarm_id: None,
        title: "Preview".into(),
        description: String::new(),
        deps: vec![],
        lane,
        execution_mode: TaskExecutionMode::Single,
        scope: None,
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        assignee_bot_id: None,
        actor_id: Some("human".into()),
        branch: None,
        status: None,
    })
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
    let screen = ctx.content_rect().size();
    let modal_w = (screen.x - 48.0).clamp(420.0, 660.0);
    let modal_h = (screen.y - 80.0).clamp(320.0, 500.0);
    egui::Window::new(i18n::t(loc, "cap.preview_ctx"))
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(modal_w, modal_h))
        .show(ctx, |ui| {
            // Interactive Role & RiskLane selectors re-query daemon immediately!
            let mut changed = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(if is_zh { "角色:" } else { "Role:" }).small().color(TEXT_MUTED));
                if segmented_control(
                    ui,
                    &mut ctrl.preview_role,
                    &[
                        (BotRole::Worker, i18n::bot_role_label(loc, BotRole::Worker)),
                        (BotRole::Reviewer, i18n::bot_role_label(loc, BotRole::Reviewer)),
                        (BotRole::Planner, i18n::bot_role_label(loc, BotRole::Planner)),
                        (BotRole::Admin, i18n::bot_role_label(loc, BotRole::Admin)),
                    ],
                ) {
                    changed = true;
                }
                ui.label(RichText::new(if is_zh { "车道:" } else { "Lane:" }).small().color(TEXT_MUTED));
                if segmented_control(
                    ui,
                    &mut ctrl.preview_lane,
                    &[
                        (RiskLane::Fast, i18n::risk_lane_label(loc, RiskLane::Fast)),
                        (RiskLane::Standard, i18n::risk_lane_label(loc, RiskLane::Standard)),
                        (RiskLane::Full, i18n::risk_lane_label(loc, RiskLane::Full)),
                    ],
                ) {
                    changed = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button(i18n::t(loc, "action.copy")).clicked() {
                        ui.ctx().copy_text(preview.hot_context_md.clone());
                    }
                });
            });
            if changed && let Some(pid) = ctrl.active_project().map(|p| p.id.clone()) {
                let spec = preview_task_spec(&pid, ctrl.preview_lane);
                ctrl.preview_capabilities(pid, ctrl.preview_role, None, spec);
            }

            let b = &preview.bundle;
            ui.add_space(4.0);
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
            });

            ui.add_space(6.0);
            let ratio = if preview.budget_tokens == 0 {
                0.0
            } else {
                (preview.estimated_tokens as f32 / preview.budget_tokens as f32).clamp(0.0, 1.0)
            };
            // Render token text ABOVE a textless progress bar so "tokens" never clips!
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if is_zh { "热记忆预算" } else { "Hot Memory Budget" })
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} / {} tokens",
                            preview.estimated_tokens, preview.budget_tokens
                        ))
                        .monospace()
                        .small()
                        .color(if ratio > 0.9 { WARNING } else { TEXT_PRIMARY }),
                    );
                });
            });
            ui.add(egui::ProgressBar::new(ratio).desired_height(8.0));

            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("preview_modal_body")
                .max_height((modal_h - 155.0).max(120.0))
                .show(ui, |ui| {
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
                                .desired_rows(10)
                                .desired_width(f32::INFINITY),
                        );
                    });
                });
        });
    ctrl.show_preview_modal = open;
}
