use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{EngineKind, Locale, SafetyMode, default_ratchet_timeout_secs};

pub const DEFAULT_HOT_TOKEN_BUDGET: usize = 2_500;
pub const DEFAULT_MAX_CONCURRENT_WORKERS: usize = 4;
pub const DEFAULT_MAINTENANCE_INTERVAL_SECS: u64 = 3;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config io error: {0}")]
    Io(#[from] io::Error),
    #[error("config parse error: {0}")]
    Deserialize(#[from] toml::de::Error),
    #[error("config serialize error: {0}")]
    Serialize(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub locale: Locale,
    pub default_safety_mode: SafetyMode,
    pub model_tiering: ModelTieringConfig,
    pub remote: RemoteConfig,
    pub sleepytoken: SleepytokenConfig,
    pub custom_llm_api: Option<CustomLlmApiConfig>,
    pub reset_card_hooks: Vec<ResetCardHookConfig>,
    pub stops: BTreeMap<String, StopHookConfig>,
    pub reserve_percent: f32,
    pub hot_token_budget: usize,
    pub scheduler: SchedulerConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            locale: Locale::En,
            default_safety_mode: SafetyMode::Tiered,
            model_tiering: ModelTieringConfig::default(),
            remote: RemoteConfig::default(),
            sleepytoken: SleepytokenConfig::default(),
            custom_llm_api: None,
            reset_card_hooks: Vec::new(),
            stops: BTreeMap::new(),
            reserve_percent: 5.0,
            hot_token_budget: DEFAULT_HOT_TOKEN_BUDGET,
            scheduler: SchedulerConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulerConfig {
    pub max_concurrent_workers: usize,
    pub maintenance_interval_secs: u64,
    pub default_ratchet_timeout_secs: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_concurrent_workers: DEFAULT_MAX_CONCURRENT_WORKERS,
            maintenance_interval_secs: DEFAULT_MAINTENANCE_INTERVAL_SECS,
            default_ratchet_timeout_secs: default_ratchet_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlotModelConfig {
    pub model: String,
    pub allow_flagship: bool,
    pub effort: Option<String>,
    pub engine_models: BTreeMap<EngineKind, String>,
}

impl Default for SlotModelConfig {
    fn default() -> Self {
        Self {
            model: "default".into(),
            allow_flagship: false,
            effort: None,
            engine_models: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelTieringConfig {
    pub planner: SlotModelConfig,
    pub coder: SlotModelConfig,
    pub reviewer: SlotModelConfig,
    pub automation_summarizer: SlotModelConfig,
}

impl Default for ModelTieringConfig {
    fn default() -> Self {
        Self {
            planner: SlotModelConfig {
                model: String::new(),
                allow_flagship: true,
                effort: None,
                engine_models: BTreeMap::new(),
            },
            coder: SlotModelConfig {
                model: String::new(),
                allow_flagship: true,
                effort: None,
                engine_models: BTreeMap::new(),
            },
            reviewer: SlotModelConfig {
                model: String::new(),
                allow_flagship: true,
                effort: None,
                engine_models: BTreeMap::new(),
            },
            automation_summarizer: SlotModelConfig {
                model: String::new(),
                allow_flagship: false,
                effort: None,
                engine_models: BTreeMap::new(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    pub enabled: bool,
    pub bind_addr: String,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: "127.0.0.1:0".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SleepytokenSourcesConfig {
    pub swarmoo_sessions: bool,
    pub markdown_dirs: Vec<PathBuf>,
    pub repo_docs: bool,
    pub gh_issues: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SleepytokenConfig {
    pub enabled: bool,
    pub max_reset_window_secs: u64,
    pub min_remaining_pct: f32,
    pub tier1_only: bool,
    pub sources: SleepytokenSourcesConfig,
}

impl Default for SleepytokenConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_reset_window_secs: 7200,
            min_remaining_pct: 20.0,
            tier1_only: true,
            sources: SleepytokenSourcesConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomLlmApiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResetCardHookConfig {
    pub engine: EngineKind,
    pub account_profile: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub trigger_remaining_pct: f32,
    pub trigger_window: String,
    pub cooldown_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StopHookConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigPatch {
    pub locale: Option<Locale>,
    pub default_safety_mode: Option<SafetyMode>,
    pub model_tiering: Option<ModelTieringConfig>,
    pub remote: Option<RemoteConfig>,
    pub sleepytoken: Option<SleepytokenConfig>,
    pub custom_llm_api: Option<Option<CustomLlmApiConfig>>,
    pub reset_card_hooks: Option<Vec<ResetCardHookConfig>>,
    pub stops: Option<BTreeMap<String, StopHookConfig>>,
    pub reserve_percent: Option<f32>,
    pub hot_token_budget: Option<usize>,
    pub scheduler: Option<SchedulerConfig>,
}

impl Config {
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let mut cfg: Self = toml::from_str(&raw)?;
                cfg.normalize_legacy_models();
                Ok(cfg)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(ConfigError::Io(err)),
        }
    }

    fn normalize_legacy_models(&mut self) {
        for slot in [
            &mut self.model_tiering.planner,
            &mut self.model_tiering.coder,
            &mut self.model_tiering.reviewer,
            &mut self.model_tiering.automation_summarizer,
        ] {
            if matches!(
                slot.model.trim(),
                "default-planner" | "default-coder" | "default-reviewer" | "cheap-summarizer"
            ) {
                slot.model.clear();
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn apply_patch(&mut self, patch: ConfigPatch) {
        if let Some(locale) = patch.locale {
            self.locale = locale;
        }
        if let Some(mode) = patch.default_safety_mode {
            self.default_safety_mode = mode;
        }
        if let Some(tiering) = patch.model_tiering {
            self.model_tiering = tiering;
        }
        if let Some(remote) = patch.remote {
            self.remote = remote;
        }
        if let Some(sleepytoken) = patch.sleepytoken {
            self.sleepytoken = sleepytoken;
        }
        if let Some(api) = patch.custom_llm_api {
            self.custom_llm_api = api;
        }
        if let Some(hooks) = patch.reset_card_hooks {
            self.reset_card_hooks = hooks;
        }
        if let Some(stops) = patch.stops {
            self.stops = stops;
        }
        if let Some(reserve) = patch.reserve_percent {
            self.reserve_percent = reserve;
        }
        if let Some(budget) = patch.hot_token_budget {
            self.hot_token_budget = budget;
        }
        if let Some(scheduler) = patch.scheduler {
            self.scheduler = scheduler;
        }
    }
}
