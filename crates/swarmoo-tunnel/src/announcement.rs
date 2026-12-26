//! Pure-Rust Ed25519-signed bookmark announcement primitives (`ring`, zero `unsafe`).

use std::fmt::{self, Write as _};
use std::sync::atomic::{Ordering, compiler_fence};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

/// Schema version for [`SignedBookmarkAnnouncement`].
pub const ANNOUNCEMENT_VERSION: u8 = 1;
/// Domain-separation prefix for Ed25519 signatures over bookmark announcements.
pub const ANNOUNCEMENT_DOMAIN: &str = "swarmoo-bookmark-v1";
/// Default validity TTL (in seconds) of each signed bookmark announcement.
pub const SIGNED_RECORD_TTL_SECS: u64 = 7200;
/// Maximum clock skew (in seconds) tolerated when checking `exp` against `now_unix_secs`.
pub const ANNOUNCEMENT_EXP_SKEW_SECS: u64 = 60;
/// Maximum future `ts` clock skew (in seconds) tolerated when verifying announcements.
pub const ANNOUNCEMENT_TS_FUTURE_SKEW_SECS: u64 = 300;
/// Prefix for generated topic identifiers (`swarmoo-<32 lowercase hex chars>`).
pub const TOPIC_ID_PREFIX: &str = "swarmoo-";

const TOPIC_RANDOM_BYTES: usize = 16;
const ED25519_SEED_LEN: usize = 32;
const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnnouncementError {
    #[error("random generation failed: {0}")]
    RandomFailure(String),
    #[error(
        "invalid topic_id '{0}': expected '{TOPIC_ID_PREFIX}' followed by 32 lowercase hex chars"
    )]
    InvalidTopicId(String),
    #[error("invalid Ed25519 seed encoding or length")]
    InvalidSeed,
    #[error("invalid Ed25519 public key encoding or length")]
    InvalidPublicKey,
    #[error("Ed25519 public key does not match seed")]
    PublicKeyMismatch,
    #[error("invalid Ed25519 signature encoding or length")]
    InvalidSignatureEncoding,
    #[error("Ed25519 signature verification failed")]
    SignatureVerificationFailed,
    #[error("unsupported announcement version {0} (expected {ANNOUNCEMENT_VERSION})")]
    UnsupportedVersion(u8),
    #[error("announcement topic mismatch: expected '{expected}', got '{actual}'")]
    TopicMismatch { expected: String, actual: String },
    #[error("invalid tunnel URL '{url}': {reason}")]
    InvalidTunnelUrl { url: String, reason: String },
    #[error("announcement expired (exp={exp}, now={now})")]
    Expired { exp: u64, now: u64 },
    #[error(
        "announcement timestamp is invalid or too far in the future (ts={ts}, exp={exp}, now={now})"
    )]
    InvalidTimestamp { ts: u64, exp: u64, now: u64 },
}

/// Persistent per-device Ed25519 identity used to sign tunnel bookmark announcements.
///
/// Manual `Debug` redacts `ed25519_seed_b64`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkIdentity {
    pub topic_id: String,
    pub ed25519_seed_b64: String,
    pub ed25519_public_key_b64: String,
}

impl fmt::Debug for BookmarkIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BookmarkIdentity")
            .field("topic_id", &self.topic_id)
            .field("ed25519_seed_b64", &"<redacted>")
            .field("ed25519_public_key_b64", &self.ed25519_public_key_b64)
            .finish()
    }
}

/// Ed25519-signed tunnel bookmark announcement payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedBookmarkAnnouncement {
    pub v: u8,
    pub topic: String,
    pub url: String,
    pub ts: u64,
    pub exp: u64,
    /// Ed25519 signature over [`canonical_announcement_payload`], encoded with `URL_SAFE_NO_PAD`.
    pub sig: String,
}

impl SignedBookmarkAnnouncement {
    /// Returns the canonical UTF-8 payload covered by `self.sig`.
    pub fn canonical_payload(&self) -> String {
        canonical_announcement_payload(&self.topic, &self.url, self.ts, self.exp)
    }

    /// Returns `self.sig` decoded and formatted as 128 lowercase hex chars (matching
    /// `swarmoo_core::RemoteStatus::bookmark_signature_hex`).
    pub fn signature_hex(&self) -> Result<String, AnnouncementError> {
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(self.sig.as_bytes())
            .map_err(|_| AnnouncementError::InvalidSignatureEncoding)?;
        if sig_bytes.len() != ED25519_SIGNATURE_LEN {
            return Err(AnnouncementError::InvalidSignatureEncoding);
        }
        let mut hex = String::with_capacity(ED25519_SIGNATURE_LEN * 2);
        for b in sig_bytes {
            let _ = write!(&mut hex, "{b:02x}");
        }
        Ok(hex)
    }
}

fn clear_bytes(buf: &mut [u8]) {
    buf.fill(0);
    compiler_fence(Ordering::SeqCst);
}

/// Validates that `topic_id` has the exact format `"swarmoo-<32 lowercase hex chars>"`.
pub fn is_valid_topic_id(topic_id: &str) -> bool {
    let Some(hex) = topic_id.strip_prefix(TOPIC_ID_PREFIX) else {
        return false;
    };
    hex.len() == TOPIC_RANDOM_BYTES * 2
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
    }
    true
}

/// Validates and normalizes a tunnel URL into canonical `"https://<lowercase-host>:443"` form.
pub fn normalize_tunnel_https_url(raw: &str) -> Result<String, AnnouncementError> {
    let invalid = |reason: &str| AnnouncementError::InvalidTunnelUrl {
        url: raw.to_string(),
        reason: reason.to_string(),
    };

    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("empty or contains whitespace/control characters"));
    }

    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(invalid("missing scheme separator '://'"));
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(invalid("scheme must be https"));
    }

    let authority = if let Some((auth, path)) = rest.split_once('/') {
        if !path.is_empty() {
            return Err(invalid("path must be empty or '/'"));
        }
        auth
    } else {
        rest
    };

    if authority.contains('?') || authority.contains('#') {
        return Err(invalid("query string and fragment are not permitted"));
    }
    if authority.contains('@') {
        return Err(invalid("credentials are not permitted"));
    }
    if authority.contains('[') || authority.contains(']') {
        return Err(invalid("bracketed IPv6 literals are not permitted"));
    }

    let host = match authority.split_once(':') {
        None => authority,
        Some((h, port)) => {
            if port != "443" {
                return Err(invalid("port must be 443 when specified"));
            }
            h
        }
    };

    let host_lower = host.to_ascii_lowercase();
    if !is_valid_hostname(&host_lower) {
        return Err(invalid("invalid hostname"));
    }

    Ok(format!("https://{host_lower}:443"))
}

/// Builds the canonical UTF-8 message signed by Ed25519 for a bookmark announcement.
pub fn canonical_announcement_payload(topic: &str, url: &str, ts: u64, exp: u64) -> String {
    format!("{ANNOUNCEMENT_DOMAIN}\n{topic}\n{url}\n{ts}\n{exp}")
}

impl BookmarkIdentity {
    /// Generates a fresh cryptographically random `BookmarkIdentity`.
    pub fn generate() -> Result<Self, AnnouncementError> {
        let mut topic_bytes = [0u8; TOPIC_RANDOM_BYTES];
        getrandom::fill(&mut topic_bytes)
            .map_err(|e| AnnouncementError::RandomFailure(e.to_string()))?;

        let mut topic_id = String::with_capacity(TOPIC_ID_PREFIX.len() + TOPIC_RANDOM_BYTES * 2);
        topic_id.push_str(TOPIC_ID_PREFIX);
        for b in topic_bytes {
            let _ = write!(&mut topic_id, "{b:02x}");
        }

        let mut seed = [0u8; ED25519_SEED_LEN];
        getrandom::fill(&mut seed).map_err(|e| AnnouncementError::RandomFailure(e.to_string()))?;
        let keypair_res =
            Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| AnnouncementError::InvalidSeed);
        let seed_b64 = URL_SAFE_NO_PAD.encode(seed);
        clear_bytes(&mut seed);
        let keypair = keypair_res?;
        let public_key_b64 = URL_SAFE_NO_PAD.encode(keypair.public_key().as_ref());

        Ok(Self {
            topic_id,
            ed25519_seed_b64: seed_b64,
            ed25519_public_key_b64: public_key_b64,
        })
    }

    fn decode_seed(&self) -> Result<[u8; ED25519_SEED_LEN], AnnouncementError> {
        let mut decoded = URL_SAFE_NO_PAD
            .decode(self.ed25519_seed_b64.as_bytes())
            .map_err(|_| AnnouncementError::InvalidSeed)?;
        if decoded.len() != ED25519_SEED_LEN {
            clear_bytes(&mut decoded);
            return Err(AnnouncementError::InvalidSeed);
        }
        let mut seed = [0u8; ED25519_SEED_LEN];
        seed.copy_from_slice(&decoded);
        clear_bytes(&mut decoded);
        Ok(seed)
    }

    /// Validates `topic_id`, decodes the seed and public key, and verifies in constant time
    /// that the derived public key matches `ed25519_public_key_b64`.
    pub fn validate(&self) -> Result<(), AnnouncementError> {
        if !is_valid_topic_id(&self.topic_id) {
            return Err(AnnouncementError::InvalidTopicId(self.topic_id.clone()));
        }

        let expected_pk = URL_SAFE_NO_PAD
            .decode(self.ed25519_public_key_b64.as_bytes())
            .map_err(|_| AnnouncementError::InvalidPublicKey)?;
        if expected_pk.len() != ED25519_PUBLIC_KEY_LEN {
            return Err(AnnouncementError::InvalidPublicKey);
        }

        let mut seed = self.decode_seed()?;
        let keypair_res = Ed25519KeyPair::from_seed_unchecked(&seed);
        clear_bytes(&mut seed);
        let keypair = keypair_res.map_err(|_| AnnouncementError::InvalidSeed)?;

        if !bool::from(keypair.public_key().as_ref().ct_eq(&expected_pk)) {
            return Err(AnnouncementError::PublicKeyMismatch);
        }
        Ok(())
    }

    /// Signs a tunnel bookmark announcement valid for [`SIGNED_RECORD_TTL_SECS`] seconds.
    pub fn sign_announcement(
        &self,
        url: &str,
        now_unix_secs: u64,
    ) -> Result<SignedBookmarkAnnouncement, AnnouncementError> {
        if !is_valid_topic_id(&self.topic_id) {
            return Err(AnnouncementError::InvalidTopicId(self.topic_id.clone()));
        }
        let normalized_url = normalize_tunnel_https_url(url)?;
        let exp = now_unix_secs.saturating_add(SIGNED_RECORD_TTL_SECS);
        let payload =
            canonical_announcement_payload(&self.topic_id, &normalized_url, now_unix_secs, exp);

        let mut seed = self.decode_seed()?;
        let keypair_res = Ed25519KeyPair::from_seed_unchecked(&seed);
        clear_bytes(&mut seed);
        let keypair = keypair_res.map_err(|_| AnnouncementError::InvalidSeed)?;

        let expected_pk = URL_SAFE_NO_PAD
            .decode(self.ed25519_public_key_b64.as_bytes())
            .map_err(|_| AnnouncementError::InvalidPublicKey)?;
        if expected_pk.len() != ED25519_PUBLIC_KEY_LEN
            || !bool::from(keypair.public_key().as_ref().ct_eq(&expected_pk))
        {
            return Err(AnnouncementError::PublicKeyMismatch);
        }

        let sig = keypair.sign(payload.as_bytes());
        Ok(SignedBookmarkAnnouncement {
            v: ANNOUNCEMENT_VERSION,
            topic: self.topic_id.clone(),
            url: normalized_url,
            ts: now_unix_secs,
            exp,
            sig: URL_SAFE_NO_PAD.encode(sig.as_ref()),
        })
    }
}

/// Verifies schema, topic, canonical HTTPS URL, expiry/clock skew, and Ed25519 signature.
///
/// On success, returns the verified normalized URL (`"https://<host>:443"`).
pub fn verify_announcement(
    announcement: &SignedBookmarkAnnouncement,
    expected_topic: &str,
    expected_public_key_b64: &str,
    now_unix_secs: u64,
) -> Result<String, AnnouncementError> {
    if announcement.v != ANNOUNCEMENT_VERSION {
        return Err(AnnouncementError::UnsupportedVersion(announcement.v));
    }
    if !is_valid_topic_id(expected_topic) {
        return Err(AnnouncementError::InvalidTopicId(expected_topic.to_string()));
    }
    if announcement.topic != expected_topic {
        return Err(AnnouncementError::TopicMismatch {
            expected: expected_topic.to_string(),
            actual: announcement.topic.clone(),
        });
    }

    let normalized_url = normalize_tunnel_https_url(&announcement.url)?;
    if normalized_url != announcement.url {
        return Err(AnnouncementError::InvalidTunnelUrl {
            url: announcement.url.clone(),
            reason: "URL is not in canonical 'https://<lowercase-host>:443' form".to_string(),
        });
    }

    if announcement.exp < announcement.ts
        || announcement.ts > now_unix_secs.saturating_add(ANNOUNCEMENT_TS_FUTURE_SKEW_SECS)
    {
        return Err(AnnouncementError::InvalidTimestamp {
            ts: announcement.ts,
            exp: announcement.exp,
            now: now_unix_secs,
        });
    }
    if announcement.exp.saturating_add(ANNOUNCEMENT_EXP_SKEW_SECS) < now_unix_secs {
        return Err(AnnouncementError::Expired {
            exp: announcement.exp,
            now: now_unix_secs,
        });
    }

    let pubkey_bytes = URL_SAFE_NO_PAD
        .decode(expected_public_key_b64.as_bytes())
        .map_err(|_| AnnouncementError::InvalidPublicKey)?;
    if pubkey_bytes.len() != ED25519_PUBLIC_KEY_LEN {
        return Err(AnnouncementError::InvalidPublicKey);
    }

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(announcement.sig.as_bytes())
        .map_err(|_| AnnouncementError::InvalidSignatureEncoding)?;
    if sig_bytes.len() != ED25519_SIGNATURE_LEN {
        return Err(AnnouncementError::InvalidSignatureEncoding);
    }

    let payload = announcement.canonical_payload();
    UnparsedPublicKey::new(&ED25519, &pubkey_bytes)
        .verify(payload.as_bytes(), &sig_bytes)
        .map_err(|_| AnnouncementError::SignatureVerificationFailed)?;

    Ok(normalized_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bookmark_announcement_sign_verify_and_reject_tampering() {
        let now = 1_797_098_400u64;
        let id = BookmarkIdentity::generate().expect("generate identity");
        id.validate().expect("identity validates");
        assert!(is_valid_topic_id(&id.topic_id));

        let dbg = format!("{id:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains(&id.ed25519_seed_b64));

        let ann = id
            .sign_announcement("https://My-Tunnel.TryCloudflare.com/", now)
            .expect("sign announcement");
        assert_eq!(ann.url, "https://my-tunnel.trycloudflare.com:443");
        assert_eq!(ann.exp, now + SIGNED_RECORD_TTL_SECS);
        let hex = ann.signature_hex().expect("signature hex");
        assert_eq!(hex.len(), 128);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));

        let verified = verify_announcement(&ann, &id.topic_id, &id.ed25519_public_key_b64, now + 10)
            .expect("valid signature verifies");
        assert_eq!(verified, "https://my-tunnel.trycloudflare.com:443");

        // Tampered URL rejected
        let mut tampered_url = ann.clone();
        tampered_url.url = "https://evil.trycloudflare.com:443".to_string();
        assert_eq!(
            verify_announcement(
                &tampered_url,
                &id.topic_id,
                &id.ed25519_public_key_b64,
                now + 10
            ),
            Err(AnnouncementError::SignatureVerificationFailed)
        );

        // Wrong public key rejected
        let other = BookmarkIdentity::generate().expect("other identity");
        assert_eq!(
            verify_announcement(&ann, &id.topic_id, &other.ed25519_public_key_b64, now + 10),
            Err(AnnouncementError::SignatureVerificationFailed)
        );

        // Corrupted signature rejected
        let mut bad_sig = ann.clone();
        bad_sig.sig = "AAAA".to_string();
        assert_eq!(
            verify_announcement(&bad_sig, &id.topic_id, &id.ed25519_public_key_b64, now + 10),
            Err(AnnouncementError::InvalidSignatureEncoding)
        );

        // Expired announcement rejected
        assert!(matches!(
            verify_announcement(
                &ann,
                &id.topic_id,
                &id.ed25519_public_key_b64,
                ann.exp + ANNOUNCEMENT_EXP_SKEW_SECS + 1
            ),
            Err(AnnouncementError::Expired { .. })
        ));
    }

    #[test]
    fn test_normalize_tunnel_https_url_rejects_insecure_and_invalid_urls() {
        assert!(normalize_tunnel_https_url("http://demo.trycloudflare.com").is_err());
        assert!(normalize_tunnel_https_url("https://user:pw@demo.trycloudflare.com").is_err());
        assert!(normalize_tunnel_https_url("https://demo.trycloudflare.com/admin").is_err());
        assert!(normalize_tunnel_https_url("https://demo.trycloudflare.com:8443").is_err());
        assert_eq!(
            normalize_tunnel_https_url("HTTPS://Demo.TryCloudflare.com").unwrap(),
            "https://demo.trycloudflare.com:443"
        );
    }
}
