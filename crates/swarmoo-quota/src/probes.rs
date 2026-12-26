use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use regex::Regex;
use ruzstd::decoding::StreamingDecoder;
use serde::Deserialize;
use serde_json::Value;
use swarmoo_core::{Config, EngineKind, QuotaSnapshot, QuotaWindow, StopHookConfig};
use walkdir::WalkDir;

use crate::env::ProbeEnv;

const TAIL_BYTES: u64 = 256 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 200 * 1024 * 1024;

pub const COMMON_LIMIT_PATTERNS: &[&str] = &[
    r"(?i)hit your (?:[\w-]+ ){0,3}limit",
    r"(?i)\b(?:usage|session|hour|weekly|go|plan) limit reached",
    r"(?im)rate[- ](?:limit (?:exceeded|reached)|limited(?:\s+(?:you|by)\b|[[:punct:]]|\s*$))",
    r"(?im)(?:^|error:?\s*)quota (?:exceeded|exhausted)",
    r"(?i)exceeded your current quota",
    r#"(?i)(?:"resource_exhausted"|resource_exhausted:)"#,
    r"(?i)(?:weekly|daily|monthly) limit (?:(?:was|has been) )?(?:reached|exceeded)",
];

const FAILURE_ONLY_PATTERNS: &[&str] = &[
    r"(?i)too many requests",
    r"(?i)\b(?:(?:error|status|code|http)(?:\s+code)?\W{0,3}|http/[\d.]+\s+)429\b",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Ok,
    Failed,
}

#[derive(Debug, Clone)]
pub struct RateLimitMatcher {
    patterns: Vec<Regex>,
    failure_patterns: Vec<Regex>,
}

impl Default for RateLimitMatcher {
    fn default() -> Self {
        Self::new(&[])
    }
}

impl RateLimitMatcher {
    pub fn new(extra: &[String]) -> Self {
        let mut patterns: Vec<Regex> = COMMON_LIMIT_PATTERNS
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        for p in extra {
            if let Ok(re) = Regex::new(p) {
                patterns.push(re);
            }
        }
        let failure_patterns = FAILURE_ONLY_PATTERNS
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        Self {
            patterns,
            failure_patterns,
        }
    }

    pub fn hit(&self, tail: &str, exit: ExitStatus, total_len: u64) -> bool {
        const WINDOW_BYTES: usize = 3000;
        const SUBJECT_CONTEXT_BYTES: usize = 32;
        static ACCOUNT_EXHAUSTION: OnceLock<Option<Regex>> = OnceLock::new();

        if exit == ExitStatus::Ok && total_len > 4096 {
            return false;
        }
        let window = last_chars(tail, WINDOW_BYTES);
        if self.patterns.iter().any(|re| re.is_match(window)) {
            return true;
        }
        if exit == ExitStatus::Failed && self.failure_patterns.iter().any(|re| re.is_match(window))
        {
            return true;
        }
        let context = last_chars(tail, WINDOW_BYTES + SUBJECT_CONTEXT_BYTES);
        let window_start = context.len() - window.len();
        cached_re(
            &ACCOUNT_EXHAUSTION,
            r"(?i)\b(?:you(?:['’]re| are(?: all)?|['’]ve run| have run| ran)|your (?:account|workspace) is) (out of (?:credits|tokens|usage))\b",
        )
        .is_some_and(|pattern| {
            pattern.captures_iter(context).any(|captures| {
                captures
                    .get(1)
                    .is_some_and(|phrase| phrase.start() >= window_start)
            })
        })
    }
}

fn last_chars(text: &str, n: usize) -> &str {
    if text.len() <= n {
        return text;
    }
    let mut start = text.len() - n;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn cached_re(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

pub fn parse_reset_utc(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let text = last_chars(text, 3000);
    static EPOCH: OnceLock<Option<Regex>> = OnceLock::new();
    static DATED: OnceLock<Option<Regex>> = OnceLock::new();
    static WITHIN: OnceLock<Option<Regex>> = OnceLock::new();
    static PART: OnceLock<Option<Regex>> = OnceLock::new();
    static CLOCK: OnceLock<Option<Regex>> = OnceLock::new();

    let epoch = cached_re(&EPOCH, r#"(?:\||resets?_at"?\s*[:=]\s*)(\d{10})\b"#)?;
    if let Some(c) = epoch.captures_iter(text).last() {
        let secs: i64 = c[1].parse().ok()?;
        return Utc.timestamp_opt(secs, 0).single();
    }

    let dated = cached_re(
        &DATED,
        r"(?i)(?:(?:try again|retry) (?:at|after)|resets? at|available at)\s+(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?)\s*(?:(?:UTC)?([+-][0-9]{2}:?[0-9]{2})|UTC|Z)\b",
    )?;
    let mut reset = None;
    let mut remaining = text;
    for c in dated.captures_iter(text) {
        if let Some(deadline) = parse_dated_deadline(&c) {
            reset = Some(deadline);
            remaining = &text[c.get(0)?.end()..];
        }
    }

    let within = cached_re(
        &WITHIN,
        r"(?i)(?:try again in|resets? in|refresh(?:es)? in|available in|retry in|retry after|try again after|wait)\s+~?((?:\d+(?:\.\d+)?\s*[a-z]+(?:[\s,]+(?:and\s+)?)?)+)",
    )?;
    let part = cached_re(&PART, r"(?i)(\d+(?:\.\d+)?)\s*([a-z]+)")?;
    for c in within.captures_iter(remaining) {
        let mut micros: i64 = 0;
        for p in part.captures_iter(&c[1]) {
            let n: f64 = p[1].parse().unwrap_or(0.0);
            let unit_secs = match p[2].to_ascii_lowercase().as_str() {
                "d" | "day" | "days" => 86_400.0,
                "h" | "hr" | "hrs" | "hour" | "hours" => 3_600.0,
                "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
                "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
                "ms" => 0.001,
                _ => {
                    micros = 0;
                    break;
                }
            };
            micros = micros.saturating_add((n * unit_secs * 1e6).round() as i64);
        }
        if micros > 0 {
            let secs = (micros - 1) / 1_000_000 + 1;
            if let Some(at) = Duration::try_seconds(secs).and_then(|d| now.checked_add_signed(d)) {
                reset = Some(at);
            }
        }
    }
    if reset.is_some() {
        return reset;
    }

    let clock = cached_re(
        &CLOCK,
        r"(?i)(?:resets?|reset at|try again at|available at|until)\s+(?:on\s+)?(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*([ap]\.?m\.?)?(?:\s+(UTC|GMT|Z)(?:([+-])(\d{1,2})(?::?(\d{2}))?)?\b)?",
    )?;
    clock
        .captures_iter(text)
        .filter_map(|c| parse_clock_utc(&c, now))
        .last()
}

fn parse_dated_deadline(c: &regex::Captures<'_>) -> Option<DateTime<Utc>> {
    let date = NaiveDate::parse_from_str(&c[1], "%Y-%m-%d").ok()?;
    let time = NaiveTime::parse_from_str(&c[2], "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(&c[2], "%H:%M"))
        .ok()?;
    let offset = match c.get(3) {
        Some(raw) => raw.as_str().parse::<FixedOffset>().ok()?,
        None => FixedOffset::east_opt(0)?,
    };
    offset
        .from_local_datetime(&date.and_time(time))
        .single()
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_clock_utc(c: &regex::Captures<'_>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut hour: u32 = c[1].parse().ok()?;
    let minute: u32 = c.get(2).map_or(Some(0), |m| m.as_str().parse().ok())?;
    match c.get(3).map(|m| m.as_str().to_ascii_lowercase()) {
        Some(ampm) if ampm.starts_with('p') && hour < 12 => hour += 12,
        Some(ampm) if ampm.starts_with('a') && hour == 12 => hour = 0,
        Some(_) => {}
        None if c.get(2).is_none() => return None,
        None => {}
    }
    let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
    let offset = if let Some(sign) = c.get(5) {
        let hours: i32 = c[6].parse().ok()?;
        let minutes: i32 = c.get(7).map_or(Some(0), |m| m.as_str().parse().ok())?;
        if minutes >= 60 {
            return None;
        }
        let secs = (hours * 60 + minutes) * 60 * if sign.as_str() == "-" { -1 } else { 1 };
        FixedOffset::east_opt(secs)?
    } else {
        FixedOffset::east_opt(0)?
    };
    let local_now = now.with_timezone(&offset);
    let mut candidate = offset
        .from_local_datetime(&local_now.date_naive().and_time(time))
        .single()?;
    if candidate <= local_now {
        candidate += Duration::days(1);
    }
    Some(candidate.with_timezone(&Utc))
}

pub fn parse_codex_file(
    path: &Path,
    account_profile: Option<String>,
    now: DateTime<Utc>,
) -> Option<Vec<QuotaWindow>> {
    let is_zst = path.extension().is_some_and(|e| e == "zst");
    let source = if is_zst { "codex_zst" } else { "codex_jsonl" };
    let limits = codex_rate_limits_value(path, is_zst)?;
    let reached = limits
        .get("rate_limit_reached_type")
        .is_some_and(|v| !v.is_null());

    let mut windows = Vec::new();
    for (key, window_name) in [("primary", "5h"), ("secondary", "weekly")] {
        let Some(w) = limits.get(key) else {
            continue;
        };
        let Some(used) = w.get("used_percent").and_then(Value::as_f64) else {
            continue;
        };
        let reset = w
            .get("resets_at")
            .and_then(Value::as_i64)
            .and_then(|s| Utc.timestamp_opt(s, 0).single());
        let expired = reset.is_some_and(|r| r <= now);
        let remaining_pct = if expired {
            100.0
        } else {
            (100.0 - used).clamp(0.0, 100.0) as f32
        };
        let resets_at_epoch_secs = reset.filter(|r| *r > now).map(|r| r.timestamp());
        let rate_limited = !expired && (used >= 100.0 || (key == "primary" && reached));
        windows.push(QuotaWindow {
            engine: EngineKind::Codex,
            account_profile: account_profile.clone(),
            window: window_name.to_string(),
            remaining_pct,
            resets_at_epoch_secs,
            rate_limited,
            source: source.to_string(),
        });
    }

    (!windows.is_empty()).then_some(windows)
}

fn codex_rate_limits_value(path: &Path, is_zst: bool) -> Option<Value> {
    if !is_zst
        && let Some(tail) = read_tail(path, TAIL_BYTES)
        && let Some(v) = find_rate_limits_in_text(&tail)
    {
        return Some(v);
    }
    let text = read_text(path, is_zst, MAX_DECOMPRESSED_BYTES)?;
    find_rate_limits_in_text(&text)
}

fn find_rate_limits_in_text(text: &str) -> Option<Value> {
    text.lines()
        .rev()
        .filter(|l| l.contains("\"rate_limits\""))
        .find_map(codex_rate_limits_line)
}

fn codex_rate_limits_line(line: &str) -> Option<Value> {
    let value = serde_json::from_str::<Value>(line).ok()?;
    find_key(&value, "rate_limits")
        .filter(|limits| limits.is_object() && codex_has_window(limits))
        .cloned()
}

fn codex_has_window(limits: &Value) -> bool {
    ["primary", "secondary"].iter().any(|key| {
        limits
            .get(*key)
            .and_then(|w| w.get("used_percent"))
            .and_then(Value::as_f64)
            .is_some()
    })
}

fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(v) = map.get(key) {
                return Some(v);
            }
            map.values().find_map(|v| find_key(v, key))
        }
        Value::Array(items) => items.iter().find_map(|v| find_key(v, key)),
        _ => None,
    }
}

fn read_tail(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn read_text(path: &Path, is_zst: bool, cap: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    if is_zst {
        let decoder = StreamingDecoder::new(file).ok()?;
        decoder.take(cap).read_to_end(&mut buf).ok()?;
    } else {
        file.take(cap).read_to_end(&mut buf).ok()?;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn newest_files(root: &Path, exts: &[&str], count: usize) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    let mut files: Vec<(SystemTime, PathBuf)> = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| exts.contains(&ext))
        })
        .filter_map(|e| {
            let mtime = fs::metadata(e.path()).ok()?.modified().ok()?;
            Some((mtime, e.into_path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    files.into_iter().take(count).map(|(_, p)| p).collect()
}

fn profile_from_dir(dir: &Path, default_name: &str) -> Option<String> {
    let name = dir.file_name()?.to_str()?;
    if name == default_name || name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

pub fn parse_claude_logs(
    files: &[PathBuf],
    account_profile: Option<String>,
    now: DateTime<Utc>,
    extra_patterns: &[String],
) -> Option<QuotaWindow> {
    if files.is_empty() {
        return None;
    }
    let matcher = RateLimitMatcher::new(extra_patterns);
    let mut latest_block: Option<DateTime<Utc>> = None;
    for path in files {
        if let Some(reset) = claude_file_block(path, &matcher, now)
            && latest_block.is_none_or(|cur| reset > cur)
        {
            latest_block = Some(reset);
        }
    }
    Some(match latest_block {
        Some(reset) => QuotaWindow {
            engine: EngineKind::ClaudeCode,
            account_profile,
            window: "5h".to_string(),
            remaining_pct: 0.0,
            resets_at_epoch_secs: Some(reset.timestamp()),
            rate_limited: true,
            source: "claude_error_tail".to_string(),
        },
        None => QuotaWindow {
            engine: EngineKind::ClaudeCode,
            account_profile,
            window: "5h".to_string(),
            remaining_pct: 100.0,
            resets_at_epoch_secs: None,
            rate_limited: false,
            source: "claude_error_tail".to_string(),
        },
    })
}

fn claude_file_block(
    path: &Path,
    matcher: &RateLimitMatcher,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let tail = read_tail(path, TAIL_BYTES)?;
    let fallback_time = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from)
        .unwrap_or(now);

    for line in tail.lines().rev().take(400) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let is_error = value
            .get("isApiErrorMessage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || value.get("error").is_some_and(|v| !v.is_null());
        if !is_error {
            if value.get("type").and_then(Value::as_str) == Some("assistant") {
                break;
            }
            continue;
        }
        let text = claude_message_text(&value);
        if text.len() > 400 || !matcher.hit(&text, ExitStatus::Failed, text.len() as u64) {
            continue;
        }
        let event_time = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or(fallback_time);
        if let Some(reset) = parse_reset_utc(&text, event_time)
            && reset > now
        {
            return Some(reset);
        }
        break;
    }
    None
}

fn claude_message_text(value: &Value) -> String {
    match value.pointer("/message/content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

pub fn parse_agy_usage_json(
    text: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Vec<QuotaWindow>> {
    let value: Value = serde_json::from_str(text).ok()?;
    if let Some(status) = value.get("status").and_then(Value::as_str)
        && status != "SUCCESS"
    {
        return None;
    }
    let groups = value.pointer("/command/data/groups")?.as_array()?;
    if groups.is_empty() {
        return None;
    }
    let group = select_agy_group(groups, model, now)?;
    let buckets = group.get("buckets")?.as_array()?;
    let source = match group.get("name").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => format!("agy_usage:{name}"),
        _ => "agy_usage".to_string(),
    };

    let mut windows = Vec::new();
    let primary = buckets
        .iter()
        .find(|b| b.get("window").and_then(Value::as_str) == Some("5h"))
        .or_else(|| {
            buckets
                .iter()
                .find(|b| b.get("window").and_then(Value::as_str) != Some("weekly"))
        });
    if let Some(b) = primary
        && let Some((left, reset, expired)) = parse_agy_bucket(b, now)
    {
        windows.push(QuotaWindow {
            engine: EngineKind::Agy,
            account_profile: None,
            window: "5h".to_string(),
            remaining_pct: left as f32,
            resets_at_epoch_secs: reset.filter(|r| *r > now).map(|r| r.timestamp()),
            rate_limited: !expired && left <= 0.0,
            source: source.clone(),
        });
    }
    if let Some(b) = buckets
        .iter()
        .find(|b| b.get("window").and_then(Value::as_str) == Some("weekly"))
        && let Some((left, reset, expired)) = parse_agy_bucket(b, now)
    {
        windows.push(QuotaWindow {
            engine: EngineKind::Agy,
            account_profile: None,
            window: "weekly".to_string(),
            remaining_pct: left as f32,
            resets_at_epoch_secs: reset.filter(|r| *r > now).map(|r| r.timestamp()),
            rate_limited: !expired && left <= 0.0,
            source,
        });
    }
    (!windows.is_empty()).then_some(windows)
}

fn select_agy_group<'a>(
    groups: &'a [Value],
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<&'a Value> {
    if let Some(m) = model {
        let needle = m.to_ascii_lowercase();
        if let Some(g) = groups.iter().find(|g| {
            let desc = g
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let name = g
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            desc.contains(&needle) || name.contains(&needle)
        }) {
            return Some(g);
        }
        let family = if needle.contains("claude") || needle.contains("gpt") {
            Some(("claude", "gpt"))
        } else if needle.contains("gemini") {
            Some(("gemini", "gemini"))
        } else {
            None
        };
        if let Some((a, b)) = family
            && let Some(g) = groups.iter().find(|g| {
                let name = g
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                name.contains(a) || name.contains(b)
            })
        {
            return Some(g);
        }
    }

    let mut best: Option<&Value> = None;
    let mut best_min = f64::INFINITY;
    for g in groups {
        let min_left = g
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| parse_agy_bucket(b, now).map(|(left, _, _)| left))
            .fold(f64::INFINITY, f64::min);
        if best.is_none() || min_left < best_min {
            best = Some(g);
            best_min = min_left;
        }
    }
    best.or_else(|| groups.first())
}

fn parse_agy_bucket(bucket: &Value, now: DateTime<Utc>) -> Option<(f64, Option<DateTime<Utc>>, bool)> {
    let frac = bucket.get("remaining_fraction")?.as_f64()?;
    let left = frac.clamp(0.0, 1.0) * 100.0;
    let reset = bucket
        .get("reset_time")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    let expired = reset.is_some_and(|r| r <= now);
    Some((if expired { 100.0 } else { left }, reset, expired))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopCheck {
    Continue { recheck_at: Option<DateTime<Utc>> },
    Stop { recheck_at: Option<DateTime<Utc>> },
    Failed { reason: String },
}

impl StopCheck {
    pub fn is_blocked(&self) -> bool {
        !matches!(self, Self::Continue { .. })
    }
}

#[derive(Deserialize)]
struct StopReply {
    stop: bool,
    #[serde(default)]
    recheck_at: Option<String>,
}

const MAX_STOP_STDOUT_BYTES: usize = 64 * 1024;

/// Executes an external `[stops.<engine>]` hook with strict fail-closed semantics:
/// IO errors, non-zero exits, oversized stdout, or malformed JSON all return `StopCheck::Failed`.
pub fn evaluate_stop_hook(
    env: &dyn ProbeEnv,
    config: &StopHookConfig,
    extra_env: &[(String, String)],
) -> StopCheck {
    let arg_refs: Vec<&str> = config.args.iter().map(String::as_str).collect();
    let (exit_code, stdout) = match env.run_probe_cmd(&config.command, &arg_refs, extra_env) {
        Ok(res) => res,
        Err(err) => {
            return StopCheck::Failed {
                reason: format!("stop hook failed to run: {err}"),
            };
        }
    };
    if exit_code != 0 {
        return StopCheck::Failed {
            reason: format!("stop hook exited with code {exit_code}"),
        };
    }
    if stdout.len() > MAX_STOP_STDOUT_BYTES {
        return StopCheck::Failed {
            reason: "stop hook output exceeded limit".into(),
        };
    }
    let text = match std::str::from_utf8(&stdout) {
        Ok(s) => s.trim(),
        Err(err) => {
            return StopCheck::Failed {
                reason: format!("stop hook output is not UTF-8: {err}"),
            };
        }
    };
    if !text.starts_with('{') {
        return StopCheck::Failed {
            reason: "stop hook output must be a JSON object".into(),
        };
    }
    let reply: StopReply = match serde_json::from_str(text) {
        Ok(r) => r,
        Err(err) => {
            return StopCheck::Failed {
                reason: format!("invalid stop hook JSON: {err}"),
            };
        }
    };
    let recheck_at = match reply.recheck_at {
        Some(raw) => match DateTime::parse_from_rfc3339(raw.trim()) {
            Ok(dt) => Some(dt.with_timezone(&Utc)),
            Err(err) => {
                return StopCheck::Failed {
                    reason: format!("invalid recheck_at timestamp: {err}"),
                };
            }
        },
        None => None,
    };
    if reply.stop {
        StopCheck::Stop { recheck_at }
    } else {
        StopCheck::Continue { recheck_at }
    }
}

fn engine_from_stop_key(key: &str) -> Option<EngineKind> {
    match key.to_ascii_lowercase().replace('-', "_").as_str() {
        "claude_code" | "claude" => Some(EngineKind::ClaudeCode),
        "codex" => Some(EngineKind::Codex),
        "agy" => Some(EngineKind::Agy),
        "opencode" | "open_code" => Some(EngineKind::OpenCode),
        "pi" => Some(EngineKind::Pi),
        "dsh_tui" => Some(EngineKind::DshTui),
        _ => None,
    }
}

pub fn probe_all(env: &dyn ProbeEnv, config: &Config) -> QuotaSnapshot {
    let now = env.now_utc();
    let roots = env.quota_roots();
    let mut windows = Vec::new();
    let mut blocked_engines = Vec::new();

    let mut codex_profiles = 0usize;
    let mut codex_blocked = 0usize;
    for home in &roots.codex_homes {
        let profile = profile_from_dir(home, ".codex");
        let sessions = home.join("sessions");
        let scan_root = if sessions.exists() {
            sessions.as_path()
        } else {
            home.as_path()
        };
        for file in newest_files(scan_root, &["jsonl", "zst"], 5) {
            if let Some(ws) = parse_codex_file(&file, profile.clone(), now) {
                codex_profiles += 1;
                if ws.iter().any(|w| w.rate_limited) {
                    codex_blocked += 1;
                }
                windows.extend(ws);
                break;
            }
        }
    }
    if codex_profiles > 0 && codex_blocked == codex_profiles {
        blocked_engines.push(EngineKind::Codex);
    }

    let mut claude_profiles = 0usize;
    let mut claude_blocked = 0usize;
    for dir in &roots.claude_config_dirs {
        let profile = profile_from_dir(dir, ".claude");
        let projects = dir.join("projects");
        let scan_root = if projects.exists() {
            projects.as_path()
        } else {
            dir.as_path()
        };
        let files = newest_files(scan_root, &["jsonl"], 6);
        if let Some(win) = parse_claude_logs(&files, profile, now, &[]) {
            claude_profiles += 1;
            if win.rate_limited {
                claude_blocked += 1;
            }
            windows.push(win);
        }
    }
    if claude_profiles > 0 && claude_blocked == claude_profiles {
        blocked_engines.push(EngineKind::ClaudeCode);
    }

    if let Some(agy_bin) = &roots.agy_bin
        && let Some(bin_str) = agy_bin.to_str()
        && let Ok((0, stdout)) = env.run_probe_cmd(bin_str, &["usage", "--json"], &[])
        && let Ok(text) = std::str::from_utf8(&stdout)
        && let Some(ws) = parse_agy_usage_json(text, None, now)
    {
        if ws.iter().any(|w| w.rate_limited) {
            blocked_engines.push(EngineKind::Agy);
        }
        windows.extend(ws);
    }

    for (name, hook) in &config.stops {
        if let Some(engine) = engine_from_stop_key(name)
            && evaluate_stop_hook(env, hook, &[]).is_blocked()
            && !blocked_engines.contains(&engine)
        {
            blocked_engines.push(engine);
        }
    }

    QuotaSnapshot {
        captured_at: now.timestamp(),
        windows,
        blocked_engines,
    }
}
