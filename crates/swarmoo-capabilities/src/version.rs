use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use swarmoo_core::{AssetLayer, CapabilityKind, CapabilityVersionRecord, SwarmooPaths, VersionPin};
use walkdir::WalkDir;

use crate::CapabilityError;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn unique_tmp_path(parent: &Path, prefix: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{prefix}.{}.{seq}.tmp", std::process::id()))
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("swarmoo");
    let tmp = unique_tmp_path(parent, name);
    if let Err(err) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), CapabilityError> {
    fs::create_dir_all(dst)?;
    for entry in WalkDir::new(src).follow_links(false).sort_by_file_name() {
        let entry = entry.map_err(|e| CapabilityError::Io(io::Error::other(e.to_string())))?;
        let rel = entry
            .path()
            .strip_prefix(src)
            .map_err(|_| CapabilityError::PathTraversal(entry.path().display().to_string()))?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub fn replace_dir_atomic(src_staging: &Path, dest: &Path) -> io::Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dir");
    if !dest.exists() {
        return fs::rename(src_staging, dest);
    }
    let backup = unique_tmp_path(parent, &format!("{name}-old"));
    fs::rename(dest, &backup)?;
    match fs::rename(src_staging, dest) {
        Ok(()) => {
            let _ = fs::remove_dir_all(&backup);
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&backup, dest);
            Err(err)
        }
    }
}

pub fn layer_root(
    paths: &SwarmooPaths,
    layer: AssetLayer,
    project_repo: Option<&Path>,
) -> Result<PathBuf, CapabilityError> {
    match layer {
        AssetLayer::Global => Ok(paths.home().to_path_buf()),
        AssetLayer::Project => Ok(project_repo
            .ok_or(CapabilityError::MissingProjectRepo)?
            .join(".swarmoo")),
        AssetLayer::Builtin => Err(CapabilityError::InvalidLayer(
            "builtin assets are immutable".into(),
        )),
    }
}

pub const fn kind_subdir(kind: CapabilityKind) -> &'static str {
    match kind {
        CapabilityKind::Prompt => "prompts",
        CapabilityKind::Skill => "skills",
        CapabilityKind::Scenario => "scenarios",
    }
}

pub fn live_asset_path(root: &Path, kind: CapabilityKind, id: &str) -> PathBuf {
    let dir = root.join(kind_subdir(kind));
    match kind {
        CapabilityKind::Prompt => dir.join(format!("{id}.md")),
        CapabilityKind::Skill => dir.join(id),
        CapabilityKind::Scenario => dir.join(format!("{id}.yaml")),
    }
}

pub fn asset_versions_dir(root: &Path, kind: CapabilityKind, id: &str) -> PathBuf {
    root.join(".versions").join(kind_subdir(kind)).join(id)
}

pub fn manifest_path(vdir: &Path) -> PathBuf {
    vdir.join("manifest.json")
}

pub fn snapshot_path(vdir: &Path, kind: CapabilityKind, version: u32) -> PathBuf {
    match kind {
        CapabilityKind::Prompt => vdir.join(format!("v{version}.md")),
        CapabilityKind::Skill => vdir.join(format!("v{version}")),
        CapabilityKind::Scenario => vdir.join(format!("v{version}.yaml")),
    }
}

pub fn read_manifest(
    root: &Path,
    kind: CapabilityKind,
    id: &str,
) -> Result<Vec<CapabilityVersionRecord>, CapabilityError> {
    let path = manifest_path(&asset_versions_dir(root, kind, id));
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(CapabilityError::Io(err)),
    };
    Ok(serde_json::from_str(&raw)?)
}

fn write_manifest(
    vdir: &Path,
    records: &[CapabilityVersionRecord],
) -> Result<(), CapabilityError> {
    let bytes = serde_json::to_vec_pretty(records)?;
    atomic_write_bytes(&manifest_path(vdir), &bytes)?;
    Ok(())
}

/// Persists a single-file asset (`Prompt` or `Scenario`): writes the append-only snapshot
/// atomically BEFORE updating `manifest.json` and the live file.
pub fn save_file_version(
    root: &Path,
    kind: CapabilityKind,
    layer: AssetLayer,
    id: &str,
    content_bytes: &[u8],
    content_sha256: &str,
    note: Option<&str>,
) -> Result<CapabilityVersionRecord, CapabilityError> {
    let vdir = asset_versions_dir(root, kind, id);
    let mut records = read_manifest(root, kind, id)?;
    if let Some(latest) = records.last()
        && latest.content_sha256 == content_sha256
    {
        let live = live_asset_path(root, kind, id);
        if !live.exists() {
            atomic_write_bytes(&live, content_bytes)?;
        }
        return Ok(latest.clone());
    }

    let next_version = records.last().map_or(1, |r| r.version + 1);
    let snap = snapshot_path(&vdir, kind, next_version);
    atomic_write_bytes(&snap, content_bytes)?;

    let record = CapabilityVersionRecord {
        kind,
        id: id.to_string(),
        layer,
        version: next_version,
        content_sha256: content_sha256.to_string(),
        created_at: Utc::now().timestamp_millis(),
        note: note.map(str::to_string),
    };
    records.push(record.clone());
    write_manifest(&vdir, &records)?;
    atomic_write_bytes(&live_asset_path(root, kind, id), content_bytes)?;
    Ok(record)
}

/// Persists a Skill directory package: writes the append-only snapshot dir BEFORE updating
/// `manifest.json` and atomically replacing the live `skills/<id>/` directory.
pub fn save_skill_dir_version(
    root: &Path,
    layer: AssetLayer,
    id: &str,
    staging_dir: &Path,
    tree_sha256: &str,
    note: Option<&str>,
) -> Result<CapabilityVersionRecord, CapabilityError> {
    let vdir = asset_versions_dir(root, CapabilityKind::Skill, id);
    fs::create_dir_all(&vdir)?;
    let mut records = read_manifest(root, CapabilityKind::Skill, id)?;
    let live = live_asset_path(root, CapabilityKind::Skill, id);

    if let Some(latest) = records.last()
        && latest.content_sha256 == tree_sha256
    {
        if !live.exists() {
            let live_tmp = unique_tmp_path(live.parent().unwrap_or(root), id);
            copy_dir_recursive(staging_dir, &live_tmp)?;
            replace_dir_atomic(&live_tmp, &live)?;
        }
        return Ok(latest.clone());
    }

    let next_version = records.last().map_or(1, |r| r.version + 1);
    let snap = snapshot_path(&vdir, CapabilityKind::Skill, next_version);
    let snap_tmp = unique_tmp_path(&vdir, &format!("v{next_version}"));
    copy_dir_recursive(staging_dir, &snap_tmp)?;
    if let Err(err) = fs::rename(&snap_tmp, &snap) {
        let _ = fs::remove_dir_all(&snap_tmp);
        return Err(CapabilityError::Io(err));
    }

    let record = CapabilityVersionRecord {
        kind: CapabilityKind::Skill,
        id: id.to_string(),
        layer,
        version: next_version,
        content_sha256: tree_sha256.to_string(),
        created_at: Utc::now().timestamp_millis(),
        note: note.map(str::to_string),
    };
    records.push(record.clone());
    write_manifest(&vdir, &records)?;

    let live_parent = live.parent().unwrap_or(root);
    fs::create_dir_all(live_parent)?;
    let live_tmp = unique_tmp_path(live_parent, id);
    copy_dir_recursive(&snap, &live_tmp)?;
    replace_dir_atomic(&live_tmp, &live)?;
    Ok(record)
}

/// Resolves `(version, path)` for a live or pinned version inside one filesystem layer.
/// Returns `Ok(None)` when the asset does not exist in this layer.
pub fn resolve_in_layer(
    root: &Path,
    kind: CapabilityKind,
    id: &str,
    pin: &VersionPin,
) -> Result<Option<(u32, PathBuf)>, CapabilityError> {
    let vdir = asset_versions_dir(root, kind, id);
    match pin {
        VersionPin::Pinned(ver) => {
            let snap = snapshot_path(&vdir, kind, *ver);
            if snap.exists() {
                Ok(Some((*ver, snap)))
            } else {
                Ok(None)
            }
        }
        VersionPin::Latest => {
            let live = live_asset_path(root, kind, id);
            if !live.exists() {
                return Ok(None);
            }
            let manifest = read_manifest(root, kind, id)?;
            if let Some(latest) = manifest.last() {
                let snap = snapshot_path(&vdir, kind, latest.version);
                if snap.exists() {
                    return Ok(Some((latest.version, snap)));
                }
                return Ok(Some((latest.version, live)));
            }
            Ok(Some((1, live)))
        }
    }
}
