use std::sync::OnceLock;

use regex_lite::{Captures, Regex};

/// Scrubs API keys, bearer/basic credentials, URL passwords, secret assignments,
/// and sensitive email addresses while leaving normal prose, versions, asset scales,
/// systemd units, and `git@` remotes intact.
pub fn redact_secrets(input: &str) -> String {
    static URL_PASS: OnceLock<Regex> = OnceLock::new();
    static BASIC_AUTH: OnceLock<Regex> = OnceLock::new();
    static TOKEN_RES: OnceLock<Vec<Regex>> = OnceLock::new();
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    static SCALE_RE: OnceLock<Regex> = OnceLock::new();
    static UNIT_RE: OnceLock<Regex> = OnceLock::new();
    static LONG_TOKEN: OnceLock<Regex> = OnceLock::new();

    let url_pass = URL_PASS.get_or_init(|| {
        Regex::new(r"(?i)\b([a-z][a-z0-9+.\-]*://[^\s:/@?#]*:)[^\s/?#]*@").expect("valid url regex")
    });
    let basic_auth = BASIC_AUTH.get_or_init(|| {
        Regex::new(r"(?i)(authorization:\s*basic\s+)[A-Za-z0-9+/=._\-]+")
            .expect("valid basic auth regex")
    });
    let token_res = TOKEN_RES.get_or_init(|| {
        [
            r"(^|[^A-Za-z0-9])sk-[A-Za-z0-9_\-]{16,}",
            r"(?:ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{20,}",
            r"xox[abprs]-[A-Za-z0-9\-]{10,}",
            r"A(?:KI|SI)A[0-9A-Z]{16}",
            r"(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
            r"glpat-[A-Za-z0-9_\-]{20,}",
            r"hf_[A-Za-z0-9]{30,}",
            r"AIza[0-9A-Za-z_\-]{30,}",
            r"(?i)bearer\s+[A-Za-z0-9._\-]{16,}",
            r#"(?i)["']?(?:password|passwd|passphrase|secret[_-]?key|private[_-]?key|secret|token|api[_-]?key)["']?\s*[:=]\s*(?:"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\S+)"#,
            r#"(?i)((?:^|[^A-Za-z0-9_\-])-{0,2})["']?(?:[A-Za-z0-9]+[_-])*(?:pwd|pass)["']?\s*[:=]\s*(?:"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\S+)"#,
        ]
        .iter()
        .map(|p| Regex::new(p).expect("valid redaction regex"))
        .collect()
    });
    let email_re = EMAIL_RE.get_or_init(|| {
        Regex::new(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)*\.[A-Za-z]{2,}").expect("valid email regex")
    });
    let scale_re = SCALE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)@[0-9]+(?:\.[0-9]+)?x\.(?:png|jpe?g|webp|gif|svg|avif|heic|ico|bmp|tiff?)$",
        )
        .expect("valid scale regex")
    });
    let unit_re = UNIT_RE.get_or_init(|| {
        Regex::new(r"\.(?:service|socket|timer|mount|path)$").expect("valid unit regex")
    });
    let long_token = LONG_TOKEN
        .get_or_init(|| Regex::new(r"[A-Za-z0-9+/=_\-]{40,}").expect("valid long token regex"));

    let mut out = url_pass.replace_all(input, "${1}[redacted]@").into_owned();
    out = basic_auth.replace_all(&out, "${1}[redacted]").into_owned();

    for re in token_res {
        out = re
            .replace_all(&out, |c: &Captures<'_>| {
                let prefix = c.get(1).map_or("", |m| m.as_str());
                format!("{prefix}[redacted]")
            })
            .into_owned();
    }

    let before_email = out.clone();
    out = email_re
        .replace_all(&before_email, |c: &Captures<'_>| {
            let matched = &c[0];
            let start = c.get(0).map_or(0, |m| m.start());
            let prev = &before_email[..start];
            let is_git_remote = matched.starts_with("git@")
                && !prev.ends_with(|ch: char| ch.is_ascii_alphanumeric() || "._+-".contains(ch));
            if scale_re.is_match(matched)
                || unit_re.is_match(matched)
                || prev.ends_with("://")
                || is_git_remote
            {
                matched.to_string()
            } else {
                "[redacted]".to_string()
            }
        })
        .into_owned();

    long_token
        .replace_all(&out, |c: &Captures<'_>| {
            let s = &c[0];
            if s.bytes().any(|b| b.is_ascii_digit()) && !is_path_or_slug(s) {
                "[redacted]".to_string()
            } else {
                s.to_string()
            }
        })
        .into_owned()
}

fn is_path_or_slug(run: &str) -> bool {
    let mut has_word = false;
    let ok = run.split(['/', '-', '_']).all(|part| {
        if part.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        has_word = true;
        let mut chars = part.chars();
        let first_alpha = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
        let rest = chars.as_str();
        first_alpha
            && (rest.bytes().all(|b| b.is_ascii_lowercase())
                || rest.bytes().all(|b| b.is_ascii_uppercase()))
    });
    ok && has_word
}
