use swarmoo_core::BotState;
use swarmoo_vt::Terminal;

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
        header_key: String,
        last_tail: String,
    },
    Resolving {
        header_key: String,
    },
}

impl PromptTracker {
    pub fn reset(&mut self) {
        *self = Self::Idle;
    }

    pub fn observe(&mut self, state: BotState, term: &Terminal) -> PromptTransition {
        if state != BotState::WaitingHuman {
            return match self {
                Self::Idle => PromptTransition::NoChange,
                Self::Open { .. } | Self::Resolving { .. } => {
                    *self = Self::Idle;
                    PromptTransition::Cleared
                }
            };
        }

        let tail = capture_waiting_human_tail(term);
        if tail.is_empty() {
            return PromptTransition::NoChange;
        }
        let key = header_key(&tail);

        match self {
            Self::Idle => {
                *self = Self::Open {
                    header_key: key,
                    last_tail: tail.clone(),
                };
                PromptTransition::Opened { screen_tail: tail }
            }
            Self::Open {
                header_key: cur_key,
                last_tail,
            } => {
                *cur_key = key;
                *last_tail = tail;
                PromptTransition::NoChange
            }
            Self::Resolving {
                header_key: resolving_key,
            } => {
                if key == *resolving_key || (!key.is_empty() && resolving_key.contains(&key)) {
                    // Suppress dismissal redraws & partial teardown frames (e.g. `❯ No -> ❯ Yes`).
                    PromptTransition::NoChange
                } else {
                    *self = Self::Open {
                        header_key: key,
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
            header_key: header_key(key_src),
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

pub fn header_key(tail: &str) -> String {
    let kept: Vec<String> = tail
        .lines()
        .filter_map(|line| {
            let t = line.trim();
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
                || is_modal_chrome_line(&lower)
            {
                return None;
            }
            Some(lower)
        })
        .collect();
    if kept.is_empty() {
        tail.trim().to_ascii_lowercase()
    } else {
        kept.join("\n")
    }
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

fn is_modal_chrome_line(lower: &str) -> bool {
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
