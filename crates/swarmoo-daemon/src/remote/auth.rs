//! Constant-time password verification (`sha2` + `subtle`) and HMAC-SHA256 `HttpOnly` session cookies (`ring`).

use std::fmt::Write as _;

use http::{HeaderMap, header};
use ring::hmac;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const AUTH_COOKIE_NAME: &str = "swarmoo_session";
pub const SESSION_TTL_SECS: u64 = 86_400;

pub struct SessionAuth {
    password_digest: [u8; 32],
    cookie_key: hmac::Key,
}

impl SessionAuth {
    pub fn new(password: &str) -> Result<Self, String> {
        if password.is_empty() {
            return Err("remote access password must not be empty".to_string());
        }
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|e| format!("failed to generate session key: {e}"))?;
        let digest = Sha256::digest(password.as_bytes());
        let mut password_digest = [0u8; 32];
        password_digest.copy_from_slice(&digest);
        Ok(Self {
            password_digest,
            cookie_key: hmac::Key::new(hmac::HMAC_SHA256, &secret),
        })
    }

    pub fn verify_password(&self, candidate: &str) -> bool {
        let cand = Sha256::digest(candidate.as_bytes());
        bool::from(cand.as_slice().ct_eq(&self.password_digest))
    }

    pub fn issue_cookie(&self, now_secs: u64, secure: bool) -> String {
        let exp = now_secs.saturating_add(SESSION_TTL_SECS);
        let exp_str = exp.to_string();
        let sig = hmac::sign(&self.cookie_key, exp_str.as_bytes());
        let sig_hex = to_hex(sig.as_ref());
        let secure_attr = if secure { "; Secure" } else { "" };
        format!(
            "{AUTH_COOKIE_NAME}={exp_str}.{sig_hex}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_TTL_SECS}{secure_attr}"
        )
    }

    pub fn clear_cookie(&self) -> String {
        format!("{AUTH_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    }

    pub fn is_authorized(&self, headers: &HeaderMap, now_secs: u64) -> bool {
        for raw in headers.get_all(header::COOKIE) {
            let Ok(text) = raw.to_str() else {
                continue;
            };
            for part in text.split(';') {
                let Some(val) = part.trim().strip_prefix(&format!("{AUTH_COOKIE_NAME}=")) else {
                    continue;
                };
                if self.verify_cookie_value(val, now_secs) {
                    return true;
                }
            }
        }
        false
    }

    fn verify_cookie_value(&self, value: &str, now_secs: u64) -> bool {
        let Some((exp_str, sig_hex)) = value.split_once('.') else {
            return false;
        };
        let Ok(exp) = exp_str.parse::<u64>() else {
            return false;
        };
        if exp < now_secs {
            return false;
        }
        let Some(sig_bytes) = from_hex(sig_hex) else {
            return false;
        };
        hmac::verify(&self.cookie_key, exp_str.as_bytes(), &sig_bytes).is_ok()
    }
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn test_password_and_signed_httponly_cookie_verification() {
        let auth = SessionAuth::new("correct-horse-battery").expect("init auth");
        assert!(auth.verify_password("correct-horse-battery"));
        assert!(!auth.verify_password("wrong-password"));

        let now = 1_797_098_400u64;
        let cookie_hdr = auth.issue_cookie(now, false);
        assert!(cookie_hdr.contains("HttpOnly"));
        assert!(cookie_hdr.contains("SameSite=Strict"));
        let cookie_pair = cookie_hdr.split(';').next().unwrap();

        let mut headers = HeaderMap::new();
        assert!(!auth.is_authorized(&headers, now));

        headers.insert(header::COOKIE, HeaderValue::from_str(cookie_pair).unwrap());
        assert!(auth.is_authorized(&headers, now + 60));
        assert!(!auth.is_authorized(&headers, now + SESSION_TTL_SECS + 1));

        let tampered = format!("{cookie_pair}0");
        headers.insert(header::COOKIE, HeaderValue::from_str(&tampered).unwrap());
        assert!(!auth.is_authorized(&headers, now + 60));

        assert!(SessionAuth::new("").is_err());
    }
}
