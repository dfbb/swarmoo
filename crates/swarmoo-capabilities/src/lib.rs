pub mod asset;
pub mod builtins;
pub mod import;
pub mod merge;
pub mod template;
pub mod version;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use swarmoo_core::{
    AssetLayer, CapabilityAsset, CapabilityKind, CapabilitySummary, CapabilityVersionRecord,
    ImportedSkillReport, ResolvedCapabilityBundle, SkillScriptTrust, SwarmooPaths, VersionPin,
};
use thiserror::Error;

pub use crate::asset::{
    MAX_ASSET_ID_LEN, MAX_SKILL_READ_BYTES, ScriptTrustEntry, ScriptTrustMap,
    derive_skill_slug, evaluate_script_trust, hex_encode, load_project_ratchets,
    parse_prompt_markdown, parse_scenario_yaml, parse_skill_markdown, scan_skill_tree,
    sha256_hex, split_frontmatter, validate_asset_id, validate_bundle_hash,
    validate_skill_subpath,
};
pub use crate::builtins::{
    BUILTIN_PROMPT_IDS, BUILTIN_SCENARIO_IDS, BUILTIN_SKILL_IDS, builtin_prompt_markdown,
    builtin_scenario_yaml, builtin_skill_markdown,
};
pub use crate::import::{MAX_SKILL_FILE_BYTES, MAX_SKILL_TOTAL_BYTES};
pub use crate::merge::ResolveBundleRequest;
pub use crate::template::{
    ImportedProjectTemplate, ProjectExportSource, ProjectTemplate, TemplateBotConfig,
    TemplateBotExport, WorkspaceTemplate, export_project_template, import_project_template,
};

#[derive(Debug, Error)]
pub enum CapabilityError {
    #[error("invalid asset id: {0}")]
    InvalidId(String),
    #[error("invalid asset layer: {0}")]
    InvalidLayer(String),
    #[error("capability asset not found: {kind:?} {id} ({version:?})")]
    NotFound {
        kind: CapabilityKind,
        id: String,
        version: VersionPin,
    },
    #[error("invalid YAML frontmatter: {0}")]
    InvalidFrontmatter(String),
    #[error("invalid scenario definition: {0}")]
    InvalidScenario(String),
    #[error("path traversal rejected: {0}")]
    PathTraversal(String),
    #[error("symlink escape rejected: {0}")]
    SymlinkEscape(String),
    #[error("size limit exceeded: {0}")]
    SizeLimitExceeded(String),
    #[error("project repository path is required for project layer operations")]
    MissingProjectRepo,
    #[error("invalid skill directory: {0}")]
    InvalidSkillDir(String),
    #[error("invalid archive: {0}")]
    InvalidArchive(String),
    #[error("template sanitization failed: {0:?}")]
    SanitizationFailed(Vec<String>),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFileContent {
    pub skill_id: String,
    pub version: u32,
    pub subpath: String,
    pub content: String,
    pub references: Vec<String>,
    pub scripts: Vec<String>,
}

/// Pure synchronous filesystem capability library (`Project > Global > Builtin`).
/// Has zero `swarmoo-store` dependency; callers supply bindings and script-trust state.
#[derive(Debug, Clone)]
pub struct CapabilityLibrary {
    paths: SwarmooPaths,
}

impl CapabilityLibrary {
    pub fn new(paths: SwarmooPaths) -> Self {
        Self { paths }
    }

    pub fn paths(&self) -> &SwarmooPaths {
        &self.paths
    }

    /// Lists capabilities with fast in-memory filtering by kind, origin layer, and query tokens.
    /// When `layer_filter` is `None`, applies `Project > Global > Builtin` shadowing.
    pub fn list_assets(
        &self,
        kind_filter: Option<CapabilityKind>,
        layer_filter: Option<AssetLayer>,
        project_repo: Option<&Path>,
        query: Option<&str>,
    ) -> Result<Vec<CapabilitySummary>, CapabilityError> {
        let kinds: &[CapabilityKind] = match kind_filter {
            Some(CapabilityKind::Prompt) => &[CapabilityKind::Prompt],
            Some(CapabilityKind::Skill) => &[CapabilityKind::Skill],
            Some(CapabilityKind::Scenario) => &[CapabilityKind::Scenario],
            None => &[
                CapabilityKind::Prompt,
                CapabilityKind::Skill,
                CapabilityKind::Scenario,
            ],
        };
        let tokens = tokenize_query(query);
        let mut results = Vec::new();

        for &kind in kinds {
            let mut seen_ids = BTreeSet::new();
            let layers: &[AssetLayer] = match layer_filter {
                Some(AssetLayer::Project) => &[AssetLayer::Project],
                Some(AssetLayer::Global) => &[AssetLayer::Global],
                Some(AssetLayer::Builtin) => &[AssetLayer::Builtin],
                None => &[AssetLayer::Project, AssetLayer::Global, AssetLayer::Builtin],
            };
            for &layer in layers {
                if layer == AssetLayer::Project && project_repo.is_none() {
                    continue;
                }
                for id in self.list_layer_ids(kind, layer, project_repo)? {
                    if !seen_ids.insert(id.clone()) {
                        continue;
                    }
                    let Some(asset) = self.load_from_layer(
                        kind,
                        &id,
                        layer,
                        project_repo,
                        &VersionPin::Latest,
                    )?
                    else {
                        continue;
                    };
                    if matches_query(&asset, &tokens) {
                        results.push(summarize_asset(&asset));
                    }
                }
            }
        }

        results.sort_by(|a, b| (kind_rank(a.kind), &a.id).cmp(&(kind_rank(b.kind), &b.id)));
        Ok(results)
    }

    pub fn get_asset(
        &self,
        kind: CapabilityKind,
        id: &str,
        project_repo: Option<&Path>,
        version: VersionPin,
    ) -> Result<CapabilityAsset, CapabilityError> {
        let canonical_id = validate_asset_id(id)?;
        let layers: &[AssetLayer] = if project_repo.is_some() {
            &[AssetLayer::Project, AssetLayer::Global, AssetLayer::Builtin]
        } else {
            &[AssetLayer::Global, AssetLayer::Builtin]
        };
        for &layer in layers {
            if let Some(asset) =
                self.load_from_layer(kind, &canonical_id, layer, project_repo, &version)?
            {
                return Ok(asset);
            }
        }
        Err(CapabilityError::NotFound {
            kind,
            id: canonical_id,
            version,
        })
    }

    pub fn save_asset(
        &self,
        kind: CapabilityKind,
        id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
        content: &str,
        note: Option<&str>,
    ) -> Result<CapabilityAsset, CapabilityError> {
        let canonical_id = validate_asset_id(id)?;
        let root = version::layer_root(&self.paths, layer, project_repo)?;
        match kind {
            CapabilityKind::Prompt => {
                let mut asset = parse_prompt_markdown(&canonical_id, layer, 1, content)?;
                let rec = version::save_file_version(
                    &root,
                    kind,
                    layer,
                    &canonical_id,
                    content.as_bytes(),
                    &asset.content_sha256,
                    note,
                )?;
                asset.version = rec.version;
                Ok(CapabilityAsset::Prompt(asset))
            }
            CapabilityKind::Scenario => {
                let mut asset = parse_scenario_yaml(&canonical_id, layer, 1, content)?;
                let rec = version::save_file_version(
                    &root,
                    kind,
                    layer,
                    &canonical_id,
                    content.as_bytes(),
                    &asset.content_sha256,
                    note,
                )?;
                asset.version = rec.version;
                Ok(CapabilityAsset::Scenario(asset))
            }
            CapabilityKind::Skill => {
                let mut asset = parse_skill_markdown(
                    &canonical_id,
                    layer,
                    1,
                    content,
                    Vec::new(),
                    Vec::new(),
                    SkillScriptTrust::Untrusted,
                )?;
                let vdir = version::asset_versions_dir(&root, kind, &canonical_id);
                fs::create_dir_all(&vdir)?;
                let staging = version::unique_tmp_path(&vdir, "save");
                let result = (|| -> Result<(swarmoo_core::CapabilityVersionRecord, asset::SkillTreeDigest), CapabilityError> {
                    fs::create_dir_all(&staging)?;
                    let live = version::live_asset_path(&root, kind, &canonical_id);
                    for sub in ["references", "scripts"] {
                        let existing_sub = live.join(sub);
                        if existing_sub.is_dir() {
                            version::copy_dir_recursive(&existing_sub, &staging.join(sub))?;
                        }
                    }
                    fs::write(staging.join("SKILL.md"), content.as_bytes())?;
                    let digest = scan_skill_tree(&staging)?;
                    let rec = version::save_skill_dir_version(
                        &root,
                        layer,
                        &canonical_id,
                        &staging,
                        &digest.tree_sha256,
                        note,
                    )?;
                    Ok((rec, digest))
                })();
                let _ = fs::remove_dir_all(&staging);
                let (rec, digest) = result?;
                asset.version = rec.version;
                asset.content_sha256 = digest.tree_sha256;
                asset.references = digest.references;
                asset.scripts = digest.scripts;
                Ok(CapabilityAsset::Skill(asset))
            }
        }
    }

    pub fn delete_override(
        &self,
        kind: CapabilityKind,
        id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
    ) -> Result<bool, CapabilityError> {
        let canonical_id = validate_asset_id(id)?;
        let root = version::layer_root(&self.paths, layer, project_repo)?;
        let live = version::live_asset_path(&root, kind, &canonical_id);
        if !live.exists() {
            return Ok(false);
        }
        if kind == CapabilityKind::Skill {
            fs::remove_dir_all(&live)?;
        } else {
            fs::remove_file(&live)?;
        }
        Ok(true)
    }

    pub fn list_versions(
        &self,
        kind: CapabilityKind,
        id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
    ) -> Result<Vec<CapabilityVersionRecord>, CapabilityError> {
        let canonical_id = validate_asset_id(id)?;
        if layer == AssetLayer::Builtin {
            let Some(raw) = builtins::builtin_raw(kind, &canonical_id) else {
                return Ok(Vec::new());
            };
            return Ok(vec![CapabilityVersionRecord {
                kind,
                id: canonical_id,
                layer: AssetLayer::Builtin,
                version: 1,
                content_sha256: sha256_hex(raw.as_bytes()),
                created_at: 0,
                note: Some("builtin".into()),
            }]);
        }
        let root = version::layer_root(&self.paths, layer, project_repo)?;
        version::read_manifest(&root, kind, &canonical_id)
    }

    /// Append-only rollback: loads snapshot `@v<target_version>`, restores it as the live asset,
    /// and appends a new snapshot `@v(N+1)` with `note = "rollback_from_v<target_version>"`.
    pub fn rollback_asset(
        &self,
        kind: CapabilityKind,
        id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
        target_version: u32,
    ) -> Result<CapabilityAsset, CapabilityError> {
        let canonical_id = validate_asset_id(id)?;
        let root = version::layer_root(&self.paths, layer, project_repo)?;
        let vdir = version::asset_versions_dir(&root, kind, &canonical_id);
        let snap = version::snapshot_path(&vdir, kind, target_version);
        if !snap.exists() {
            return Err(CapabilityError::NotFound {
                kind,
                id: canonical_id,
                version: VersionPin::Pinned(target_version),
            });
        }
        let note = format!("rollback_from_v{target_version}");
        match kind {
            CapabilityKind::Prompt | CapabilityKind::Scenario => {
                let raw = fs::read_to_string(&snap)?;
                self.save_asset(kind, &canonical_id, layer, project_repo, &raw, Some(&note))
            }
            CapabilityKind::Skill => {
                let staging = version::unique_tmp_path(&vdir, "rollback");
                let result = (|| -> Result<CapabilityAsset, CapabilityError> {
                    version::copy_dir_recursive(&snap, &staging)?;
                    let raw = fs::read_to_string(staging.join("SKILL.md"))?;
                    let digest = scan_skill_tree(&staging)?;
                    let mut asset = parse_skill_markdown(
                        &canonical_id,
                        layer,
                        1,
                        &raw,
                        digest.references,
                        digest.scripts,
                        SkillScriptTrust::Untrusted,
                    )?;
                    let rec = version::save_skill_dir_version(
                        &root,
                        layer,
                        &canonical_id,
                        &staging,
                        &digest.tree_sha256,
                        Some(&note),
                    )?;
                    asset.version = rec.version;
                    asset.content_sha256 = digest.tree_sha256;
                    Ok(CapabilityAsset::Skill(asset))
                })();
                let _ = fs::remove_dir_all(&staging);
                result
            }
        }
    }

    pub fn import_skill_dir(
        &self,
        src_dir: &Path,
        target_layer: AssetLayer,
        project_repo: Option<&Path>,
    ) -> Result<ImportedSkillReport, CapabilityError> {
        import::import_skill_dir(&self.paths, src_dir, target_layer, project_repo)
    }

    pub fn resolve_bundle(
        &self,
        req: &ResolveBundleRequest<'_>,
    ) -> Result<ResolvedCapabilityBundle, CapabilityError> {
        merge::resolve_bundle(self, req)
    }

    pub fn load_bundle(&self, bundle_hash: &str) -> Result<ResolvedCapabilityBundle, CapabilityError> {
        validate_bundle_hash(bundle_hash)?;
        let path = self.paths.bundles_dir().join(format!("{bundle_hash}.json"));
        let raw = fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn read_skill_file(
        &self,
        skill_id: &str,
        subpath: Option<&str>,
        project_repo: Option<&Path>,
        bundle_hash: Option<&str>,
    ) -> Result<SkillFileContent, CapabilityError> {
        if skill_id.contains('/') || skill_id.contains('\\') || skill_id.contains("..") {
            return Err(CapabilityError::PathTraversal(skill_id.to_string()));
        }
        let canonical_id = validate_asset_id(skill_id)?;
        let clean_subpath = validate_skill_subpath(subpath.unwrap_or("SKILL.md"))?;

        if let Some(hash) = bundle_hash {
            let bundle = self.load_bundle(hash)?;
            let entry = bundle
                .always_skills
                .iter()
                .chain(&bundle.on_demand_skills)
                .find(|s| s.id == canonical_id)
                .ok_or_else(|| CapabilityError::NotFound {
                    kind: CapabilityKind::Skill,
                    id: canonical_id.clone(),
                    version: VersionPin::Latest,
                })?;
            return self.read_skill_from_location(
                &canonical_id,
                entry.layer,
                entry.version,
                entry.root_dir.as_deref(),
                &clean_subpath,
            );
        }

        let layers: &[AssetLayer] = if project_repo.is_some() {
            &[AssetLayer::Project, AssetLayer::Global, AssetLayer::Builtin]
        } else {
            &[AssetLayer::Global, AssetLayer::Builtin]
        };
        for &layer in layers {
            if layer == AssetLayer::Builtin {
                if builtins::builtin_skill_markdown(&canonical_id).is_some() {
                    return self.read_skill_from_location(
                        &canonical_id,
                        AssetLayer::Builtin,
                        1,
                        None,
                        &clean_subpath,
                    );
                }
                continue;
            }
            let root = version::layer_root(&self.paths, layer, project_repo)?;
            if let Some((ver, path)) =
                version::resolve_in_layer(&root, CapabilityKind::Skill, &canonical_id, &VersionPin::Latest)?
            {
                return self.read_skill_from_location(
                    &canonical_id,
                    layer,
                    ver,
                    Some(&path),
                    &clean_subpath,
                );
            }
        }
        Err(CapabilityError::NotFound {
            kind: CapabilityKind::Skill,
            id: canonical_id,
            version: VersionPin::Latest,
        })
    }

    pub fn skill_scripts_sha256(
        &self,
        skill_id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
        version: &VersionPin,
    ) -> Result<Option<String>, CapabilityError> {
        let canonical_id = validate_asset_id(skill_id)?;
        if layer == AssetLayer::Builtin {
            return Ok(None);
        }
        let root = version::layer_root(&self.paths, layer, project_repo)?;
        let Some((_, path)) =
            version::resolve_in_layer(&root, CapabilityKind::Skill, &canonical_id, version)?
        else {
            return Ok(None);
        };
        Ok(scan_skill_tree(&path)?.scripts_tree_sha256)
    }

    /// Evaluates script trust against caller-supplied `SwarmooStore` trust digests.
    pub fn resolve_skill_trust(
        &self,
        skill_id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
        trust_map: &ScriptTrustMap,
    ) -> Result<SkillScriptTrust, CapabilityError> {
        let sha = self.skill_scripts_sha256(skill_id, layer, project_repo, &VersionPin::Latest)?;
        Ok(evaluate_script_trust(skill_id, layer, sha.as_deref(), trust_map))
    }

    fn read_skill_from_location(
        &self,
        skill_id: &str,
        layer: AssetLayer,
        version: u32,
        root_dir: Option<&Path>,
        subpath: &str,
    ) -> Result<SkillFileContent, CapabilityError> {
        if layer == AssetLayer::Builtin {
            if subpath != "SKILL.md" {
                return Err(CapabilityError::NotFound {
                    kind: CapabilityKind::Skill,
                    id: format!("{skill_id}/{subpath}"),
                    version: VersionPin::Pinned(version),
                });
            }
            let raw = builtins::builtin_skill_markdown(skill_id).ok_or_else(|| {
                CapabilityError::NotFound {
                    kind: CapabilityKind::Skill,
                    id: skill_id.to_string(),
                    version: VersionPin::Pinned(version),
                }
            })?;
            return Ok(SkillFileContent {
                skill_id: skill_id.to_string(),
                version,
                subpath: subpath.to_string(),
                content: raw.to_string(),
                references: Vec::new(),
                scripts: Vec::new(),
            });
        }
        let dir = root_dir.ok_or_else(|| CapabilityError::NotFound {
            kind: CapabilityKind::Skill,
            id: skill_id.to_string(),
            version: VersionPin::Pinned(version),
        })?;
        let content = asset::read_contained_skill_file(dir, subpath)?;
        let digest = scan_skill_tree(dir)?;
        Ok(SkillFileContent {
            skill_id: skill_id.to_string(),
            version,
            subpath: subpath.to_string(),
            content,
            references: digest.references,
            scripts: digest.scripts,
        })
    }

    fn list_layer_ids(
        &self,
        kind: CapabilityKind,
        layer: AssetLayer,
        project_repo: Option<&Path>,
    ) -> Result<Vec<String>, CapabilityError> {
        if layer == AssetLayer::Builtin {
            return Ok(builtins::builtin_ids(kind)
                .iter()
                .map(|s| (*s).to_string())
                .collect());
        }
        let root = version::layer_root(&self.paths, layer, project_repo)?;
        let dir = root.join(version::kind_subdir(kind));
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(CapabilityError::Io(err)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let maybe_id = match kind {
                CapabilityKind::Prompt => name.strip_suffix(".md"),
                CapabilityKind::Scenario => name.strip_suffix(".yaml"),
                CapabilityKind::Skill => entry.path().is_dir().then_some(name),
            };
            if let Some(id) = maybe_id
                && validate_asset_id(id).is_ok()
            {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    fn load_from_layer(
        &self,
        kind: CapabilityKind,
        id: &str,
        layer: AssetLayer,
        project_repo: Option<&Path>,
        pin: &VersionPin,
    ) -> Result<Option<CapabilityAsset>, CapabilityError> {
        if layer == AssetLayer::Builtin {
            if matches!(pin, VersionPin::Pinned(v) if *v != 1) {
                return Ok(None);
            }
            let Some(raw) = builtins::builtin_raw(kind, id) else {
                return Ok(None);
            };
            return Ok(Some(match kind {
                CapabilityKind::Prompt => {
                    CapabilityAsset::Prompt(parse_prompt_markdown(id, layer, 1, raw)?)
                }
                CapabilityKind::Skill => CapabilityAsset::Skill(parse_skill_markdown(
                    id,
                    layer,
                    1,
                    raw,
                    Vec::new(),
                    Vec::new(),
                    SkillScriptTrust::Untrusted,
                )?),
                CapabilityKind::Scenario => {
                    CapabilityAsset::Scenario(parse_scenario_yaml(id, layer, 1, raw)?)
                }
            }));
        }

        let root = version::layer_root(&self.paths, layer, project_repo)?;
        let Some((ver, path)) = version::resolve_in_layer(&root, kind, id, pin)? else {
            return Ok(None);
        };
        match kind {
            CapabilityKind::Prompt => {
                let raw = fs::read_to_string(&path)?;
                Ok(Some(CapabilityAsset::Prompt(parse_prompt_markdown(
                    id, layer, ver, &raw,
                )?)))
            }
            CapabilityKind::Scenario => {
                let raw = fs::read_to_string(&path)?;
                Ok(Some(CapabilityAsset::Scenario(parse_scenario_yaml(
                    id, layer, ver, &raw,
                )?)))
            }
            CapabilityKind::Skill => {
                let raw = fs::read_to_string(path.join("SKILL.md"))?;
                let digest = scan_skill_tree(&path)?;
                let mut asset = parse_skill_markdown(
                    id,
                    layer,
                    ver,
                    &raw,
                    digest.references,
                    digest.scripts,
                    SkillScriptTrust::Untrusted,
                )?;
                asset.content_sha256 = digest.tree_sha256;
                Ok(Some(CapabilityAsset::Skill(asset)))
            }
        }
    }
}

fn kind_rank(kind: CapabilityKind) -> u8 {
    match kind {
        CapabilityKind::Prompt => 0,
        CapabilityKind::Skill => 1,
        CapabilityKind::Scenario => 2,
    }
}

fn tokenize_query(query: Option<&str>) -> Vec<String> {
    query
        .unwrap_or("")
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

fn matches_query(asset: &CapabilityAsset, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let haystack = match asset {
        CapabilityAsset::Prompt(p) => format!(
            "{} {} {} {}",
            p.id,
            p.frontmatter.display_name.as_deref().unwrap_or(""),
            p.frontmatter.summary.as_deref().unwrap_or(""),
            p.stripped_body
        ),
        CapabilityAsset::Skill(s) => format!(
            "{} {} {} {}",
            s.id, s.frontmatter.name, s.frontmatter.description, s.stripped_body
        ),
        CapabilityAsset::Scenario(sc) => {
            let skill_ids: Vec<&str> = sc.skills.iter().map(|e| e.skill_id.as_str()).collect();
            format!(
                "{} {} {} {}",
                sc.id,
                sc.display_name,
                sc.description,
                skill_ids.join(" ")
            )
        }
    }
    .to_ascii_lowercase();
    tokens.iter().all(|t| haystack.contains(t))
}

fn summarize_asset(asset: &CapabilityAsset) -> CapabilitySummary {
    match asset {
        CapabilityAsset::Prompt(p) => CapabilitySummary {
            kind: CapabilityKind::Prompt,
            id: p.id.clone(),
            layer: p.layer,
            version: p.version,
            display_name: p
                .frontmatter
                .display_name
                .clone()
                .unwrap_or_else(|| p.id.clone()),
            description: p.frontmatter.summary.clone().unwrap_or_default(),
            default_mode: None,
            default_lane: None,
            script_trust: None,
            has_scripts: false,
            hit_count: 0,
            last_used_at: None,
        },
        CapabilityAsset::Skill(s) => CapabilitySummary {
            kind: CapabilityKind::Skill,
            id: s.id.clone(),
            layer: s.layer,
            version: s.version,
            display_name: s.frontmatter.name.clone(),
            description: s.frontmatter.description.clone(),
            default_mode: Some(s.frontmatter.default_mode),
            default_lane: None,
            script_trust: Some(s.script_trust),
            has_scripts: !s.scripts.is_empty(),
            hit_count: s.hit_count,
            last_used_at: s.last_used_at,
        },
        CapabilityAsset::Scenario(sc) => CapabilitySummary {
            kind: CapabilityKind::Scenario,
            id: sc.id.clone(),
            layer: sc.layer,
            version: sc.version,
            display_name: sc.display_name.clone(),
            description: sc.description.clone(),
            default_mode: None,
            default_lane: Some(sc.default_lane),
            script_trust: None,
            has_scripts: false,
            hit_count: 0,
            last_used_at: None,
        },
    }
}

/// Convenience helper for callers holding a `BTreeMap<(String, AssetLayer), ScriptTrustEntry>`
/// who want to apply trust metadata onto a `CapabilitySummary` slice.
pub fn overlay_skill_trust(
    summaries: &mut [CapabilitySummary],
    lib: &CapabilityLibrary,
    project_repo: Option<&Path>,
    trust_map: &ScriptTrustMap,
) -> Result<(), CapabilityError> {
    let mut cache: BTreeMap<(String, AssetLayer), SkillScriptTrust> = BTreeMap::new();
    for summary in summaries {
        if summary.kind != CapabilityKind::Skill || !summary.has_scripts {
            continue;
        }
        let key = (summary.id.clone(), summary.layer);
        let trust = if let Some(&cached) = cache.get(&key) {
            cached
        } else {
            let computed =
                lib.resolve_skill_trust(&summary.id, summary.layer, project_repo, trust_map)?;
            cache.insert(key, computed);
            computed
        };
        summary.script_trust = Some(trust);
    }
    Ok(())
}
