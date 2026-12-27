use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use swarmoo_core::{AssetLayer, ImportedSkillReport, SkillScriptTrust, SwarmooPaths};
use walkdir::WalkDir;

use crate::asset::{
    derive_skill_slug, digest_hash_pairs, parse_skill_markdown, sha256_hex,
};
use crate::version::{
    asset_versions_dir, layer_root, save_skill_dir_version, unique_tmp_path,
};
use crate::CapabilityError;

pub const MAX_SKILL_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_SKILL_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

struct StagedFile {
    rel_path: String,
    bytes: Vec<u8>,
    sha256: String,
}

fn ensure_contained_path(candidate: &Path, src_canon: &Path) -> Result<PathBuf, CapabilityError> {
    let target = fs::canonicalize(candidate).map_err(|_| {
        CapabilityError::SymlinkEscape(format!(
            "unresolvable symlink or path: {}",
            candidate.display()
        ))
    })?;
    if !target.starts_with(src_canon) {
        return Err(CapabilityError::SymlinkEscape(format!(
            "path escapes source skill directory: {}",
            candidate.display()
        )));
    }
    Ok(target)
}

fn validate_rel_path(rel: &Path) -> Result<String, CapabilityError> {
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| CapabilityError::PathTraversal(rel.display().to_string()))?;
                if s.contains('\\') || s.contains('\0') {
                    return Err(CapabilityError::PathTraversal(rel.display().to_string()));
                }
                parts.push(s);
            }
            _ => return Err(CapabilityError::PathTraversal(rel.display().to_string())),
        }
    }
    if parts.is_empty() {
        return Err(CapabilityError::PathTraversal("empty relative path".into()));
    }
    Ok(parts.join("/"))
}

fn collect_validated_file(
    candidate: &Path,
    rel_path: String,
    src_canon: &Path,
    total_bytes: &mut u64,
) -> Result<StagedFile, CapabilityError> {
    let read_path = ensure_contained_path(candidate, src_canon)?;
    let meta = fs::metadata(&read_path)?;
    if !meta.is_file() {
        return Err(CapabilityError::InvalidArchive(format!(
            "expected regular file: {rel_path}"
        )));
    }
    if meta.len() > MAX_SKILL_FILE_BYTES {
        return Err(CapabilityError::SizeLimitExceeded(format!(
            "{rel_path} exceeds {MAX_SKILL_FILE_BYTES} bytes"
        )));
    }
    *total_bytes = total_bytes.saturating_add(meta.len());
    if *total_bytes > MAX_SKILL_TOTAL_BYTES {
        return Err(CapabilityError::SizeLimitExceeded(format!(
            "skill package exceeds {MAX_SKILL_TOTAL_BYTES} bytes"
        )));
    }
    let bytes = fs::read(&read_path)?;
    let sha256 = sha256_hex(&bytes);
    Ok(StagedFile {
        rel_path,
        bytes,
        sha256,
    })
}

pub fn import_skill_dir(
    paths: &SwarmooPaths,
    src_dir: &Path,
    target_layer: AssetLayer,
    project_repo: Option<&Path>,
) -> Result<ImportedSkillReport, CapabilityError> {
    if !src_dir.exists() {
        return Err(CapabilityError::InvalidSkillDir(format!(
            "directory does not exist: {}",
            src_dir.display()
        )));
    }
    if !src_dir.is_dir() {
        return Err(CapabilityError::InvalidSkillDir(format!(
            "path is not a directory: {}",
            src_dir.display()
        )));
    }
    let skill_md_path = src_dir.join("SKILL.md");
    if fs::symlink_metadata(&skill_md_path).is_ok() {
        return import_single_skill_dir(paths, src_dir, target_layer, project_repo);
    }

    // Parent skill-pack directory (e.g. `3rd/matt`): scan direct non-hidden child dirs with SKILL.md.
    let src_canon = fs::canonicalize(src_dir)?;
    let mut child_dirs = Vec::new();
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = ensure_contained_path(&path, &src_canon)?;
            if !target.is_dir() {
                continue;
            }
        } else if !meta.is_dir() {
            continue;
        }
        if fs::symlink_metadata(path.join("SKILL.md")).is_ok() {
            child_dirs.push(path);
        }
    }
    child_dirs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    if child_dirs.is_empty() {
        return Err(CapabilityError::InvalidSkillDir(format!(
            "no SKILL.md found in {} or its direct subdirectories",
            src_dir.display()
        )));
    }

    let mut imported_ids = Vec::with_capacity(child_dirs.len());
    let mut batch = Vec::with_capacity(child_dirs.len());
    let mut batch_script_hashes = Vec::new();
    let mut first_asset = None;
    let mut first_scripts_sha = None;
    for child in child_dirs {
        let report = import_single_skill_dir(paths, &child, target_layer, project_repo)?;
        if first_asset.is_none() {
            first_asset = Some(report.asset.clone());
            first_scripts_sha = report.scripts_tree_sha256.clone();
        }
        imported_ids.push(report.asset.id.clone());
        batch_script_hashes.extend(report.batch_script_hashes);
        batch.push(report.asset);
    }

    Ok(ImportedSkillReport {
        asset: first_asset.expect("child_dirs is non-empty"),
        scripts_tree_sha256: first_scripts_sha,
        imported_ids,
        batch,
        batch_script_hashes,
    })
}

fn import_single_skill_dir(
    paths: &SwarmooPaths,
    src_dir: &Path,
    target_layer: AssetLayer,
    project_repo: Option<&Path>,
) -> Result<ImportedSkillReport, CapabilityError> {
    let root = layer_root(paths, target_layer, project_repo)?;
    let src_canon = fs::canonicalize(src_dir)?;
    let mut total_bytes = 0u64;

    let skill_md_path = src_dir.join("SKILL.md");
    let skill_file =
        collect_validated_file(&skill_md_path, "SKILL.md".to_string(), &src_canon, &mut total_bytes)?;
    let raw_skill_md = String::from_utf8(skill_file.bytes.clone()).map_err(|err| {
        CapabilityError::InvalidFrontmatter(format!("SKILL.md is not valid UTF-8: {err}"))
    })?;

    // Parse & validate frontmatter before copying any files.
    let tentative = parse_skill_markdown(
        "pending",
        target_layer,
        1,
        &raw_skill_md,
        Vec::new(),
        Vec::new(),
        SkillScriptTrust::Untrusted,
    )?;
    let skill_id = derive_skill_slug(&tentative.frontmatter.name)?;

    let mut staged_files = vec![skill_file];
    let mut references = Vec::new();
    let mut scripts = Vec::new();
    let mut script_hashes = Vec::new();

    for subdir in ["references", "scripts"] {
        let sub_path = src_dir.join(subdir);
        let meta = match fs::symlink_metadata(&sub_path) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(CapabilityError::Io(err)),
        };
        if meta.file_type().is_symlink() {
            ensure_contained_path(&sub_path, &src_canon)?;
        }
        if !meta.is_dir() && !fs::metadata(&sub_path).map(|m| m.is_dir()).unwrap_or(false) {
            continue;
        }
        for entry in WalkDir::new(&sub_path).follow_links(false).sort_by_file_name() {
            let entry = entry.map_err(|e| CapabilityError::Io(io::Error::other(e.to_string())))?;
            if entry.path_is_symlink() {
                let target = ensure_contained_path(entry.path(), &src_canon)?;
                if target.is_dir() {
                    continue;
                }
            } else if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(src_dir)
                .map_err(|_| CapabilityError::PathTraversal(entry.path().display().to_string()))?;
            let rel_str = validate_rel_path(rel)?;
            let staged =
                collect_validated_file(entry.path(), rel_str.clone(), &src_canon, &mut total_bytes)?;
            if subdir == "references" {
                references.push(rel_str);
            } else {
                scripts.push(rel_str.clone());
                script_hashes.push((rel_str, staged.sha256.clone()));
            }
            staged_files.push(staged);
        }
    }

    references.sort();
    scripts.sort();
    script_hashes.sort_by(|a, b| a.0.cmp(&b.0));

    let mut all_hashes: Vec<(String, String)> = staged_files
        .iter()
        .map(|f| (f.rel_path.clone(), f.sha256.clone()))
        .collect();
    all_hashes.sort_by(|a, b| a.0.cmp(&b.0));

    let tree_sha256 = digest_hash_pairs(&all_hashes);
    let scripts_tree_sha256 = if script_hashes.is_empty() {
        None
    } else {
        Some(digest_hash_pairs(&script_hashes))
    };

    let vdir = asset_versions_dir(&root, swarmoo_core::CapabilityKind::Skill, &skill_id);
    fs::create_dir_all(&vdir)?;
    let staging_dir = unique_tmp_path(&vdir, "import");
    let write_result = (|| -> Result<swarmoo_core::CapabilityVersionRecord, CapabilityError> {
        fs::create_dir_all(&staging_dir)?;
        for file in &staged_files {
            let dest = staging_dir.join(&file.rel_path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dest, &file.bytes)?;
        }
        save_skill_dir_version(
            &root,
            target_layer,
            &skill_id,
            &staging_dir,
            &tree_sha256,
            Some("import_skill_dir"),
        )
    })();
    let _ = fs::remove_dir_all(&staging_dir);
    let version_rec = write_result?;

    let mut asset = parse_skill_markdown(
        &skill_id,
        target_layer,
        version_rec.version,
        &raw_skill_md,
        references,
        scripts,
        SkillScriptTrust::Untrusted,
    )?;
    asset.content_sha256 = tree_sha256;

    let imported_ids = vec![asset.id.clone()];
    let batch_script_hashes = scripts_tree_sha256
        .clone()
        .map(|sha| vec![(asset.id.clone(), sha)])
        .unwrap_or_default();
    let batch = vec![asset.clone()];
    Ok(ImportedSkillReport {
        asset,
        scripts_tree_sha256,
        imported_ids,
        batch,
        batch_script_hashes,
    })
}
