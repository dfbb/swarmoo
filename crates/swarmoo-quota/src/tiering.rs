use swarmoo_core::{EngineKind, ModelSlot, ModelTieringConfig, SlotModelConfig};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    pub slot: ModelSlot,
    pub model: String,
    pub effort: Option<String>,
    pub is_flagship: bool,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TieringError {
    #[error("slot {slot:?} forbids flagship model {model:?} without explicit allow_flagship")]
    FlagshipDenied { slot: ModelSlot, model: String },
    #[error("slot {slot:?} has empty model name")]
    EmptyModel { slot: ModelSlot },
}

/// Deterministic heuristic separating cheap/summarizer tiers from flagship models.
/// Cheap qualifiers (`mini`, `nano`, `flash`, `lite`, `haiku`, `small`, `cheap`) take
/// precedence so models like `gpt-4o-mini` or `gemini-2.5-flash` are never blocked.
pub fn is_flagship_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(['-', '_', '/', ':', ' '])
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.iter().any(|t| {
        matches!(
            *t,
            "mini" | "nano" | "flash" | "lite" | "haiku" | "small" | "cheap"
        )
    }) {
        return false;
    }
    if lower.contains("gpt-5") || lower.contains("gpt-4o") {
        return true;
    }
    tokens
        .iter()
        .any(|t| matches!(*t, "opus" | "sonnet" | "o1" | "o3" | "pro" | "ultra" | "flagship"))
}

pub fn slot_config(tiering: &ModelTieringConfig, slot: ModelSlot) -> &SlotModelConfig {
    match slot {
        ModelSlot::Planner => &tiering.planner,
        ModelSlot::Coder => &tiering.coder,
        ModelSlot::Reviewer => &tiering.reviewer,
        ModelSlot::AutomationSummarizer => &tiering.automation_summarizer,
    }
}

pub fn merge_project_tiering(
    global: &ModelTieringConfig,
    project_override: Option<&ModelTieringConfig>,
) -> ModelTieringConfig {
    project_override.cloned().unwrap_or_else(|| global.clone())
}

pub fn resolve_slot(
    tiering: &ModelTieringConfig,
    slot: ModelSlot,
) -> Result<ResolvedModel, TieringError> {
    resolve_slot_with_override(tiering, slot, None)
}

pub fn resolve_slot_for_engine(
    tiering: &ModelTieringConfig,
    slot: ModelSlot,
    engine: EngineKind,
) -> Result<ResolvedModel, TieringError> {
    let cfg = slot_config(tiering, slot);
    let requested = cfg
        .engine_models
        .get(&engine)
        .map(String::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    resolve_slot_with_override(tiering, slot, requested)
}

fn normalize_effort(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    (!trimmed.is_empty() && !matches!(trimmed.as_str(), "default" | "auto")).then_some(trimmed)
}

/// Returns true when a configured model string represents the CLI's own default
/// (meaning Swarmoo should omit `--model` / `-m` on launch).
pub fn is_cli_default_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "default"
                | "auto"
                | "default-planner"
                | "default-coder"
                | "default-reviewer"
                | "cheap-summarizer"
        )
}

pub fn resolve_slot_with_override(
    tiering: &ModelTieringConfig,
    slot: ModelSlot,
    requested_model: Option<&str>,
) -> Result<ResolvedModel, TieringError> {
    let cfg = slot_config(tiering, slot);
    let model = requested_model.unwrap_or(&cfg.model).trim();
    if requested_model.is_some() && model.is_empty() {
        return Err(TieringError::EmptyModel { slot });
    }
    let effort = normalize_effort(cfg.effort.as_deref());
    if is_cli_default_model(model) {
        return Ok(ResolvedModel {
            slot,
            model: String::new(),
            effort,
            is_flagship: false,
        });
    }
    let is_flagship = is_flagship_model(model);
    if is_flagship && !cfg.allow_flagship {
        return Err(TieringError::FlagshipDenied {
            slot,
            model: model.to_string(),
        });
    }
    Ok(ResolvedModel {
        slot,
        model: model.to_string(),
        effort,
        is_flagship,
    })
}

pub fn validate_tiering(tiering: &ModelTieringConfig) -> Result<(), TieringError> {
    for slot in [
        ModelSlot::Planner,
        ModelSlot::Coder,
        ModelSlot::Reviewer,
        ModelSlot::AutomationSummarizer,
    ] {
        resolve_slot(tiering, slot)?;
        for engine_model in slot_config(tiering, slot).engine_models.values() {
            let trimmed = engine_model.trim();
            if !trimmed.is_empty() {
                resolve_slot_with_override(tiering, slot, Some(trimmed))?;
            }
        }
    }
    Ok(())
}
