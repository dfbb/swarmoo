use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use swarmoo_core::{
    AssetLayer, BindingScope, BotRole, CapabilityBinding, SkillScriptTrust, SkillTelemetryRecord,
};

use crate::codec::{enum_to_str, str_to_enum};
use crate::error::{Result, StoreError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillScriptTrustRecord {
    pub skill_id: String,
    pub layer: AssetLayer,
    pub scripts_tree_sha256: String,
    pub trusted: bool,
    pub updated_by: String,
    pub updated_at: i64,
}

fn split_binding_scope(scope: &BindingScope) -> Result<(&'static str, String)> {
    match scope {
        BindingScope::Global => Ok(("global", String::new())),
        BindingScope::Project(id) => Ok(("project", id.clone())),
        BindingScope::Role(role) => Ok(("role", enum_to_str(role)?)),
        BindingScope::Bot(id) => Ok(("bot", id.clone())),
        BindingScope::Task(id) => Ok(("task", id.clone())),
    }
}

fn join_binding_scope(kind: &str, scope_id: &str) -> Result<BindingScope> {
    match kind {
        "global" => Ok(BindingScope::Global),
        "project" => Ok(BindingScope::Project(scope_id.to_owned())),
        "role" => {
            let role: BotRole = str_to_enum(scope_id)?;
            Ok(BindingScope::Role(role))
        }
        "bot" => Ok(BindingScope::Bot(scope_id.to_owned())),
        "task" => Ok(BindingScope::Task(scope_id.to_owned())),
        other => Err(StoreError::Serde(serde::de::Error::custom(format!(
            "unknown binding scope_kind: {other}"
        )))),
    }
}

pub(crate) fn upsert_binding(
    tx: &Transaction<'_>,
    binding: &CapabilityBinding,
) -> Result<CapabilityBinding> {
    let project_id = match &binding.scope {
        BindingScope::Global => "",
        _ => binding.project_id.as_str(),
    };
    let (scope_kind, scope_id) = split_binding_scope(&binding.scope)?;
    tx.execute(
        "INSERT INTO capability_bindings (
            id, project_id, scope_kind, scope_id,
            prompt_override, prompt_version_json, scenarios_json, skill_ops_json, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT(project_id, scope_kind, scope_id) DO UPDATE SET
            prompt_override = excluded.prompt_override,
            prompt_version_json = excluded.prompt_version_json,
            scenarios_json = excluded.scenarios_json,
            skill_ops_json = excluded.skill_ops_json,
            updated_at = excluded.updated_at",
        params![
            binding.id,
            project_id,
            scope_kind,
            scope_id,
            binding.prompt_override,
            serde_json::to_string(&binding.prompt_version)?,
            serde_json::to_string(&binding.scenarios)?,
            serde_json::to_string(&binding.skill_ops)?,
            binding.updated_at,
        ],
    )?;
    tx.query_row(
        "SELECT id, project_id, scope_kind, scope_id,
                prompt_override, prompt_version_json, scenarios_json, skill_ops_json, updated_at
         FROM capability_bindings
         WHERE project_id = ?1 AND scope_kind = ?2 AND scope_id = ?3",
        params![project_id, scope_kind, scope_id],
        row_to_binding,
    )?
}

pub(crate) fn delete_binding(tx: &Transaction<'_>, binding_id: &str) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM capability_bindings WHERE id = ?1",
        params![binding_id],
    )?)
}

pub(crate) fn list_bindings(
    conn: &rusqlite::Connection,
    project_id: Option<&str>,
) -> Result<Vec<CapabilityBinding>> {
    let mut out = Vec::new();
    if let Some(pid) = project_id {
        let mut stmt = conn.prepare_cached(
            "SELECT id, project_id, scope_kind, scope_id,
                    prompt_override, prompt_version_json, scenarios_json, skill_ops_json, updated_at
             FROM capability_bindings
             WHERE project_id = '' OR project_id = ?1
             ORDER BY project_id ASC, scope_kind ASC, scope_id ASC",
        )?;
        for row in stmt.query_map(params![pid], row_to_binding)? {
            out.push(row??);
        }
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT id, project_id, scope_kind, scope_id,
                    prompt_override, prompt_version_json, scenarios_json, skill_ops_json, updated_at
             FROM capability_bindings
             ORDER BY project_id ASC, scope_kind ASC, scope_id ASC",
        )?;
        for row in stmt.query_map([], row_to_binding)? {
            out.push(row??);
        }
    }
    Ok(out)
}

fn row_to_binding(r: &Row<'_>) -> rusqlite::Result<Result<CapabilityBinding>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let scope_kind: String = r.get(2)?;
    let scope_id: String = r.get(3)?;
    let prompt_override: Option<String> = r.get(4)?;
    let prompt_version_json: String = r.get(5)?;
    let scenarios_json: String = r.get(6)?;
    let skill_ops_json: String = r.get(7)?;
    let updated_at: i64 = r.get(8)?;
    Ok((|| {
        Ok(CapabilityBinding {
            id,
            project_id,
            scope: join_binding_scope(&scope_kind, &scope_id)?,
            prompt_override,
            prompt_version: serde_json::from_str(&prompt_version_json)?,
            scenarios: serde_json::from_str(&scenarios_json)?,
            skill_ops: serde_json::from_str(&skill_ops_json)?,
            updated_at,
        })
    })())
}

pub(crate) fn set_script_trust(
    tx: &Transaction<'_>,
    skill_id: &str,
    layer: AssetLayer,
    scripts_tree_sha256: &str,
    trusted: bool,
    updated_by: &str,
    updated_at: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO skill_script_trust (
            skill_id, layer, scripts_tree_sha256, trusted, updated_by, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(skill_id, layer) DO UPDATE SET
            scripts_tree_sha256 = excluded.scripts_tree_sha256,
            trusted = excluded.trusted,
            updated_by = excluded.updated_by,
            updated_at = excluded.updated_at",
        params![
            skill_id,
            enum_to_str(&layer)?,
            scripts_tree_sha256,
            i64::from(trusted),
            updated_by,
            updated_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_script_trust(
    conn: &rusqlite::Connection,
    skill_id: &str,
    layer: AssetLayer,
) -> Result<Option<SkillScriptTrustRecord>> {
    conn.query_row(
        "SELECT skill_id, layer, scripts_tree_sha256, trusted, updated_by, updated_at
         FROM skill_script_trust WHERE skill_id = ?1 AND layer = ?2",
        params![skill_id, enum_to_str(&layer)?],
        row_to_trust,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_script_trust(conn: &rusqlite::Connection) -> Result<Vec<SkillScriptTrustRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT skill_id, layer, scripts_tree_sha256, trusted, updated_by, updated_at
         FROM skill_script_trust ORDER BY skill_id ASC, layer ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([], row_to_trust)? {
        out.push(row??);
    }
    Ok(out)
}

pub(crate) fn effective_script_trust(
    conn: &rusqlite::Connection,
    skill_id: &str,
    layer: AssetLayer,
    current_scripts_tree_sha256: &str,
) -> Result<SkillScriptTrust> {
    let Some(rec) = get_script_trust(conn, skill_id, layer)? else {
        return Ok(SkillScriptTrust::Untrusted);
    };
    if rec.trusted && rec.scripts_tree_sha256 == current_scripts_tree_sha256 {
        Ok(SkillScriptTrust::Trusted)
    } else {
        Ok(SkillScriptTrust::Untrusted)
    }
}

fn row_to_trust(r: &Row<'_>) -> rusqlite::Result<Result<SkillScriptTrustRecord>> {
    let skill_id: String = r.get(0)?;
    let layer_raw: String = r.get(1)?;
    let scripts_tree_sha256: String = r.get(2)?;
    let trusted: i64 = r.get(3)?;
    let updated_by: String = r.get(4)?;
    let updated_at: i64 = r.get(5)?;
    Ok((|| {
        Ok(SkillScriptTrustRecord {
            skill_id,
            layer: str_to_enum(&layer_raw)?,
            scripts_tree_sha256,
            trusted: trusted != 0,
            updated_by,
            updated_at,
        })
    })())
}

pub(crate) fn record_skill_hit(
    tx: &Transaction<'_>,
    skill_id: &str,
    caller_id: Option<&str>,
    used_at: i64,
) -> Result<SkillTelemetryRecord> {
    tx.execute(
        "INSERT INTO skill_telemetry (skill_id, hit_count, last_used_at, last_caller_id)
         VALUES (?1, 1, ?2, ?3)
         ON CONFLICT(skill_id) DO UPDATE SET
            hit_count = skill_telemetry.hit_count + 1,
            last_used_at = excluded.last_used_at,
            last_caller_id = excluded.last_caller_id",
        params![skill_id, used_at, caller_id],
    )?;
    tx.query_row(
        "SELECT skill_id, hit_count, last_used_at, last_caller_id
         FROM skill_telemetry WHERE skill_id = ?1",
        params![skill_id],
        row_to_telemetry,
    )
    .map_err(StoreError::from)
}

pub(crate) fn get_skill_telemetry(
    conn: &rusqlite::Connection,
    skill_id: &str,
) -> Result<Option<SkillTelemetryRecord>> {
    conn.query_row(
        "SELECT skill_id, hit_count, last_used_at, last_caller_id
         FROM skill_telemetry WHERE skill_id = ?1",
        params![skill_id],
        row_to_telemetry,
    )
    .optional()
    .map_err(StoreError::from)
}

pub(crate) fn list_skill_telemetry(
    conn: &rusqlite::Connection,
    skill_id: Option<&str>,
    caller_id: Option<&str>,
) -> Result<Vec<SkillTelemetryRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT skill_id, hit_count, last_used_at, last_caller_id
         FROM skill_telemetry
         WHERE (?1 IS NULL OR skill_id = ?1)
           AND (?2 IS NULL OR last_caller_id = ?2)
         ORDER BY hit_count DESC, skill_id ASC",
    )?;
    let rows = stmt.query_map(params![skill_id, caller_id], row_to_telemetry)?;
    rows.map(|r| r.map_err(StoreError::from)).collect()
}

fn row_to_telemetry(r: &Row<'_>) -> rusqlite::Result<SkillTelemetryRecord> {
    let hit_count: i64 = r.get(1)?;
    Ok(SkillTelemetryRecord {
        skill_id: r.get(0)?,
        hit_count: hit_count.max(0) as u64,
        last_used_at: r.get(2)?,
        last_caller_id: r.get(3)?,
    })
}
