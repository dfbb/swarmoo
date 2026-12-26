use std::collections::BTreeMap;
use std::io;

use chrono::{DateTime, Utc};
use swarmoo_core::{EngineKind, QuotaSnapshot, ResetCardHookConfig};
use thiserror::Error;

use crate::env::ProbeEnv;

#[derive(Debug, Clone, PartialEq)]
pub struct ResetHookOutcome {
    pub hook_key: String,
    pub engine: EngineKind,
    pub account_profile: Option<String>,
    pub window: String,
    pub remaining_pct: f32,
    pub exit_code: i32,
    pub stdout: Vec<u8>,
}

#[derive(Debug, Error)]
pub enum ResetHookError {
    #[error("reset hook {hook_key} failed: {source}")]
    Io { hook_key: String, source: io::Error },
}

/// Evaluates pluggable per-CLI/account reset-card hooks and enforces cooldown suppression
/// using the injected `ProbeEnv` clock.
#[derive(Debug, Default)]
pub struct ResetHookScheduler {
    last_fired: BTreeMap<String, DateTime<Utc>>,
}

impl ResetHookScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn evaluate(
        &mut self,
        env: &dyn ProbeEnv,
        hooks: &[ResetCardHookConfig],
        snapshot: &QuotaSnapshot,
    ) -> Vec<Result<ResetHookOutcome, ResetHookError>> {
        let now = env.now_utc();
        let mut results = Vec::new();

        for hook in hooks {
            let matching = snapshot.windows.iter().find(|w| {
                w.engine == hook.engine
                    && w.window == hook.trigger_window
                    && (hook.account_profile.is_none() || w.account_profile == hook.account_profile)
                    && w.remaining_pct <= hook.trigger_remaining_pct
            });
            let Some(win) = matching else {
                continue;
            };

            let hook_key = format!(
                "{:?}:{}:{}",
                hook.engine,
                hook.account_profile.as_deref().unwrap_or("*"),
                hook.trigger_window
            );
            if let Some(last) = self.last_fired.get(&hook_key)
                && (now - *last).num_seconds() < hook.cooldown_secs as i64
            {
                continue;
            }

            let arg_refs: Vec<&str> = hook.args.iter().map(String::as_str).collect();
            let mut extra_env = vec![
                ("SWARMOO_RESET_ENGINE".into(), format!("{:?}", hook.engine)),
                ("SWARMOO_RESET_WINDOW".into(), win.window.clone()),
                (
                    "SWARMOO_RESET_REMAINING_PCT".into(),
                    format!("{:.1}", win.remaining_pct),
                ),
            ];
            if let Some(profile) = &win.account_profile {
                extra_env.push(("SWARMOO_RESET_ACCOUNT_PROFILE".into(), profile.clone()));
            }

            self.last_fired.insert(hook_key.clone(), now);
            match env.run_probe_cmd(&hook.command, &arg_refs, &extra_env) {
                Ok((exit_code, stdout)) => results.push(Ok(ResetHookOutcome {
                    hook_key,
                    engine: win.engine,
                    account_profile: win.account_profile.clone(),
                    window: win.window.clone(),
                    remaining_pct: win.remaining_pct,
                    exit_code,
                    stdout,
                })),
                Err(source) => results.push(Err(ResetHookError::Io { hook_key, source })),
            }
        }

        results
    }
}
