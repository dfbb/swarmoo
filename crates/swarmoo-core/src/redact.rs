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
            if s.bytes().any(|b| b.is_ascii_digit())
                && !is_path_or_slug(s)
                && !is_git_hex_digest_token(s)
            {
                "[redacted]".to_string()
            } else {
                s.to_string()
            }
        })
        .into_owned()
}

/// Scrubs built-in secret patterns plus any exact non-empty runtime literal secrets
/// (such as a 64-hex `SWARMOO_WORKER_TOKEN` that would otherwise match the Git SHA exemption).
pub fn redact_secrets_with_literals(input: &str, extra_literals: &[&str]) -> String {
    let mut out = input.to_string();
    for secret in extra_literals {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[redacted]");
        }
    }
    redact_secrets(&out)
}

/// Returns `true` when `input` contains any secret pattern that `redact_secrets` scrubs.
pub fn contains_unredacted_secret(input: &str) -> bool {
    redact_secrets(input) != input
}

/// Replaces personal host home directory prefixes (`/Users/<name>`, `/home/<name>`,
/// `C:\Users\<name>`, `C:/Users/<name>`) in prose with `<home>`.
pub fn redact_host_paths(input: &str) -> String {
    static HOST_HOME_RE: OnceLock<Regex> = OnceLock::new();
    let re = HOST_HOME_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:/(?:Users|home)/[^/\s"'`<>:;,)]+|[A-Za-z]:[\\/]Users[\\/][^\\/\s"'`<>:;,)]+)"#,
        )
        .expect("valid host home regex")
    });
    re.replace_all(input, |c: &Captures<'_>| {
        let m = c.get(0).expect("regex full match");
        let matched = m.as_str();
        if matched.starts_with('/') {
            let prev = &input[..m.start()];
            if prev.ends_with(|ch: char| ch.is_ascii_alphanumeric() || "._-".contains(ch)) {
                return matched.to_string();
            }
        }
        "<home>".to_string()
    })
    .into_owned()
}

fn is_git_hex_digest(run: &str) -> bool {
    matches!(run.len(), 40 | 64)
        && run
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_git_hex_digest_token(run: &str) -> bool {
    if is_git_hex_digest(run) {
        return true;
    }
    let Some((key, val)) = run.split_once('=') else {
        return false;
    };
    if !is_git_hex_digest(val) {
        return false;
    }
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "base" | "commit" | "head" | "parent" | "tree" | "sha" | "sha1" | "sha256" | "digest"
            | "truth" | "checkpoint" | "hash" | "checksum"
    ) || [
        "_sha",
        "_sha1",
        "_sha256",
        "_digest",
        "_commit",
        "_hash",
        "_checksum",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secrets_with_literals_scrubs_hex_worker_token_preserving_git_shas() {
        let worker_token = "aaaaaaaaaaaaaaaabbbbbbbbbbbbbbbb11111111222222223333333344444444";
        let real_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let input = format!("tok={worker_token} bare={worker_token} sha256={real_sha256}");
        let out = redact_secrets_with_literals(&input, &[worker_token]);
        assert!(!out.contains(worker_token), "worker token leaked: {out}");
        assert!(out.contains(&format!("sha256={real_sha256}")), "git sha scrubbed: {out}");
        assert_eq!(redact_secrets_with_literals(&format!("sha256={real_sha256}"), &[""]), format!("sha256={real_sha256}"));
    }
}
