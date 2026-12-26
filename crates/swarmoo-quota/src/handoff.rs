use std::path::{Path, PathBuf};

use swarmoo_core::{EngineKind, ModelSlot, QuotaSnapshot};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCandidate {
    pub engine: EngineKind,
    pub account_profile: Option<String>,
    pub config_dir: Option<PathBuf>,
    pub cost_rank: u32,
}

#[derive(Debug, Clone)]
pub struct HandoffRequest<'a> {
    pub current_engine: EngineKind,
    pub current_profile: Option<&'a str>,
    pub candidates: &'a [AccountCandidate],
    pub snapshot: &'a QuotaSnapshot,
    pub reserve_percent: f32,
    pub slot: ModelSlot,
    pub branch: &'a str,
    pub reason: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffDecision {
    pub target_engine: EngineKind,
    pub target_profile: Option<String>,
    pub target_config_dir: Option<PathBuf>,
    pub env_overrides: Vec<(String, String)>,
    pub branch: String,
    pub same_engine: bool,
    pub reason: String,
    pub instructions: String,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum HandoffError {
    #[error(
        "no healthy fallback account or engine available for {current_engine:?} (reserve={reserve_percent}%)"
    )]
    NoHealthyTarget {
        current_engine: EngineKind,
        reserve_percent: f32,
    },
}

/// Returns a human-readable trigger reason if `(engine, profile)` is blocked, rate-limited,
/// or at/below `reserve_percent`.
pub fn needs_handoff(
    snapshot: &QuotaSnapshot,
    engine: EngineKind,
    profile: Option<&str>,
    reserve_percent: f32,
) -> Option<String> {
    if snapshot.blocked_engines.contains(&engine) {
        return Some(format!("{engine:?} is blocked or stopped"));
    }
    for w in &snapshot.windows {
        if w.engine != engine || w.account_profile.as_deref() != profile {
            continue;
        }
        if w.rate_limited {
            return Some(format!("{engine:?} {} window is rate-limited", w.window));
        }
        if w.remaining_pct <= reserve_percent {
            return Some(format!(
                "{engine:?} {} window remaining {:.1}% <= reserve {:.1}%",
                w.window, w.remaining_pct, reserve_percent
            ));
        }
    }
    None
}

/// Selects the lowest-cost healthy failover target: alternate accounts on the same engine
/// first, then cross-engine fallback pools, while excluding blocked/throttled targets.
pub fn select_handoff(req: HandoffRequest<'_>) -> Result<HandoffDecision, HandoffError> {
    let mut eligible: Vec<&AccountCandidate> = req
        .candidates
        .iter()
        .filter(|c| {
            let is_current = c.engine == req.current_engine
                && c.account_profile.as_deref() == req.current_profile;
            !is_current
                && needs_handoff(
                    req.snapshot,
                    c.engine,
                    c.account_profile.as_deref(),
                    req.reserve_percent,
                )
                .is_none()
        })
        .collect();

    eligible.sort_by_key(|c| {
        let same_engine_tier = if c.engine == req.current_engine { 0 } else { 1 };
        (
            same_engine_tier,
            c.cost_rank,
            engine_sort_key(c.engine),
            c.account_profile.as_deref().unwrap_or(""),
        )
    });

    let target = eligible.first().ok_or(HandoffError::NoHealthyTarget {
        current_engine: req.current_engine,
        reserve_percent: req.reserve_percent,
    })?;

    let same_engine = target.engine == req.current_engine;
    let env_overrides = target
        .config_dir
        .as_deref()
        .map(|dir| config_dir_env(target.engine, dir))
        .unwrap_or_default();

    let instructions = format!(
        "Hot Handoff ({reason}): checkpoint current changes on branch `{branch}`, generate structured `handoff.md` (goals, verified progress, remaining items, key paths), tear down {from_engine:?} ({from_profile}), and resume slot {slot:?} on {to_engine:?} ({to_profile}) using the same Worktree branch `{branch}`.",
        reason = req.reason,
        branch = req.branch,
        from_engine = req.current_engine,
        from_profile = req.current_profile.unwrap_or("default"),
        slot = req.slot,
        to_engine = target.engine,
        to_profile = target.account_profile.as_deref().unwrap_or("default"),
    );

    Ok(HandoffDecision {
        target_engine: target.engine,
        target_profile: target.account_profile.clone(),
        target_config_dir: target.config_dir.clone(),
        env_overrides,
        branch: req.branch.to_string(),
        same_engine,
        reason: req.reason.to_string(),
        instructions,
    })
}

fn config_dir_env(engine: EngineKind, dir: &Path) -> Vec<(String, String)> {
    let key = match engine {
        EngineKind::ClaudeCode => "CLAUDE_CONFIG_DIR",
        EngineKind::Codex => "CODEX_HOME",
        EngineKind::Agy => "AGY_CONFIG_DIR",
        EngineKind::OpenCode | EngineKind::Pi | EngineKind::DshTui => "HOME",
    };
    vec![(key.to_string(), dir.to_string_lossy().into_owned())]
}

fn engine_sort_key(engine: EngineKind) -> u8 {
    match engine {
        EngineKind::ClaudeCode => 0,
        EngineKind::Codex => 1,
        EngineKind::Agy => 2,
        EngineKind::OpenCode => 3,
        EngineKind::Pi => 4,
        EngineKind::DshTui => 5,
    }
}
