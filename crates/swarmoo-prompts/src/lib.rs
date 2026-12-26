pub mod template;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use swarmoo_core::{PromptRecord, SwarmooPaths};
pub use template::{
    ImportedProjectTemplate, ProjectExportSource, ProjectTemplate, TemplateBotConfig,
    TemplateBotExport, WorkspaceTemplate, export_project_template, import_project_template,
};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const OVERRIDES_MANIFEST: &str = "overrides.json";

pub const BUILTIN_ROLES: [&str; 6] = [
    "admin",
    "planner",
    "worker",
    "reviewer",
    "sleepytoken_picker",
    "memory_compactor",
];

const EMBEDDED_ADMIN: &str = include_str!("../../../assets/prompts/admin.md");
const EMBEDDED_PLANNER: &str = include_str!("../../../assets/prompts/planner.md");
const EMBEDDED_WORKER: &str = include_str!("../../../assets/prompts/worker.md");
const EMBEDDED_REVIEWER: &str = include_str!("../../../assets/prompts/reviewer.md");
const EMBEDDED_SLEEPYTOKEN_PICKER: &str =
    include_str!("../../../assets/prompts/sleepytoken_picker.md");
const EMBEDDED_MEMORY_COMPACTOR: &str =
    include_str!("../../../assets/prompts/memory_compactor.md");

#[derive(Debug, Error)]
pub enum PromptError {
    #[error("unknown prompt role: {0}")]
    UnknownRole(String),
    #[error("invalid prompt role: {0}")]
    InvalidRole(String),
    #[error("invalid YAML frontmatter: {0}")]
    InvalidFrontmatter(String),
    #[error("backup not found: {0}")]
    BackupNotFound(String),
    #[error("invalid archive: {0}")]
    InvalidArchive(String),
    #[error("template sanitization failed: {0:?}")]
    SanitizationFailed(Vec<String>),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn normalize_role(role: &str) -> Result<&'static str, PromptError> {
    let trimmed = role.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(PromptError::InvalidRole(role.to_string()));
    }
    let slug = trimmed.to_ascii_lowercase().replace([' ', '-'], "_");
    BUILTIN_ROLES
        .iter()
        .copied()
        .find(|&candidate| candidate == slug)
        .ok_or_else(|| PromptError::UnknownRole(role.to_string()))
}

pub fn builtin_prompt(role: &str) -> Result<&'static str, PromptError> {
    match normalize_role(role)? {
        "admin" => Ok(EMBEDDED_ADMIN),
        "planner" => Ok(EMBEDDED_PLANNER),
        "worker" => Ok(EMBEDDED_WORKER),
        "reviewer" => Ok(EMBEDDED_REVIEWER),
        "sleepytoken_picker" => Ok(EMBEDDED_SLEEPYTOKEN_PICKER),
        "memory_compactor" => Ok(EMBEDDED_MEMORY_COMPACTOR),
        other => Err(PromptError::UnknownRole(other.to_string())),
    }
}

pub fn parse_frontmatter(raw: &str) -> Result<(serde_json::Value, &str), PromptError> {
    let rest = raw
        .strip_prefix("---\r\n")
        .or_else(|| raw.strip_prefix("---\n"))
        .ok_or_else(|| PromptError::InvalidFrontmatter("missing opening --- delimiter".into()))?;
    let (yaml_block, body) = split_closing_frontmatter(rest)?;
    let value: serde_json::Value = serde_yaml::from_str(yaml_block)?;
    if !value.is_object() {
        return Err(PromptError::InvalidFrontmatter(
            "frontmatter must be a YAML mapping".into(),
        ));
    }
    Ok((value, body))
}

fn split_closing_frontmatter(rest: &str) -> Result<(&str, &str), PromptError> {
    if let Some(pos) = rest.find("\n---\r\n") {
        return Ok((&rest[..pos], &rest[pos + 6..]));
    }
    if let Some(pos) = rest.find("\n---\n") {
        return Ok((&rest[..pos], &rest[pos + 5..]));
    }
    if let Some(yaml) = rest.strip_suffix("\n---") {
        return Ok((yaml, ""));
    }
    Err(PromptError::InvalidFrontmatter(
        "missing closing --- delimiter".into(),
    ))
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("swarmoo")
    );
    let tmp = path.with_file_name(tmp_name);
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PromptRegistry {
    paths: SwarmooPaths,
}

impl PromptRegistry {
    pub fn new(paths: SwarmooPaths) -> Self {
        Self { paths }
    }

    pub fn paths(&self) -> &SwarmooPaths {
        &self.paths
    }

    fn override_path(&self, role: &str) -> PathBuf {
        self.paths.prompts_dir().join(format!("{role}.md"))
    }

    pub fn list(&self) -> Result<Vec<PromptRecord>, PromptError> {
        BUILTIN_ROLES.iter().map(|role| self.get(role)).collect()
    }

    pub fn get(&self, role: &str) -> Result<PromptRecord, PromptError> {
        let canonical = normalize_role(role)?;
        let path = self.override_path(canonical);
        let (content, is_override) = match fs::read_to_string(&path) {
            Ok(raw) => (raw, true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                (builtin_prompt(canonical)?.to_string(), false)
            }
            Err(err) => return Err(PromptError::Io(err)),
        };
        let (frontmatter, _) = parse_frontmatter(&content)?;
        Ok(PromptRecord {
            role: canonical.to_string(),
            content,
            is_override,
            frontmatter,
        })
    }

    pub fn save_override(&self, role: &str, content: &str) -> Result<PromptRecord, PromptError> {
        let canonical = normalize_role(role)?;
        let (frontmatter, _) = parse_frontmatter(content)?;
        atomic_write_bytes(&self.override_path(canonical), content.as_bytes())?;
        Ok(PromptRecord {
            role: canonical.to_string(),
            content: content.to_string(),
            is_override: true,
            frontmatter,
        })
    }

    pub fn reset(&self, role: &str) -> Result<PromptRecord, PromptError> {
        let canonical = normalize_role(role)?;
        let path = self.override_path(canonical);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(PromptError::Io(err)),
        }
        let content = builtin_prompt(canonical)?.to_string();
        let (frontmatter, _) = parse_frontmatter(&content)?;
        Ok(PromptRecord {
            role: canonical.to_string(),
            content,
            is_override: false,
            frontmatter,
        })
    }

    pub fn export_zip(&self, dest: &Path) -> Result<PathBuf, PromptError> {
        let records = self.list()?;
        let entries: Vec<(String, Vec<u8>)> = records
            .into_iter()
            .map(|rec| (format!("{}.md", rec.role), rec.content.into_bytes()))
            .collect();
        write_zip_atomic(dest, &entries)?;
        Ok(dest.to_path_buf())
    }

    pub fn list_backups(&self) -> Result<Vec<String>, PromptError> {
        let dir = self.paths.backups_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(PromptError::Io(err)),
        };
        let mut names = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with("prompts-")
                && s.ends_with(".zip")
            {
                names.push(s.to_string());
            }
        }
        names.sort_by(|a, b| b.cmp(a));
        Ok(names)
    }

    pub fn import_zip(&self, src: &Path) -> Result<PathBuf, PromptError> {
        // Validate the entire incoming archive before creating a snapshot or touching prompts/.
        let (incoming, _) = read_prompt_zip(src)?;
        if incoming.is_empty() {
            return Err(PromptError::InvalidArchive(
                "prompts archive contains no role .md files".into(),
            ));
        }

        let backup_path = self.snapshot_current_prompts()?;
        fs::create_dir_all(self.paths.prompts_dir())?;
        for (role, content) in incoming {
            atomic_write_bytes(&self.override_path(&role), content.as_bytes())?;
        }
        Ok(backup_path)
    }

    pub fn rollback(&self, backup_name: &str) -> Result<Vec<PromptRecord>, PromptError> {
        validate_safe_filename(backup_name)?;
        let backup_path = self.paths.backups_dir().join(backup_name);
        if !backup_path.is_file() {
            return Err(PromptError::BackupNotFound(backup_name.to_string()));
        }
        let (prompts, manifest_overrides) = read_prompt_zip(&backup_path)?;
        fs::create_dir_all(self.paths.prompts_dir())?;

        let target_overrides: BTreeMap<String, String> = match manifest_overrides {
            Some(roles) => roles
                .into_iter()
                .filter_map(|role| prompts.get(&role).map(|body| (role, body.clone())))
                .collect(),
            None => prompts,
        };

        for role in BUILTIN_ROLES {
            let path = self.override_path(role);
            if let Some(content) = target_overrides.get(role) {
                atomic_write_bytes(&path, content.as_bytes())?;
            } else {
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(PromptError::Io(err)),
                }
            }
        }
        self.list()
    }

    fn snapshot_current_prompts(&self) -> Result<PathBuf, PromptError> {
        let records = self.list()?;
        let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(records.len() + 1);
        let mut override_roles = Vec::new();
        for rec in records {
            if rec.is_override {
                override_roles.push(rec.role.clone());
            }
            entries.push((format!("{}.md", rec.role), rec.content.into_bytes()));
        }
        let manifest_bytes = serde_json::to_vec(&override_roles)?;
        entries.push((OVERRIDES_MANIFEST.to_string(), manifest_bytes));

        let backups_dir = self.paths.backups_dir();
        fs::create_dir_all(&backups_dir)?;
        let stamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
        let mut candidate = backups_dir.join(format!("prompts-{stamp}.zip"));
        let mut suffix = 1u32;
        while candidate.exists() {
            candidate = backups_dir.join(format!("prompts-{stamp}-{suffix}.zip"));
            suffix += 1;
        }
        write_zip_atomic(&candidate, &entries)?;
        Ok(candidate)
    }
}

pub(crate) fn validate_safe_filename(name: &str) -> Result<(), PromptError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || Path::new(name).components().count() != 1
    {
        return Err(PromptError::InvalidArchive(format!(
            "unsafe filename: {name}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_zip_entry_path(name: &str) -> Result<(), PromptError> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(PromptError::InvalidArchive(format!(
            "unsafe zip entry path: {name}"
        )));
    }
    Ok(())
}

pub(crate) fn write_zip_atomic(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), PromptError> {
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".{}.tmp",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive.zip")
    );
    let tmp_path = dest.with_file_name(tmp_name);
    let result = (|| -> Result<(), PromptError> {
        let file = File::create(&tmp_path)?;
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            validate_zip_entry_path(name)?;
            writer.start_file(name, opts)?;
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

fn read_prompt_zip(
    src: &Path,
) -> Result<(BTreeMap<String, String>, Option<Vec<String>>), PromptError> {
    let file = File::open(src)?;
    let mut archive = ZipArchive::new(file)?;
    let mut prompts = BTreeMap::new();
    let mut overrides_manifest: Option<Vec<String>> = None;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        let name = entry.name()?.into_owned();
        validate_zip_entry_path(&name)?;
        if entry.is_dir() {
            continue;
        }
        if name == OVERRIDES_MANIFEST {
            let mut raw = String::new();
            entry.read_to_string(&mut raw)?;
            let roles: Vec<String> = serde_json::from_str(&raw)?;
            let normalized: Vec<String> = roles
                .into_iter()
                .map(|r| normalize_role(&r).map(str::to_string))
                .collect::<Result<_, _>>()?;
            overrides_manifest = Some(normalized);
            continue;
        }
        let stem = name
            .strip_suffix(".md")
            .ok_or_else(|| PromptError::InvalidArchive(format!("unexpected entry: {name}")))?;
        let role = normalize_role(stem)?;
        let mut content = String::new();
        entry.read_to_string(&mut content)?;
        parse_frontmatter(&content)?;
        prompts.insert(role.to_string(), content);
    }

    Ok((prompts, overrides_manifest))
}
