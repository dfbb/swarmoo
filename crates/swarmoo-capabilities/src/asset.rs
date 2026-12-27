use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use swarmoo_core::{
    AssetLayer, PromptAsset, PromptFrontmatter, RatchetSpec, RiskLane, ScenarioAsset,
    SkillBindingEntry, SkillAsset, SkillFrontmatter, SkillScriptTrust, VersionPin,
};
use walkdir::WalkDir;

use crate::CapabilityError;

pub const MAX_ASSET_ID_LEN: usize = 64;
pub const MAX_SKILL_READ_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptTrustEntry {
    pub scripts_tree_sha256: String,
    pub trusted: bool,
}

pub type ScriptTrustMap = BTreeMap<(String, AssetLayer), ScriptTrustEntry>;

#[derive(Debug, Deserialize)]
struct ScenarioYaml {
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    default_lane: RiskLane,
    #[serde(default)]
    prompt_override: Option<String>,
    #[serde(default)]
    prompt_version: VersionPin,
    #[serde(default)]
    skills: Vec<SkillBindingEntry>,
    #[serde(default)]
    ratchets: Vec<RatchetSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RatchetsFile {
    Wrapped { ratchets: Vec<RatchetSpec> },
    List(Vec<RatchetSpec>),
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

pub fn validate_asset_id(id: &str) -> Result<String, CapabilityError> {
    if id.is_empty()
        || id.len() > MAX_ASSET_ID_LEN
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(CapabilityError::InvalidId(id.to_string()));
    }
    Ok(id.to_string())
}

pub fn validate_bundle_hash(hash: &str) -> Result<(), CapabilityError> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(CapabilityError::PathTraversal(format!(
            "invalid bundle hash: {hash}"
        )));
    }
    Ok(())
}

pub fn derive_skill_slug(name: &str) -> Result<String, CapabilityError> {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' {
            slug.push('_');
            prev_dash = false;
        } else if (ch == '-' || ch == '.' || ch.is_ascii_whitespace()) && !prev_dash && !slug.is_empty()
        {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches(['-', '_']);
    let capped: String = trimmed.chars().take(MAX_ASSET_ID_LEN).collect();
    let final_slug = capped.trim_matches(['-', '_']);
    validate_asset_id(final_slug)
}

pub fn validate_skill_subpath(subpath: &str) -> Result<String, CapabilityError> {
    if subpath.is_empty() || subpath.contains('\0') || subpath.contains('\\') {
        return Err(CapabilityError::PathTraversal(subpath.to_string()));
    }
    let path = Path::new(subpath);
    if path.is_absolute() {
        return Err(CapabilityError::PathTraversal(subpath.to_string()));
    }
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_str().ok_or_else(|| {
                CapabilityError::PathTraversal(subpath.to_string())
            })?),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) | Component::CurDir => {
                return Err(CapabilityError::PathTraversal(subpath.to_string()));
            }
        }
    }
    if parts.as_slice() == ["SKILL.md"] {
        return Ok("SKILL.md".to_string());
    }
    if parts.len() >= 2 && matches!(parts[0], "references" | "scripts") {
        return Ok(parts.join("/"));
    }
    Err(CapabilityError::PathTraversal(format!(
        "disallowed skill subpath: {subpath}"
    )))
}

pub fn split_frontmatter(raw: &str) -> Result<(&str, &str), CapabilityError> {
    let rest = raw
        .strip_prefix("---\r\n")
        .or_else(|| raw.strip_prefix("---\n"))
        .ok_or_else(|| {
            CapabilityError::InvalidFrontmatter("missing opening --- delimiter".into())
        })?;
    let (yaml_block, body) = if let Some(pos) = rest.find("\n---\r\n") {
        (&rest[..pos], &rest[pos + 6..])
    } else if let Some(pos) = rest.find("\n---\n") {
        (&rest[..pos], &rest[pos + 5..])
    } else if let Some(yaml) = rest.strip_suffix("\n---") {
        (yaml, "")
    } else {
        return Err(CapabilityError::InvalidFrontmatter(
            "missing closing --- delimiter".into(),
        ));
    };
    Ok((yaml_block, body.trim_start_matches(['\r', '\n'])))
}

pub fn parse_prompt_markdown(
    id: &str,
    layer: AssetLayer,
    version: u32,
    raw: &str,
) -> Result<PromptAsset, CapabilityError> {
    let canonical_id = validate_asset_id(id)?;
    let (yaml_block, body) = split_frontmatter(raw)?;
    let value: serde_yaml::Value = serde_yaml::from_str(yaml_block)?;
    if !value.is_mapping() {
        return Err(CapabilityError::InvalidFrontmatter(
            "prompt frontmatter must be a YAML mapping".into(),
        ));
    }
    let mut frontmatter: PromptFrontmatter = serde_yaml::from_value(value.clone())?;
    if frontmatter.id.as_deref().is_none_or(|s| s.trim().is_empty()) {
        frontmatter.id = value
            .get("role")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    Ok(PromptAsset {
        id: canonical_id,
        layer,
        version,
        content_sha256: sha256_hex(raw.as_bytes()),
        frontmatter,
        raw_markdown: raw.to_string(),
        stripped_body: body.to_string(),
    })
}

pub fn parse_skill_markdown(
    id: &str,
    layer: AssetLayer,
    version: u32,
    raw: &str,
    references: Vec<String>,
    scripts: Vec<String>,
    script_trust: SkillScriptTrust,
) -> Result<SkillAsset, CapabilityError> {
    let canonical_id = validate_asset_id(id)?;
    let (yaml_block, body) = split_frontmatter(raw)?;
    let value: serde_yaml::Value = serde_yaml::from_str(yaml_block)?;
    if !value.is_mapping() {
        return Err(CapabilityError::InvalidFrontmatter(
            "skill frontmatter must be a YAML mapping".into(),
        ));
    }
    let mut frontmatter: SkillFrontmatter = serde_yaml::from_value(value)?;
    frontmatter.name = frontmatter.name.trim().to_string();
    frontmatter.description = frontmatter.description.trim().to_string();
    if frontmatter.name.is_empty() {
        return Err(CapabilityError::InvalidFrontmatter(
            "skill frontmatter requires non-empty 'name'".into(),
        ));
    }
    if frontmatter.description.is_empty() {
        return Err(CapabilityError::InvalidFrontmatter(
            "skill frontmatter requires non-empty 'description'".into(),
        ));
    }
    Ok(SkillAsset {
        id: canonical_id,
        layer,
        version,
        content_sha256: sha256_hex(raw.as_bytes()),
        frontmatter,
        raw_markdown: raw.to_string(),
        stripped_body: body.to_string(),
        references,
        scripts,
        script_trust,
        hit_count: 0,
        last_used_at: None,
    })
}

pub fn parse_scenario_yaml(
    id: &str,
    layer: AssetLayer,
    version: u32,
    raw: &str,
) -> Result<ScenarioAsset, CapabilityError> {
    let canonical_id = validate_asset_id(id)?;
    let parsed: ScenarioYaml = serde_yaml::from_str(raw)?;
    let display_name = parsed.display_name.trim().to_string();
    if display_name.is_empty() {
        return Err(CapabilityError::InvalidScenario(format!(
            "scenario '{canonical_id}' requires non-empty display_name"
        )));
    }
    if let Some(prompt_id) = parsed.prompt_override.as_deref() {
        validate_asset_id(prompt_id)?;
    }
    for entry in &parsed.skills {
        validate_asset_id(&entry.skill_id)?;
    }
    for ratchet in &parsed.ratchets {
        if ratchet.id.trim().is_empty() || ratchet.command.trim().is_empty() {
            return Err(CapabilityError::InvalidScenario(format!(
                "scenario '{canonical_id}' contains invalid ratchet spec"
            )));
        }
    }
    Ok(ScenarioAsset {
        id: canonical_id,
        layer,
        version,
        content_sha256: sha256_hex(raw.as_bytes()),
        display_name,
        description: parsed.description.trim().to_string(),
        default_lane: parsed.default_lane,
        prompt_override: parsed.prompt_override,
        prompt_version: parsed.prompt_version,
        skills: parsed.skills,
        ratchets: parsed.ratchets,
    })
}

pub fn load_project_ratchets(project_repo: &Path) -> Result<Vec<RatchetSpec>, CapabilityError> {
    let swarmoo_dir = project_repo.join(".swarmoo");
    if let Ok(meta) = fs::symlink_metadata(&swarmoo_dir)
        && meta.file_type().is_symlink()
    {
        return Err(CapabilityError::InvalidScenario(
            ".swarmoo directory must not be a symlink".into(),
        ));
    }
    let path = swarmoo_dir.join("ratchets.yaml");
    if let Ok(meta) = fs::symlink_metadata(&path)
        && meta.file_type().is_symlink()
    {
        return Err(CapabilityError::InvalidScenario(
            ".swarmoo/ratchets.yaml must not be a symlink".into(),
        ));
    }
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(CapabilityError::Io(err)),
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: RatchetsFile = serde_yaml::from_str(&raw)?;
    let ratchets = match parsed {
        RatchetsFile::Wrapped { ratchets } => ratchets,
        RatchetsFile::List(ratchets) => ratchets,
    };
    for ratchet in &ratchets {
        if ratchet.id.trim().is_empty() || ratchet.command.trim().is_empty() {
            return Err(CapabilityError::InvalidScenario(
                "ratchets.yaml contains entry with empty id or command".into(),
            ));
        }
    }
    Ok(ratchets)
}

pub fn evaluate_script_trust(
    skill_id: &str,
    layer: AssetLayer,
    scripts_tree_sha256: Option<&str>,
    trust_map: &ScriptTrustMap,
) -> SkillScriptTrust {
    let Some(current_sha) = scripts_tree_sha256 else {
        return SkillScriptTrust::Untrusted;
    };
    match trust_map.get(&(skill_id.to_string(), layer)) {
        Some(entry) if entry.trusted && entry.scripts_tree_sha256 == current_sha => {
            SkillScriptTrust::Trusted
        }
        _ => SkillScriptTrust::Untrusted,
    }
}

pub struct SkillTreeDigest {
    pub tree_sha256: String,
    pub scripts_tree_sha256: Option<String>,
    pub references: Vec<String>,
    pub scripts: Vec<String>,
}

pub fn scan_skill_tree(skill_dir: &Path) -> Result<SkillTreeDigest, CapabilityError> {
    let mut all_hashes: Vec<(String, String)> = Vec::new();
    let mut script_hashes: Vec<(String, String)> = Vec::new();
    let mut references = Vec::new();
    let mut scripts = Vec::new();

    let skill_md = skill_dir.join("SKILL.md");
    let skill_bytes = fs::read(&skill_md)?;
    all_hashes.push(("SKILL.md".to_string(), sha256_hex(&skill_bytes)));

    for subdir in ["references", "scripts"] {
        let dir = skill_dir.join(subdir);
        if !dir.exists() {
            continue;
        }
        for entry in WalkDir::new(&dir).follow_links(false).sort_by_file_name() {
            let entry = entry.map_err(|e| {
                CapabilityError::Io(std::io::Error::other(e.to_string()))
            })?;
            if entry.path_is_symlink() {
                return Err(CapabilityError::SymlinkEscape(format!(
                    "unexpected symlink in skill package: {}",
                    entry.path().display()
                )));
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(skill_dir)
                .map_err(|_| CapabilityError::PathTraversal(entry.path().display().to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            let file_sha = sha256_hex(&fs::read(entry.path())?);
            if subdir == "references" {
                references.push(rel.clone());
            } else {
                scripts.push(rel.clone());
                script_hashes.push((rel.clone(), file_sha.clone()));
            }
            all_hashes.push((rel, file_sha));
        }
    }

    all_hashes.sort_by(|a, b| a.0.cmp(&b.0));
    script_hashes.sort_by(|a, b| a.0.cmp(&b.0));
    references.sort();
    scripts.sort();

    let tree_sha256 = digest_hash_pairs(&all_hashes);
    let scripts_tree_sha256 = if script_hashes.is_empty() {
        None
    } else {
        Some(digest_hash_pairs(&script_hashes))
    };

    Ok(SkillTreeDigest {
        tree_sha256,
        scripts_tree_sha256,
        references,
        scripts,
    })
}

pub fn digest_hash_pairs(pairs: &[(String, String)]) -> String {
    let mut hasher = Sha256::new();
    for (rel, sha) in pairs {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(sha.as_bytes());
        hasher.update(b"\n");
    }
    hex_encode(&hasher.finalize())
}

pub fn read_contained_skill_file(
    skill_dir: &Path,
    subpath: &str,
) -> Result<String, CapabilityError> {
    let canonical_root = fs::canonicalize(skill_dir)?;
    let candidate = skill_dir.join(subpath);
    let canonical_target = fs::canonicalize(&candidate).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CapabilityError::Io(err)
        } else {
            CapabilityError::PathTraversal(subpath.to_string())
        }
    })?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(CapabilityError::PathTraversal(format!(
            "skill file escapes package root: {subpath}"
        )));
    }
    let meta = fs::metadata(&canonical_target)?;
    if !meta.is_file() {
        return Err(CapabilityError::PathTraversal(format!(
            "skill subpath is not a regular file: {subpath}"
        )));
    }
    if meta.len() > MAX_SKILL_READ_BYTES {
        return Err(CapabilityError::SizeLimitExceeded(format!(
            "{subpath} exceeds {MAX_SKILL_READ_BYTES} bytes"
        )));
    }
    Ok(fs::read_to_string(&canonical_target)?)
}
