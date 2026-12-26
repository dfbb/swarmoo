use std::time::{Duration, Instant};

use swarmoo_core::BotState;
use swarmoo_vt::Terminal;

pub const RESOLVE_FLICKER_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptTransition {
    NoChange,
    Opened { screen_tail: String },
    Cleared,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PromptTracker {
    #[default]
    Idle,
    Open {
        anchor: Vec<String>,
        last_tail: String,
    },
    Resolving {
        anchor: Vec<String>,
    },
    RecentlyResolved {
        anchor: Vec<String>,
        expires_at: Instant,
    },
}

impl PromptTracker {
    pub fn reset(&mut self) {
        *self = Self::Idle;
    }

    pub fn observe(&mut self, state: BotState, term: &Terminal) -> PromptTransition {
        self.observe_at(state, term, Instant::now())
    }

    pub fn observe_at(
        &mut self,
        state: BotState,
        term: &Terminal,
        now: Instant,
    ) -> PromptTransition {
        if state != BotState::WaitingHuman {
            return match self {
                Self::Idle => PromptTransition::NoChange,
                Self::Open { .. } => {
                    *self = Self::Idle;
                    PromptTransition::Cleared
                }
                Self::Resolving { anchor } => {
                    let anchor = std::mem::take(anchor);
                    *self = Self::RecentlyResolved {
                        anchor,
                        expires_at: now + RESOLVE_FLICKER_COOLDOWN,
                    };
                    PromptTransition::Cleared
                }
                Self::RecentlyResolved { expires_at, .. } => {
                    if now >= *expires_at {
                        *self = Self::Idle;
                    }
                    PromptTransition::NoChange
                }
            };
        }

        let tail = capture_waiting_human_tail(term);
        if tail.is_empty() {
            return PromptTransition::NoChange;
        }
        let anchor = modal_anchor(&tail);

        match self {
            Self::Idle => {
                *self = Self::Open {
                    anchor,
                    last_tail: tail.clone(),
                };
                PromptTransition::Opened { screen_tail: tail }
            }
            Self::Open {
                anchor: cur_anchor,
                last_tail,
            } => {
                *cur_anchor = anchor;
                *last_tail = tail;
                PromptTransition::NoChange
            }
            Self::Resolving {
                anchor: resolving_anchor,
            } => {
                if !has_active_choice_chrome(&tail)
                    || anchor.is_empty()
                    || !has_prompt_header(&anchor, &tail)
                    || anchors_overlap(&anchor, resolving_anchor)
                {
                    // Suppress scrollback shifts, timer ticks, selector flips, and collapsed teardown frames.
                    PromptTransition::NoChange
                } else {
                    *self = Self::Open {
                        anchor,
                        last_tail: tail.clone(),
                    };
                    PromptTransition::Opened { screen_tail: tail }
                }
            }
            Self::RecentlyResolved {
                anchor: prev_anchor,
                expires_at,
            } => {
                if now < *expires_at
                    && (!has_active_choice_chrome(&tail)
                        || anchor.is_empty()
                        || !has_prompt_header(&anchor, &tail)
                        || anchors_overlap(&anchor, prev_anchor))
                {
                    PromptTransition::NoChange
                } else {
                    *self = Self::Open {
                        anchor,
                        last_tail: tail.clone(),
                    };
                    PromptTransition::Opened { screen_tail: tail }
                }
            }
        }
    }

    pub fn begin_resolve(
        &mut self,
        term: &Terminal,
        stored_tail: &str,
        approved: bool,
    ) -> Vec<u8> {
        let live_tail = capture_waiting_human_tail(term);
        let key_src = if !live_tail.is_empty() {
            live_tail.as_str()
        } else {
            stored_tail
        };
        *self = Self::Resolving {
            anchor: modal_anchor(key_src),
        };
        let is_yn = has_yn_prompt(&live_tail) || has_yn_prompt(stored_tail);
        let on_no = selector_on_no(&live_tail) || selector_on_no(stored_tail);
        let bytes: &[u8] = if !approved {
            if is_yn { b"n\r" } else { b"\x1b" }
        } else if is_yn {
            b"y\r"
        } else if on_no {
            b"\x1b[B\r"
        } else {
            b"\r"
        };
        bytes.to_vec()
    }
}

pub fn capture_waiting_human_tail(terminal: &Terminal) -> String {
    let lines: Vec<String> = terminal
        .format_plain_tail(12 + terminal.rows() as usize)
        .into_iter()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty()
                && !(t.chars().count() >= 4
                    && t.chars()
                        .all(|c| matches!(c, '─' | '━' | '╌' | '╍' | '═' | '-' | '=' | '_')))
        })
        .collect();
    let start = lines.len().saturating_sub(12);
    let joined = lines[start..].join("\n");
    let count = joined.chars().count();
    if count > 500 {
        joined.chars().skip(count - 500).collect()
    } else {
        joined
    }
}

pub fn modal_anchor(tail: &str) -> Vec<String> {
    let mut kept: Vec<String> = tail
        .lines()
        .filter_map(|line| {
            let pre_timer = strip_box_and_spinner(line);
            let pre_timer_trimmed = pre_timer.trim();
            if pre_timer_trimmed.is_empty() {
                return None;
            }
            let pre_timer_lower = pre_timer_trimmed.to_ascii_lowercase();
            if is_transient_status_line(&pre_timer_lower) {
                return None;
            }
            let normalized = strip_elapsed_timers(pre_timer_trimmed);
            let t = normalized.trim();
            if t.is_empty() {
                return None;
            }
            if let Some(first) = t.chars().next()
                && matches!(first, '❯' | '>' | '›' | '●' | '○' | '◉')
            {
                return None;
            }
            let lower = t.to_ascii_lowercase();
            if matches!(lower.as_str(), "yes" | "no" | "[y/n]" | "(y/n)")
                || is_numbered_option_line(&lower)
                || is_modal_footer_chrome(&lower)
            {
                return None;
            }
            Some(lower)
        })
        .collect();
    let start = kept.len().saturating_sub(2);
    kept.split_off(start)
}

pub fn has_active_choice_chrome(tail: &str) -> bool {
    tail.lines().any(|line| {
        let stripped = strip_box_and_spinner(line);
        let t = stripped.trim();
        if t.is_empty() {
            return false;
        }
        if let Some(first) = t.chars().next()
            && matches!(first, '❯' | '>' | '›')
            && !t[first.len_utf8()..].trim().is_empty()
        {
            return true;
        }
        let lower = t.to_ascii_lowercase();
        is_numbered_option_line(&lower) || is_modal_footer_chrome(&lower) || has_yn_prompt(&lower)
    })
}

fn has_prompt_header(anchor: &[String], tail: &str) -> bool {
    has_yn_prompt(tail)
        || anchor.iter().any(|l| {
            l.ends_with('?')
                || ["permission", "approval", "access", "confirm", "proceed"]
                    .iter()
                    .any(|kw| l.contains(kw))
        })
}

fn anchors_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|l| {
        b.iter()
            .any(|r| r == l || (r.len() >= 6 && l.len() >= 6 && (r.contains(l) || l.contains(r))))
    })
}

fn strip_box_and_spinner(line: &str) -> String {
    line.chars()
        .filter(|&c| {
            !matches!(
                c,
                '│' | '╭'
                    | '╮'
                    | '╯'
                    | '╰'
                    | '┌'
                    | '┐'
                    | '┘'
                    | '└'
                    | '─'
                    | '━'
                    | '╌'
                    | '╍'
                    | '═'
                    | '\u{2800}'..='\u{28FF}'
                    | '◐'
                    | '◓'
                    | '◑'
                    | '◒'
                    | '✳'
                    | '✢'
                    | '✶'
                    | '✻'
                    | '✽'
            )
        })
        .collect()
}

fn strip_elapsed_timers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j + 1 < bytes.len() && bytes[j] == b's' && bytes[j + 1] == b')' {
                i = j + 2;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_transient_status_line(lower: &str) -> bool {
    ["running command", "working (", "⎿ tip:"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn is_numbered_option_line(lower: &str) -> bool {
    let digit_end = lower.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_end == 0 {
        return false;
    }
    let rest = &lower[digit_end..];
    let Some(after_sep) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) else {
        return false;
    };
    let word = after_sep
        .trim_start()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .next()
        .unwrap_or("");
    matches!(
        word,
        "yes"
            | "no"
            | "allow"
            | "always"
            | "deny"
            | "reject"
            | "skip"
            | "cancel"
            | "trust"
            | "don't"
            | "run"
            | "approve"
            | "back"
    )
}

fn is_modal_footer_chrome(lower: &str) -> bool {
    [
        "enter confirm",
        "enter to confirm",
        "enter to select",
        "enter continue",
        "esc to cancel",
        "esc cancel",
        "esc skip",
        "esc back",
        "tab amend",
        "tab to amend",
        "navigate",
        "↑/↓",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn has_yn_prompt(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("[y/n]") || lower.contains("(y/n)")
}

pub fn selector_on_no(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim_start();
        let Some(first) = t.chars().next() else {
            return false;
        };
        matches!(first, '❯' | '>' | '›' | '●' | '◉')
            && t[first.len_utf8()..]
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("no")
    })
}
