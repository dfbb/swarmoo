//! Pure-Rust Cloudflare Quick Tunnel and Ed25519 bookmark announcement primitives.
//!
//! Built with 100% safe Rust (`#![forbid(unsafe_code)]`), zero external `cloudflared`
//! subprocess, zero build-time `capnp` CLI dependency, and zero SSH / `russh`.

#![forbid(unsafe_code)]

pub mod announcement;
pub mod api;
pub mod capnp_wire;
mod cloudflare_attempt;
pub mod discovery;
pub mod error;
pub mod quic;
pub mod rpc;
pub mod stream;
pub mod supervisor;

pub use announcement::{
    ANNOUNCEMENT_DOMAIN, ANNOUNCEMENT_EXP_SKEW_SECS, ANNOUNCEMENT_TS_FUTURE_SKEW_SECS,
    ANNOUNCEMENT_VERSION, AnnouncementError, BookmarkIdentity, SIGNED_RECORD_TTL_SECS,
    SignedBookmarkAnnouncement, TOPIC_ID_PREFIX, canonical_announcement_payload,
    is_valid_topic_id, normalize_tunnel_https_url, verify_announcement,
};

pub use api::{QuickTunnelCredentials, parse_quick_tunnel_response, provision_quick_tunnel};
pub use error::TunnelError;
pub use quic::QuicBidiStream;
pub use stream::{
    TunnelHttpRequest, TunnelHttpResponse, TunnelOrigin, TunnelWsDecision, TunnelWsRequest,
    TunnelWsUpgradeFn,
};
pub use supervisor::{
    DefaultTunnelBackend, QuickTunnelHandle, RemoteTunnelState, SupervisorTimings, TunnelBackend,
    TunnelEvent, TunnelLogEntry, TunnelLogLevel, TunnelStage, sanitize_log_message,
    spawn_quick_tunnel, spawn_quick_tunnel_with_backend,
};
