use std::collections::BTreeMap;
use std::fmt;

use swarmoo_core::ScopeLeaseRecord;
use uuid::Uuid;

pub const DEFAULT_SCOPE: &str = "repo-root";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseConflict {
    pub requested_task_id: String,
    pub requested_scope: String,
    pub holder_task_id: String,
    pub holder_scope: String,
    pub holder_run_id: String,
    pub reason: String,
}

impl fmt::Display for LeaseConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lease conflict for task '{}' (scope '{}') with holder task '{}' (run '{}', scope '{}'): {}",
            self.requested_task_id,
            self.requested_scope,
            self.holder_task_id,
            self.holder_run_id,
            self.holder_scope,
            self.reason
        )
    }
}

impl std::error::Error for LeaseConflict {}

#[derive(Debug, Clone, Default)]
pub struct ScopeLeaseTable {
    leases: BTreeMap<String, ScopeLeaseRecord>,
}

impl ScopeLeaseTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hydrate(&mut self, records: Vec<ScopeLeaseRecord>) {
        self.leases.clear();
        for record in records {
            self.leases.insert(record.task_id.clone(), record);
        }
    }

    pub fn try_acquire(
        &mut self,
        project_id: &str,
        task_id: &str,
        holder_run_id: &str,
        scope: &str,
        write_allowlist: &[String],
        now_ts: i64,
    ) -> Result<ScopeLeaseRecord, LeaseConflict> {
        let normalized_scope = normalize_scope(scope);
        let normalized_allowlist: Vec<String> = write_allowlist
            .iter()
            .map(|p| normalize_rel_path(p))
            .filter(|p| !p.is_empty())
            .collect();

        for existing in self.leases.values() {
            if existing.task_id == task_id {
                continue;
            }
            if let Some(reason) =
                conflict_reason(project_id, &normalized_scope, &normalized_allowlist, existing)
            {
                return Err(LeaseConflict {
                    requested_task_id: task_id.to_string(),
                    requested_scope: normalized_scope,
                    holder_task_id: existing.task_id.clone(),
                    holder_scope: existing.scope.clone(),
                    holder_run_id: existing.holder_run_id.clone(),
                    reason,
                });
            }
        }

        let lease_id = self
            .leases
            .get(task_id)
            .map(|l| l.lease_id.clone())
            .unwrap_or_else(|| format!("lease-{}", Uuid::new_v4()));
        let record = ScopeLeaseRecord {
            lease_id,
            project_id: project_id.to_string(),
            task_id: task_id.to_string(),
            holder_run_id: holder_run_id.to_string(),
            scope: normalized_scope,
            write_allowlist: normalized_allowlist,
            acquired_at: now_ts,
        };
        self.leases.insert(task_id.to_string(), record.clone());
        Ok(record)
    }

    pub fn release_for_task(&mut self, task_id: &str) -> Option<ScopeLeaseRecord> {
        self.leases.remove(task_id)
    }

    pub fn get_for_task(&self, task_id: &str) -> Option<&ScopeLeaseRecord> {
        self.leases.get(task_id)
    }

    pub fn list_for_project(&self, project_id: &str) -> Vec<ScopeLeaseRecord> {
        self.leases
            .values()
            .filter(|l| l.project_id == project_id)
            .cloned()
            .collect()
    }

    pub fn list_all(&self) -> Vec<ScopeLeaseRecord> {
        self.leases.values().cloned().collect()
    }
}

pub(crate) fn normalize_scope(scope: &str) -> String {
    let trimmed = scope.trim();
    if trimmed.is_empty() {
        DEFAULT_SCOPE.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let stripped = replaced.trim_start_matches("./").trim_end_matches('/');
    stripped.to_string()
}

fn static_prefix(pattern: &str) -> &str {
    let mut end = pattern.len();
    for (idx, seg) in pattern.split('/').enumerate() {
        if seg.contains(['*', '?', '[', '{']) {
            if idx == 0 {
                return "";
            }
            let prefix_len = pattern
                .split('/')
                .take(idx)
                .map(|s| s.len() + 1)
                .sum::<usize>()
                .saturating_sub(1);
            end = prefix_len;
            break;
        }
    }
    pattern[..end].trim_end_matches('/')
}

fn prefixes_overlap(a: &str, b: &str) -> bool {
    a.is_empty()
        || b.is_empty()
        || a == b
        || a.starts_with(&format!("{b}/"))
        || b.starts_with(&format!("{a}/"))
}

fn conflict_reason(
    project_id: &str,
    scope: &str,
    allowlist: &[String],
    existing: &ScopeLeaseRecord,
) -> Option<String> {
    if existing.project_id != project_id {
        return None;
    }
    if existing.scope == scope {
        return Some(format!("exact_scope_overlap:{scope}"));
    }
    if allowlist.is_empty() || existing.write_allowlist.is_empty() {
        return Some("unconstrained_write_allowlist".to_string());
    }
    for pat_a in allowlist {
        let prefix_a = static_prefix(pat_a);
        for raw_b in &existing.write_allowlist {
            let pat_b = normalize_rel_path(raw_b);
            let prefix_b = static_prefix(&pat_b);
            if prefixes_overlap(prefix_a, prefix_b)
                || glob_match(pat_a, prefix_b)
                || glob_match(&pat_b, prefix_a)
            {
                return Some(format!("path_overlap:{pat_a}<->{pat_b}"));
            }
        }
    }
    None
}

/// Deterministic zero-dependency glob matcher supporting `*` (single segment),
/// `**` (zero or more segments, including `**/` matching empty prefix), and `?`.
pub(crate) fn glob_match(pattern: &str, path: &str) -> bool {
    let p: Vec<char> = normalize_rel_path(pattern).chars().collect();
    let s: Vec<char> = normalize_rel_path(path).chars().collect();
    let plen = p.len();
    let slen = s.len();

    let mut dp = vec![vec![false; slen + 1]; plen + 1];
    dp[plen][slen] = true;

    for pi in (0..plen).rev() {
        let is_double_star = p[pi] == '*' && pi + 1 < plen && p[pi + 1] == '*';
        let is_double_star_slash = is_double_star && pi + 2 < plen && p[pi + 2] == '/';
        for si in (0..=slen).rev() {
            dp[pi][si] = if is_double_star_slash {
                dp[pi + 3][si] || (si < slen && dp[pi][si + 1])
            } else if is_double_star {
                dp[pi + 2][si] || (si < slen && dp[pi][si + 1])
            } else if p[pi] == '*' {
                dp[pi + 1][si] || (si < slen && s[si] != '/' && dp[pi][si + 1])
            } else if p[pi] == '?' {
                si < slen && s[si] != '/' && dp[pi + 1][si + 1]
            } else {
                si < slen && p[pi] == s[si] && dp[pi + 1][si + 1]
            };
        }
    }
    dp[0][0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_scope_collision_is_rejected_and_different_project_allowed() {
        let mut table = ScopeLeaseTable::new();
        table
            .try_acquire("p1", "t1", "r1", "auth", &["src/auth/**".into()], 10)
            .unwrap();

        let err = table
            .try_acquire("p1", "t2", "r2", "auth", &["src/billing/**".into()], 11)
            .unwrap_err();
        assert_eq!(err.holder_task_id, "t1");
        assert!(err.reason.contains("exact_scope_overlap"));

        let other_proj = table
            .try_acquire("p2", "t3", "r3", "auth", &["src/auth/**".into()], 12)
            .unwrap();
        assert_eq!(other_proj.project_id, "p2");
    }

    #[test]
    fn glob_and_prefix_overlap_block_while_disjoint_subtrees_run_in_parallel() {
        let mut table = ScopeLeaseTable::new();
        table
            .try_acquire("p1", "t1", "r1", "core", &["src/**".into()], 1)
            .unwrap();

        let err = table
            .try_acquire("p1", "t2", "r2", "main", &["src/main.rs".into()], 2)
            .unwrap_err();
        assert_eq!(err.holder_task_id, "t1");

        // Disjoint prefix and sibling name (src vs src2) must NOT collide.
        table
            .try_acquire("p1", "t3", "r3", "docs", &["docs/**".into()], 3)
            .unwrap();
        table
            .try_acquire("p1", "t4", "r4", "src2", &["src2/lib.rs".into()], 4)
            .unwrap();

        assert_eq!(table.list_for_project("p1").len(), 3);
    }

    #[test]
    fn empty_allowlist_locks_whole_project_and_release_allows_reacquire() {
        let mut table = ScopeLeaseTable::new();
        table
            .try_acquire("p1", "t1", "r1", "wide", &[], 1)
            .unwrap();

        let err = table
            .try_acquire("p1", "t2", "r2", "narrow", &["README.md".into()], 2)
            .unwrap_err();
        assert_eq!(err.reason, "unconstrained_write_allowlist");

        assert!(table.release_for_task("t1").is_some());
        let reacquired = table
            .try_acquire("p1", "t2", "r2", "narrow", &["README.md".into()], 3)
            .unwrap();
        assert_eq!(reacquired.task_id, "t2");

        let snapshot = table.list_all();
        let mut hydrated = ScopeLeaseTable::new();
        hydrated.hydrate(snapshot);
        assert!(hydrated.get_for_task("t2").is_some());
    }

    #[test]
    fn glob_match_handles_single_and_double_wildcards() {
        assert!(glob_match("src/**", "src/main.rs"));
        assert!(glob_match("src/**", "src/a/b/c.rs"));
        assert!(glob_match("**/*.rs", "main.rs"));
        assert!(glob_match("**/*.rs", "crates/a/lib.rs"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/sub/lib.rs"));
        assert!(glob_match(".swarmoo/**", ".swarmoo/ratchets.yaml"));
        assert!(glob_match("src/?.rs", "src/a.rs"));
        assert!(!glob_match("src/?.rs", "src/ab.rs"));
    }
}
