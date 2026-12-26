use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;
use swarmoo_core::{BotState, EngineKind};
use swarmoo_vt::Terminal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSource {
    OscTitle,
    Bottom,
    Screen,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestRule {
    pub id: String,
    pub state: BotState,
    pub priority: i32,
    pub source: RuleSource,
    #[serde(default)]
    pub contains: Vec<String>,
    #[serde(default)]
    pub regex: Vec<String>,
    #[serde(default)]
    pub not_contains: Vec<String>,
    #[serde(default)]
    pub not_regex: Vec<String>,
    #[serde(skip)]
    compiled_regex: Vec<Regex>,
    #[serde(skip)]
    compiled_not_regex: Vec<Regex>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EngineManifest {
    pub id: String,
    pub program: String,
    pub rules: Vec<ManifestRule>,
}

impl EngineManifest {
    fn compile(mut self) -> Self {
        for rule in &mut self.rules {
            rule.compiled_regex = rule
                .regex
                .iter()
                .map(|p| Regex::new(p).unwrap_or_else(|e| panic!("invalid regex `{p}` in {}: {e}", rule.id)))
                .collect();
            rule.compiled_not_regex = rule
                .not_regex
                .iter()
                .map(|p| Regex::new(p).unwrap_or_else(|e| panic!("invalid not_regex `{p}` in {}: {e}", rule.id)))
                .collect();
        }
        self.rules.sort_by(|a, b| b.priority.cmp(&a.priority));
        self
    }

    pub fn has_idle_rule(&self) -> bool {
        self.rules.iter().any(|r| r.state == BotState::Idle)
    }

    fn match_text(&self, screen: &str, osc_titles: &[String]) -> Option<BotState> {
        let bottom = bottom_non_empty_lines(screen, 12);
        let osc_joined = osc_titles.join("\n");
        for rule in &self.rules {
            let haystack = match rule.source {
                RuleSource::OscTitle => osc_joined.as_str(),
                RuleSource::Bottom => bottom.as_str(),
                RuleSource::Screen => screen,
            };
            if haystack.is_empty() {
                continue;
            }
            let haystack_lower = haystack.to_ascii_lowercase();
            let contains_ok = rule.contains.is_empty()
                || rule
                    .contains
                    .iter()
                    .all(|needle| haystack_lower.contains(&needle.to_ascii_lowercase()));
            let regex_ok = rule.compiled_regex.is_empty()
                || rule.compiled_regex.iter().any(|re| re.is_match(haystack));
            let not_contains_ok = rule
                .not_contains
                .iter()
                .all(|needle| !haystack_lower.contains(&needle.to_ascii_lowercase()));
            let not_regex_ok = rule
                .compiled_not_regex
                .iter()
                .all(|re| !re.is_match(haystack));
            if contains_ok && regex_ok && not_contains_ok && not_regex_ok {
                return Some(rule.state);
            }
        }
        None
    }
}

pub fn load_embedded_manifest(engine: EngineKind) -> &'static EngineManifest {
    static CLAUDE: OnceLock<EngineManifest> = OnceLock::new();
    static CODEX: OnceLock<EngineManifest> = OnceLock::new();
    static AGY: OnceLock<EngineManifest> = OnceLock::new();
    static OPENCODE: OnceLock<EngineManifest> = OnceLock::new();
    static PI: OnceLock<EngineManifest> = OnceLock::new();
    static DSH: OnceLock<EngineManifest> = OnceLock::new();

    match engine {
        EngineKind::ClaudeCode => CLAUDE.get_or_init(|| {
            parse_manifest(include_str!("../../../assets/manifests/claude.toml"))
        }),
        EngineKind::Codex => CODEX.get_or_init(|| {
            parse_manifest(include_str!("../../../assets/manifests/codex.toml"))
        }),
        EngineKind::Agy => {
            AGY.get_or_init(|| parse_manifest(include_str!("../../../assets/manifests/agy.toml")))
        }
        EngineKind::OpenCode => OPENCODE.get_or_init(|| {
            parse_manifest(include_str!("../../../assets/manifests/opencode.toml"))
        }),
        EngineKind::Pi => {
            PI.get_or_init(|| parse_manifest(include_str!("../../../assets/manifests/pi.toml")))
        }
        EngineKind::DshTui => DSH.get_or_init(|| {
            parse_manifest(include_str!("../../../assets/manifests/dsh-tui.toml"))
        }),
    }
}

fn parse_manifest(raw: &str) -> EngineManifest {
    toml::from_str::<EngineManifest>(raw)
        .expect("embedded manifest TOML must be valid")
        .compile()
}

fn bottom_non_empty_lines(screen: &str, count: usize) -> String {
    let mut lines: Vec<&str> = screen
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.len() > count {
        lines.drain(..lines.len() - count);
    }
    lines.join("\n")
}

#[derive(Debug, Clone)]
pub struct StateDetector {
    engine: EngineKind,
    hook_hint: Option<BotState>,
}

impl StateDetector {
    pub fn new(engine: EngineKind) -> Self {
        Self {
            engine,
            hook_hint: None,
        }
    }

    pub fn observe_hook(&mut self, state: BotState) {
        self.hook_hint = Some(state);
    }

    pub fn clear_hook(&mut self) {
        self.hook_hint = None;
    }

    /// Clears a stale hook hint once an explicit manifest `Idle` rule matches the screen.
    pub fn clear_hook_if_idle_manifest(&mut self, term: &Terminal, osc_titles: &[String]) -> bool {
        if self.hook_hint.is_none() {
            return false;
        }
        let mut titles = osc_titles.to_vec();
        if !term.title().is_empty() && !titles.iter().any(|t| t == term.title()) {
            titles.push(term.title().to_string());
        }
        if load_embedded_manifest(self.engine)
            .match_text(&term.format_plain_active_screen(), &titles)
            == Some(BotState::Idle)
        {
            self.hook_hint = None;
            return true;
        }
        false
    }

    pub fn has_idle_rule(&self) -> bool {
        load_embedded_manifest(self.engine).has_idle_rule()
    }

    pub fn detect(&self, screen: &str, osc_titles: &[String]) -> BotState {
        self.detect_matched(screen, osc_titles)
            .unwrap_or(BotState::Idle)
    }

    pub fn detect_matched(&self, screen: &str, osc_titles: &[String]) -> Option<BotState> {
        let detected = load_embedded_manifest(self.engine).match_text(screen, osc_titles);
        // Active WaitingHuman or Error screen guards always win over stale hooks.
        if matches!(detected, Some(BotState::WaitingHuman | BotState::Error)) {
            return detected;
        }
        if let Some(hint) = self.hook_hint {
            return Some(hint);
        }
        detected
    }

    pub fn detect_from_terminal(&self, term: &Terminal, osc_titles: &[String]) -> BotState {
        self.detect_matched_from_terminal(term, osc_titles)
            .unwrap_or(BotState::Idle)
    }

    pub fn detect_matched_from_terminal(
        &self,
        term: &Terminal,
        osc_titles: &[String],
    ) -> Option<BotState> {
        let mut titles = osc_titles.to_vec();
        if !term.title().is_empty() && !titles.iter().any(|t| t == term.title()) {
            titles.push(term.title().to_string());
        }
        self.detect_matched(&term.format_plain_active_screen(), &titles)
    }
}
