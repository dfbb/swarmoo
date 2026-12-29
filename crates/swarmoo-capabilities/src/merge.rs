use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BlackboardTask, BotRole, CapabilityAsset, CapabilityBinding,
    CapabilityKind, EnforcedRunPolicy, ModelSlot, RatchetSpec, ResolvedCapabilityBundle,
    ResolvedSkillEntry, RiskLane, ScenarioAsset, SkillActivationMode, SkillBindingEntry,
    VersionPin, WorkerRunRole,
};

use crate::asset::{load_project_ratchets, sha256_hex};
use crate::version::{atomic_write_bytes, layer_root, resolve_in_layer};
use crate::{CapabilityError, CapabilityLibrary};

const MUTATING_SWARMOO_TOOLS: [&str; 5] = [
    "bb_cas_set",
    "bot_spawn",
    "inbox_ack",
    "task_create",
    "task_submit_pow",
];

pub struct ResolveBundleRequest<'a> {
    pub project_id: &'a str,
    pub project_repo: Option<&'a Path>,
    pub bindings: &'a [CapabilityBinding],
    pub role: BotRole,
    pub worker_role: Option<WorkerRunRole>,
    pub bot_id: Option<&'a str>,
    pub task: Option<&'a BlackboardTask>,
    pub explicit_model_slot: Option<ModelSlot>,
}

fn default_prompt_id(role: BotRole, worker_role: Option<WorkerRunRole>) -> &'static str {
    match worker_role {
        Some(WorkerRunRole::FinalReviewer) => "final_reviewer",
        Some(WorkerRunRole::SpecialistReviewer) => "reviewer",
        Some(WorkerRunRole::Planner) => "planner",
        Some(WorkerRunRole::Challenger) => "challenger",
        Some(WorkerRunRole::SpecAuditor) => "spec_auditor",
        Some(WorkerRunRole::AdversarialAuditor) => "adversarial_auditor",
        Some(WorkerRunRole::HandoffDistiller) => "handoff_distiller",
        Some(
            WorkerRunRole::Implementer
            | WorkerRunRole::RaceCandidateA
            | WorkerRunRole::RaceCandidateB,
        ) => "worker",
        None => match role {
            BotRole::Admin => "admin",
            BotRole::Planner => "planner",
            BotRole::Worker => "worker",
            BotRole::Reviewer => "reviewer",
        },
    }
}

fn default_tools_for_role(role: BotRole, worker_role: Option<WorkerRunRole>) -> Vec<String> {
    let tools: &[&str] = match worker_role {
        Some(WorkerRunRole::HandoffDistiller) => &[
            "bb_get",
            "bb_search",
            "orchestration_list",
            "orchestration_status",
            "orchestration_handoff_get",
            "swarm_bus_read",
            "skill_list",
            "skill_read",
        ],
        Some(
            WorkerRunRole::Challenger
            | WorkerRunRole::SpecAuditor
            | WorkerRunRole::AdversarialAuditor,
        ) => &[
            "bb_get",
            "bb_search",
            "orchestration_list",
            "orchestration_status",
            "orchestration_handoff_get",
            "orchestration_audit_submit",
            "swarm_bus_post",
            "swarm_bus_read",
            "skill_list",
            "skill_read",
        ],
        Some(WorkerRunRole::Planner) => &[
            "bb_get",
            "bb_search",
            "inbox_send",
            "chat_post",
            "orchestration_list",
            "orchestration_status",
            "orchestration_handoff_get",
            "orchestration_propose_plan",
            "swarm_bus_read",
            "skill_list",
            "skill_read",
        ],
        Some(
            WorkerRunRole::Implementer
            | WorkerRunRole::RaceCandidateA
            | WorkerRunRole::RaceCandidateB,
        ) => &[
            "bb_get",
            "bb_cas_set",
            "bb_search",
            "inbox_send",
            "inbox_list",
            "inbox_ack",
            "chat_post",
            "chat_list",
            "project_list",
            "task_submit_pow",
            "orchestration_list",
            "orchestration_status",
            "orchestration_handoff_get",
            "swarm_bus_post",
            "swarm_bus_read",
            "swarm_bus_ack",
            "skill_list",
            "skill_read",
        ],
        Some(WorkerRunRole::SpecialistReviewer | WorkerRunRole::FinalReviewer) => &[
            "bb_get",
            "bb_search",
            "inbox_send",
            "inbox_list",
            "chat_post",
            "chat_list",
            "bot_list",
            "project_list",
            "task_list",
            "task_review",
            "orchestration_list",
            "orchestration_status",
            "orchestration_handoff_get",
            "swarm_bus_read",
            "skill_list",
            "skill_read",
        ],
        None => match role {
            BotRole::Admin => &[
                "bb_get",
                "bb_cas_set",
                "bb_search",
                "inbox_send",
                "inbox_list",
                "inbox_ack",
                "chat_post",
                "chat_list",
                "bot_list",
                "bot_spawn",
                "project_list",
                "task_create",
                "task_list",
                "task_submit_pow",
                "task_review",
                "orchestration_list",
                "orchestration_status",
                "orchestration_handoff_get",
                "swarm_bus_read",
                "skill_list",
                "skill_read",
            ],
            BotRole::Planner => &[
                "bb_get",
                "bb_search",
                "inbox_send",
                "chat_post",
                "orchestration_list",
                "orchestration_status",
                "orchestration_handoff_get",
                "orchestration_propose_plan",
                "swarm_bus_read",
                "skill_list",
                "skill_read",
            ],
            BotRole::Worker => &[
                "bb_get",
                "bb_cas_set",
                "bb_search",
                "inbox_send",
                "inbox_list",
                "inbox_ack",
                "chat_post",
                "chat_list",
                "project_list",
                "task_submit_pow",
                "orchestration_list",
                "orchestration_status",
                "orchestration_handoff_get",
                "swarm_bus_post",
                "swarm_bus_read",
                "swarm_bus_ack",
                "skill_list",
                "skill_read",
            ],
            BotRole::Reviewer => &[
                "bb_get",
                "bb_search",
                "inbox_send",
                "inbox_list",
                "chat_post",
                "chat_list",
                "bot_list",
                "project_list",
                "task_list",
                "task_review",
                "orchestration_list",
                "orchestration_status",
                "orchestration_handoff_get",
                "swarm_bus_read",
                "skill_list",
                "skill_read",
            ],
        },
    };
    tools.iter().map(|s| (*s).to_string()).collect()
}

fn role_forces_read_only(role: BotRole, worker_role: Option<WorkerRunRole>) -> bool {
    role.is_read_only() || worker_role.is_some_and(WorkerRunRole::is_read_only)
}

fn is_specialized_orchestration_role(worker_role: Option<WorkerRunRole>) -> bool {
    matches!(
        worker_role,
        Some(
            WorkerRunRole::Planner
                | WorkerRunRole::Challenger
                | WorkerRunRole::SpecAuditor
                | WorkerRunRole::AdversarialAuditor
                | WorkerRunRole::HandoffDistiller
        )
    )
}

fn apply_skill_ops(
    active: &mut BTreeMap<String, (SkillActivationMode, VersionPin)>,
    ops: &[SkillBindingEntry],
) {
    for entry in ops {
        match &entry.op {
            BindOp::Add { mode, version } => {
                active.insert(entry.skill_id.clone(), (*mode, version.clone()));
            }
            BindOp::Disable => {
                active.remove(&entry.skill_id);
            }
        }
    }
}

fn merge_ratchets(target: &mut Vec<RatchetSpec>, incoming: &[RatchetSpec]) {
    for ratchet in incoming {
        if let Some(existing) = target.iter_mut().find(|r| r.id == ratchet.id) {
            *existing = ratchet.clone();
        } else {
            target.push(ratchet.clone());
        }
    }
}

fn apply_prompt_override(
    current: &mut (String, VersionPin),
    prompt_override: Option<&str>,
    prompt_version: &VersionPin,
) {
    if let Some(id) = prompt_override
        && !id.trim().is_empty()
    {
        *current = (id.to_string(), prompt_version.clone());
    }
}

fn load_scenario(
    lib: &CapabilityLibrary,
    id: &str,
    project_repo: Option<&Path>,
) -> Result<ScenarioAsset, CapabilityError> {
    match lib.get_asset(CapabilityKind::Scenario, id, project_repo, VersionPin::Latest)? {
        CapabilityAsset::Scenario(s) => Ok(s),
        _ => Err(CapabilityError::InvalidScenario(format!(
            "asset '{id}' is not a scenario"
        ))),
    }
}

fn apply_binding(
    lib: &CapabilityLibrary,
    binding: &CapabilityBinding,
    project_repo: Option<&Path>,
    prompt_sel: &mut (String, VersionPin),
    active_skills: &mut BTreeMap<String, (SkillActivationMode, VersionPin)>,
    effective_lane: &mut RiskLane,
    scenario_ratchets: &mut Vec<RatchetSpec>,
    allow_prompt_override: bool,
) -> Result<(), CapabilityError> {
    if allow_prompt_override {
        apply_prompt_override(
            prompt_sel,
            binding.prompt_override.as_deref(),
            &binding.prompt_version,
        );
    }
    apply_skill_ops(active_skills, &binding.skill_ops);
    for scenario_id in &binding.scenarios {
        let scenario = load_scenario(lib, scenario_id, project_repo)?;
        *effective_lane = (*effective_lane).max(scenario.default_lane);
        if allow_prompt_override {
            apply_prompt_override(
                prompt_sel,
                scenario.prompt_override.as_deref(),
                &scenario.prompt_version,
            );
        }
        apply_skill_ops(active_skills, &scenario.skills);
        merge_ratchets(scenario_ratchets, &scenario.ratchets);
    }
    Ok(())
}

fn skill_root_for_entry(
    lib: &CapabilityLibrary,
    id: &str,
    layer: AssetLayer,
    version: u32,
    project_repo: Option<&Path>,
) -> Result<Option<PathBuf>, CapabilityError> {
    if layer == AssetLayer::Builtin {
        return Ok(None);
    }
    let root = layer_root(lib.paths(), layer, project_repo)?;
    if let Some((_, snap_dir)) = resolve_in_layer(
        &root,
        CapabilityKind::Skill,
        id,
        &VersionPin::Pinned(version),
    )? {
        return Ok(Some(snap_dir));
    }
    let live = crate::version::live_asset_path(&root, CapabilityKind::Skill, id);
    Ok(live.exists().then_some(live))
}

pub fn resolve_bundle(
    lib: &CapabilityLibrary,
    req: &ResolveBundleRequest<'_>,
) -> Result<ResolvedCapabilityBundle, CapabilityError> {
    let mut prompt_sel = (
        default_prompt_id(req.role, req.worker_role).to_string(),
        VersionPin::Latest,
    );
    // Keep specialized orchestration prompt IDs isolated from generic Global/Project/Role overrides.
    let allow_generic_prompt_override = !is_specialized_orchestration_role(req.worker_role);
    let mut active_skills: BTreeMap<String, (SkillActivationMode, VersionPin)> = BTreeMap::new();
    let mut effective_lane = req.task.map_or(RiskLane::Standard, |t| t.lane);

    // Freeze project-level trusted ratchets strictly from primary_repo_path pre-run.
    let mut ratchets = match req.project_repo {
        Some(repo) => load_project_ratchets(repo)?,
        None => Vec::new(),
    };

    // L1: Global binding
    for binding in req
        .bindings
        .iter()
        .filter(|b| b.project_id.is_empty() && matches!(b.scope, BindingScope::Global))
    {
        apply_binding(
            lib,
            binding,
            req.project_repo,
            &mut prompt_sel,
            &mut active_skills,
            &mut effective_lane,
            &mut ratchets,
            allow_generic_prompt_override,
        )?;
    }

    // L2: Project binding + project scenarios in declared order
    for binding in req.bindings.iter().filter(|b| {
        b.project_id == req.project_id
            && matches!(&b.scope, BindingScope::Project(pid) if pid == req.project_id)
    }) {
        apply_binding(
            lib,
            binding,
            req.project_repo,
            &mut prompt_sel,
            &mut active_skills,
            &mut effective_lane,
            &mut ratchets,
            allow_generic_prompt_override,
        )?;
    }

    // L3: Global Role -> Project Role -> Bot
    for binding in req.bindings.iter().filter(|b| {
        b.project_id.is_empty() && matches!(b.scope, BindingScope::Role(r) if r == req.role)
    }) {
        apply_binding(
            lib,
            binding,
            req.project_repo,
            &mut prompt_sel,
            &mut active_skills,
            &mut effective_lane,
            &mut ratchets,
            allow_generic_prompt_override,
        )?;
    }
    for binding in req.bindings.iter().filter(|b| {
        b.project_id == req.project_id && matches!(b.scope, BindingScope::Role(r) if r == req.role)
    }) {
        apply_binding(
            lib,
            binding,
            req.project_repo,
            &mut prompt_sel,
            &mut active_skills,
            &mut effective_lane,
            &mut ratchets,
            allow_generic_prompt_override,
        )?;
    }
    if let Some(bot_id) = req.bot_id {
        for binding in req.bindings.iter().filter(|b| {
            b.project_id == req.project_id
                && matches!(&b.scope, BindingScope::Bot(bid) if bid == bot_id)
        }) {
            apply_binding(
                lib,
                binding,
                req.project_repo,
                &mut prompt_sel,
                &mut active_skills,
                &mut effective_lane,
                &mut ratchets,
                true,
            )?;
        }
    }

    // L4: Task binding + task record fields (scenarios, prompt_override, skill_ops, ratchets)
    if let Some(task) = req.task {
        for binding in req.bindings.iter().filter(|b| {
            b.project_id == req.project_id
                && matches!(&b.scope, BindingScope::Task(tid) if tid == &task.id)
        }) {
            apply_binding(
                lib,
                binding,
                req.project_repo,
                &mut prompt_sel,
                &mut active_skills,
                &mut effective_lane,
                &mut ratchets,
                true,
            )?;
        }
        for scenario_id in &task.scenarios {
            let scenario = load_scenario(lib, scenario_id, req.project_repo)?;
            effective_lane = effective_lane.max(scenario.default_lane);
            apply_prompt_override(
                &mut prompt_sel,
                scenario.prompt_override.as_deref(),
                &scenario.prompt_version,
            );
            apply_skill_ops(&mut active_skills, &scenario.skills);
            merge_ratchets(&mut ratchets, &scenario.ratchets);
        }
        apply_prompt_override(
            &mut prompt_sel,
            task.prompt_override.as_deref(),
            &VersionPin::Latest,
        );
        apply_skill_ops(&mut active_skills, &task.skill_ops);
        merge_ratchets(&mut ratchets, &task.ratchets);
    }

    let prompt_asset = match lib.get_asset(
        CapabilityKind::Prompt,
        &prompt_sel.0,
        req.project_repo,
        prompt_sel.1,
    )? {
        CapabilityAsset::Prompt(p) => p,
        _ => {
            return Err(CapabilityError::InvalidFrontmatter(format!(
                "asset '{}' is not a prompt",
                prompt_sel.0
            )));
        }
    };

    let mut always_skills = Vec::new();
    let mut on_demand_skills = Vec::new();
    for (skill_id, (mode, version_pin)) in active_skills {
        let skill_asset =
            match lib.get_asset(CapabilityKind::Skill, &skill_id, req.project_repo, version_pin)? {
                CapabilityAsset::Skill(s) => s,
                _ => {
                    return Err(CapabilityError::InvalidFrontmatter(format!(
                        "asset '{skill_id}' is not a skill"
                    )));
                }
            };
        let root_dir = skill_root_for_entry(
            lib,
            &skill_asset.id,
            skill_asset.layer,
            skill_asset.version,
            req.project_repo,
        )?;
        let entry = ResolvedSkillEntry {
            id: skill_asset.id,
            layer: skill_asset.layer,
            version: skill_asset.version,
            mode,
            description: skill_asset.frontmatter.description,
            stripped_body: skill_asset.stripped_body,
            root_dir,
        };
        match mode {
            SkillActivationMode::Always => always_skills.push(entry),
            SkillActivationMode::OnDemand => on_demand_skills.push(entry),
        }
    }

    let read_only =
        role_forces_read_only(req.role, req.worker_role) || prompt_asset.frontmatter.read_only;
    let model_slot = req
        .explicit_model_slot
        .or(prompt_asset.frontmatter.model_slot)
        .unwrap_or_else(|| req.role.default_model_slot());

    let mut allowed_swarmoo_tools = if prompt_asset.frontmatter.tools.is_empty() {
        default_tools_for_role(req.role, req.worker_role)
    } else {
        prompt_asset.frontmatter.tools.clone()
    };
    for required in ["skill_list", "skill_read"] {
        if !allowed_swarmoo_tools.iter().any(|t| t == required) {
            allowed_swarmoo_tools.push(required.to_string());
        }
    }
    let is_planner = matches!(req.worker_role, Some(WorkerRunRole::Planner))
        || (req.worker_role.is_none() && req.role == BotRole::Planner);
    let is_orch_auditor = matches!(
        req.worker_role,
        Some(
            WorkerRunRole::Challenger
                | WorkerRunRole::SpecAuditor
                | WorkerRunRole::AdversarialAuditor
        )
    );
    if !is_planner {
        allowed_swarmoo_tools.retain(|t| t != "orchestration_propose_plan");
    }
    if !is_orch_auditor {
        allowed_swarmoo_tools.retain(|t| t != "orchestration_audit_submit");
    }
    if read_only {
        allowed_swarmoo_tools.retain(|t| !MUTATING_SWARMOO_TOOLS.contains(&t.as_str()));
    }

    let mut bundle = ResolvedCapabilityBundle {
        bundle_hash: String::new(),
        prompt_id: prompt_asset.id,
        prompt_version: prompt_asset.version,
        prompt_layer: prompt_asset.layer,
        prompt_body: prompt_asset.stripped_body,
        always_skills,
        on_demand_skills,
        effective_lane,
        ratchets,
        policy: EnforcedRunPolicy {
            model_slot,
            read_only,
            allowed_swarmoo_tools,
        },
    };

    let canonical_bytes = serde_json::to_vec(&bundle)?;
    bundle.bundle_hash = sha256_hex(&canonical_bytes);

    let bundle_path = lib
        .paths()
        .bundles_dir()
        .join(format!("{}.json", bundle.bundle_hash));
    if !bundle_path.exists() {
        let persisted = serde_json::to_vec_pretty(&bundle)?;
        atomic_write_bytes(&bundle_path, &persisted)?;
    }

    Ok(bundle)
}
