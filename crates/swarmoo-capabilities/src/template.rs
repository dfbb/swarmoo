use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use swarmoo_core::{
    AssetLayer, BotRole, EngineKind, JrpgTheme, ModelSlot, ModelTieringConfig, ProjectSpec,
    SafetyMode, redact_secrets,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::asset::{parse_prompt_markdown, validate_asset_id};
use crate::version::unique_tmp_path;
use crate::CapabilityError;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceTemplate {
    pub env_files: Vec<String>,
    pub readonly_mounts: Vec<String>,
    pub cache_links: Vec<String>,
    pub write_allowlist: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateBotConfig {
    pub role: BotRole,
    pub engine: EngineKind,
    pub model_slot: ModelSlot,
    #[serde(default)]
    pub safety_mode: Option<SafetyMode>,
    #[serde(default)]
    pub mcp_enabled: bool,
    #[serde(default)]
    pub bare_profile: bool,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub avatar_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateBotExport {
    pub role: BotRole,
    pub engine: EngineKind,
    pub model_slot: ModelSlot,
    #[serde(default)]
    pub safety_mode: Option<SafetyMode>,
    /// Intentionally stripped during export so local account IDs never leave the host.
    #[serde(default)]
    pub account_profile: Option<String>,
    #[serde(default)]
    pub mcp_enabled: bool,
    #[serde(default)]
    pub bare_profile: bool,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub avatar_id: Option<String>,
}

impl From<TemplateBotExport> for TemplateBotConfig {
    fn from(bot: TemplateBotExport) -> Self {
        Self {
            role: bot.role,
            engine: bot.engine,
            model_slot: bot.model_slot,
            safety_mode: bot.safety_mode,
            mcp_enabled: bot.mcp_enabled,
            bare_profile: bot.bare_profile,
            nickname: bot.nickname,
            avatar_id: bot.avatar_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectTemplate {
    #[serde(default = "default_template_version")]
    pub version: u32,
    pub name: String,
    pub safety_mode: SafetyMode,
    pub jrpg_theme: JrpgTheme,
    #[serde(default)]
    pub model_tiering: ModelTieringConfig,
    #[serde(default)]
    pub bots: Vec<TemplateBotConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_prompts: BTreeMap<String, String>,
    #[serde(default)]
    pub blackboard_keys: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub workspace: WorkspaceTemplate,
}

fn default_template_version() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectExportSource {
    pub name: String,
    pub safety_mode: SafetyMode,
    pub jrpg_theme: JrpgTheme,
    #[serde(default)]
    pub model_tiering: ModelTieringConfig,
    #[serde(default)]
    pub bots: Vec<TemplateBotExport>,
    #[serde(default)]
    pub custom_prompts: BTreeMap<String, String>,
    #[serde(default)]
    pub blackboard_keys: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub workspace: WorkspaceTemplate,
    #[serde(default)]
    pub extra_files: BTreeMap<String, String>,
}

/// Imported project template whose `custom_prompts` are scoped strictly to the Project layer
/// (never written into global `~/.swarmoo/prompts/`).
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedProjectTemplate {
    pub project: ProjectSpec,
    pub template: ProjectTemplate,
    pub bots: Vec<TemplateBotConfig>,
    pub custom_prompts: BTreeMap<String, String>,
    pub blackboard_keys: BTreeMap<String, serde_json::Value>,
    pub workspace: WorkspaceTemplate,
}

const FORBIDDEN_KEYS: &[&str] = &[
    "chat_history",
    "chat_messages",
    "transcript",
    "transcripts",
    "account_profile",
    "account_id",
    "claude_config_dir",
    "codex_home",
    "user_email",
    "email",
];

fn abs_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:/Users/|/home/|/root/|/private/|[A-Za-z]:\\|[A-Za-z]:/|\\\\[A-Za-z0-9._-]+\\)")
            .expect("valid abs path regex")
    })
}

fn pem_key_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").expect("valid pem regex")
    })
}

fn validate_zip_entry_path(name: &str) -> Result<(), CapabilityError> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(CapabilityError::InvalidArchive(format!(
            "unsafe zip entry path: {name}"
        )));
    }
    Ok(())
}

fn write_zip_atomic(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), CapabilityError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive.zip");
    let tmp_path = unique_tmp_path(parent, name);
    let result = (|| -> Result<(), CapabilityError> {
        let file = File::create(&tmp_path)?;
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (entry_name, bytes) in entries {
            validate_zip_entry_path(entry_name)?;
            writer.start_file(entry_name, opts)?;
            writer.write_all(bytes)?;
        }
        writer.finish()?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, dest)?;
    Ok(())
}

fn validate_forbidden_filename(name: &str, findings: &mut Vec<String>) {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(name)
        .to_ascii_lowercase();
    if base == ".env" || base.starts_with(".env.") {
        findings.push(format!("forbidden .env file: {name}"));
    }
    if base.contains("chat_transcript")
        || base.contains("chat_history")
        || base.contains("chat_messages")
        || base.contains("transcript")
    {
        findings.push(format!("forbidden chat transcript file: {name}"));
    }
}

fn validate_text(label: &str, text: &str, findings: &mut Vec<String>) {
    if abs_path_regex().is_match(text) {
        findings.push(format!("absolute host path detected in {label}"));
    }
    if pem_key_regex().is_match(text) {
        findings.push(format!("private key block detected in {label}"));
    }
    if redact_secrets(text) != text {
        findings.push(format!("secret or account identifier detected in {label}"));
    }
}

fn validate_json_keys(label: &str, value: &serde_json::Value, findings: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_KEYS.contains(&lower.as_str()) {
                    findings.push(format!("forbidden key '{k}' in {label}"));
                }
                validate_json_keys(label, v, findings);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                validate_json_keys(label, item, findings);
            }
        }
        _ => {}
    }
}

pub fn export_project_template(
    source: &ProjectExportSource,
    dest: &Path,
) -> Result<PathBuf, CapabilityError> {
    let mut findings = Vec::new();
    let mut normalized_prompts = BTreeMap::new();
    for (prompt_id, content) in &source.custom_prompts {
        let canonical = validate_asset_id(prompt_id)?;
        parse_prompt_markdown(&canonical, AssetLayer::Project, 1, content)?;
        normalized_prompts.insert(canonical, content.clone());
    }

    let bots: Vec<TemplateBotConfig> = source
        .bots
        .iter()
        .cloned()
        .map(TemplateBotConfig::from)
        .collect();

    let template = ProjectTemplate {
        version: default_template_version(),
        name: source.name.clone(),
        safety_mode: source.safety_mode,
        jrpg_theme: source.jrpg_theme,
        model_tiering: source.model_tiering.clone(),
        bots,
        custom_prompts: BTreeMap::new(),
        blackboard_keys: source.blackboard_keys.clone(),
        workspace: source.workspace.clone(),
    };

    let template_yaml = serde_yaml::to_string(&template)?;
    let workspace_yaml = serde_yaml::to_string(&template.workspace)?;
    validate_text("template.yaml", &template_yaml, &mut findings);
    validate_text("workspace.yaml", &workspace_yaml, &mut findings);

    let bb_json = serde_json::to_value(&template.blackboard_keys)?;
    validate_json_keys("blackboard_keys", &bb_json, &mut findings);

    let mut entries = vec![
        ("template.yaml".to_string(), template_yaml.into_bytes()),
        ("workspace.yaml".to_string(), workspace_yaml.into_bytes()),
    ];

    for (prompt_id, content) in &normalized_prompts {
        let entry_name = format!("prompts/{prompt_id}.md");
        validate_text(&entry_name, content, &mut findings);
        entries.push((entry_name, content.clone().into_bytes()));
    }

    for (name, content) in &source.extra_files {
        validate_zip_entry_path(name)?;
        validate_forbidden_filename(name, &mut findings);
        validate_text(name, content, &mut findings);
        entries.push((name.clone(), content.clone().into_bytes()));
    }

    if !findings.is_empty() {
        return Err(CapabilityError::SanitizationFailed(findings));
    }

    write_zip_atomic(dest, &entries)?;
    Ok(dest.to_path_buf())
}

pub fn import_project_template(
    src: &Path,
    repo_path: &Path,
) -> Result<ImportedProjectTemplate, CapabilityError> {
    let file = File::open(src)?;
    let mut archive = ZipArchive::new(file)?;
    let mut findings = Vec::new();
    let mut template_yaml: Option<String> = None;
    let mut workspace_yaml: Option<String> = None;
    let mut prompts = BTreeMap::new();

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        let name = entry.name()?.into_owned();
        validate_zip_entry_path(&name)?;
        if entry.is_dir() {
            continue;
        }
        validate_forbidden_filename(&name, &mut findings);
        let mut content = String::new();
        entry.read_to_string(&mut content)?;
        validate_text(&name, &content, &mut findings);

        if name == "template.yaml" {
            template_yaml = Some(content);
        } else if name == "workspace.yaml" {
            workspace_yaml = Some(content);
        } else if let Some(rest) = name.strip_prefix("prompts/")
            && let Some(stem) = rest.strip_suffix(".md")
        {
            let prompt_id = validate_asset_id(stem)?;
            parse_prompt_markdown(&prompt_id, AssetLayer::Project, 1, &content)?;
            prompts.insert(prompt_id, content);
        }
    }

    if !findings.is_empty() {
        return Err(CapabilityError::SanitizationFailed(findings));
    }

    let raw_template = template_yaml
        .ok_or_else(|| CapabilityError::InvalidArchive("missing template.yaml".into()))?;
    let mut template: ProjectTemplate = serde_yaml::from_str(&raw_template)?;

    if let Some(raw_workspace) = workspace_yaml {
        template.workspace = serde_yaml::from_str(&raw_workspace)?;
    }
    for (prompt_id, content) in std::mem::take(&mut template.custom_prompts) {
        let canonical = validate_asset_id(&prompt_id)?;
        parse_prompt_markdown(&canonical, AssetLayer::Project, 1, &content)?;
        prompts.entry(canonical).or_insert(content);
    }

    let bb_json = serde_json::to_value(&template.blackboard_keys)?;
    validate_json_keys("blackboard_keys", &bb_json, &mut findings);
    if !findings.is_empty() {
        return Err(CapabilityError::SanitizationFailed(findings));
    }

    let source_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string);
    let config_json = serde_json::json!({
        "model_tiering": template.model_tiering,
        "workspace": template.workspace,
        "blackboard_keys": template.blackboard_keys,
    });
    let project = ProjectSpec {
        id: None,
        name: template.name.clone(),
        primary_repo_path: repo_path.to_path_buf(),
        readonly_repos: Vec::new(),
        safety_mode: template.safety_mode,
        jrpg_theme: template.jrpg_theme,
        template_source: source_name,
        config_json: Some(config_json),
        spawn_admin: false,
    };

    Ok(ImportedProjectTemplate {
        project,
        bots: template.bots.clone(),
        custom_prompts: prompts.clone(),
        blackboard_keys: template.blackboard_keys.clone(),
        workspace: template.workspace.clone(),
        template: ProjectTemplate {
            custom_prompts: prompts,
            ..template
        },
    })
}
