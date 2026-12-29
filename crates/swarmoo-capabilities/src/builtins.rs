use swarmoo_core::CapabilityKind;

pub const BUILTIN_PROMPT_IDS: [&str; 11] = [
    "admin",
    "planner",
    "worker",
    "reviewer",
    "final_reviewer",
    "challenger",
    "spec_auditor",
    "adversarial_auditor",
    "handoff_distiller",
    "sleepytoken_picker",
    "memory_compactor",
];

pub const BUILTIN_SKILL_IDS: [&str; 4] = [
    "adversarial-review",
    "check-changed",
    "deslop",
    "tdd-seam",
];

pub const BUILTIN_SCENARIO_IDS: [&str; 3] = [
    "bugfix-fast",
    "critical-full",
    "feature-standard",
];

pub fn builtin_ids(kind: CapabilityKind) -> &'static [&'static str] {
    match kind {
        CapabilityKind::Prompt => &BUILTIN_PROMPT_IDS,
        CapabilityKind::Skill => &BUILTIN_SKILL_IDS,
        CapabilityKind::Scenario => &BUILTIN_SCENARIO_IDS,
    }
}

pub fn builtin_prompt_markdown(id: &str) -> Option<&'static str> {
    match id {
        "admin" => Some(include_str!("../../../assets/prompts/admin.md")),
        "planner" => Some(include_str!("../../../assets/prompts/planner.md")),
        "worker" => Some(include_str!("../../../assets/prompts/worker.md")),
        "reviewer" => Some(include_str!("../../../assets/prompts/reviewer.md")),
        "final_reviewer" => Some(include_str!("../../../assets/prompts/final_reviewer.md")),
        "challenger" => Some(include_str!("../../../assets/prompts/challenger.md")),
        "spec_auditor" => Some(include_str!("../../../assets/prompts/spec_auditor.md")),
        "adversarial_auditor" => Some(include_str!(
            "../../../assets/prompts/adversarial_auditor.md"
        )),
        "handoff_distiller" => Some(include_str!("../../../assets/prompts/handoff_distiller.md")),
        "sleepytoken_picker" => Some(include_str!("../../../assets/prompts/sleepytoken_picker.md")),
        "memory_compactor" => Some(include_str!("../../../assets/prompts/memory_compactor.md")),
        _ => None,
    }
}

pub fn builtin_skill_markdown(id: &str) -> Option<&'static str> {
    match id {
        "check-changed" => Some(include_str!("../../../assets/skills/check-changed/SKILL.md")),
        "deslop" => Some(include_str!("../../../assets/skills/deslop/SKILL.md")),
        "tdd-seam" => Some(include_str!("../../../assets/skills/tdd-seam/SKILL.md")),
        "adversarial-review" => Some(include_str!(
            "../../../assets/skills/adversarial-review/SKILL.md"
        )),
        _ => None,
    }
}

pub fn builtin_scenario_yaml(id: &str) -> Option<&'static str> {
    match id {
        "bugfix-fast" => Some(include_str!("../../../assets/scenarios/bugfix-fast.yaml")),
        "feature-standard" => Some(include_str!(
            "../../../assets/scenarios/feature-standard.yaml"
        )),
        "critical-full" => Some(include_str!("../../../assets/scenarios/critical-full.yaml")),
        _ => None,
    }
}

pub fn builtin_raw(kind: CapabilityKind, id: &str) -> Option<&'static str> {
    match kind {
        CapabilityKind::Prompt => builtin_prompt_markdown(id),
        CapabilityKind::Skill => builtin_skill_markdown(id),
        CapabilityKind::Scenario => builtin_scenario_yaml(id),
    }
}
