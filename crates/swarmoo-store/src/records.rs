use serde::{Deserialize, Serialize};
use swarmoo_core::{BotRole, EngineKind, LedgerBucket, LedgerSummary, MemoryTier, ModelSlot};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostLedgerEntry {
    pub id: String,
    pub project_id: String,
    pub bot_id: String,
    pub role: BotRole,
    pub engine: EngineKind,
    pub model_slot: ModelSlot,
    pub duration_ms: u64,
    pub turns: u64,
    pub est_usage_json: String,
    pub reason: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UsageTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LedgerReport {
    pub summary: LedgerSummary,
    pub by_role: Vec<LedgerBucket>,
    pub est_usage: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub project_id: String,
    pub tier: MemoryTier,
    pub ref_key: String,
    pub content: String,
    pub created_at: i64,
}

/// Wraps every whitespace-separated token containing at least one alphanumeric
/// character in FTS5 double quotes (doubling internal `"`), neutralizing `:`, `-`,
/// `*`, and boolean/NEAR operators so user queries never raise FTS5 syntax errors.
pub fn escape_fts5_query(raw: &str) -> String {
    let mut terms = Vec::new();
    for token in raw.split_whitespace() {
        if !token.chars().any(char::is_alphanumeric) {
            continue;
        }
        let escaped = token.replace('"', "\"\"");
        terms.push(format!("\"{escaped}\""));
    }
    terms.join(" ")
}
