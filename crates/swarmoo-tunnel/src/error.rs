//! Error classification for `swarmoo-tunnel`.

use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    #[error("tunnel provisioning HTTP {status}: {message}")]
    ProvisionHttpStatus {
        status: u16,
        message: String,
        retry_after: Option<Duration>,
        fatal: bool,
    },

    #[error("tunnel provisioning API error{}: {message}", code.map(|c| format!(" ({c})")).unwrap_or_default())]
    ProvisionApi { code: Option<i64>, message: String },

    #[error("invalid tunnel provisioning response: {0}")]
    ProvisionInvalidResponse(String),

    #[error("tunnel provisioning network error: {0}")]
    ProvisionNetwork(String),

    #[error("tunnel provisioning timed out")]
    ProvisionTimeout,

    #[error("edge discovery failed: {0}")]
    Discovery(String),

    #[error("public tunnel hostname {hostname} failed DNS readiness check: {detail}")]
    PublicDnsNotReady { hostname: String, detail: String },

    #[error("TLS configuration error: {0}")]
    TlsConfig(String),

    #[error("failed to bind local UDP socket: {0}")]
    UdpBind(String),

    #[error("QUIC connect failed: {0}")]
    QuicConnect(String),

    #[error("QUIC connection closed: {0}")]
    QuicConnection(String),

    #[error("Cap'n Proto codec error: {0}")]
    Capnp(String),

    #[error("RPC protocol error: {0}")]
    RpcProtocol(String),

    #[error("RPC remote exception: {0}")]
    RpcRemoteException(String),

    #[error("RPC aborted (type {error_type}): {reason}")]
    RpcAbort { reason: String, error_type: u16 },

    #[error("RPC call timed out")]
    RpcTimeout,

    #[error("edge reported duplicate connection (EDUPCONN)")]
    DuplicateConnection,

    #[error("edge rejected tunnel registration: {cause}")]
    RegistrationRejected {
        cause: String,
        retry_after: Option<Duration>,
        should_retry: bool,
    },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl TunnelError {
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            Self::TlsConfig(_)
                | Self::UdpBind(_)
                | Self::ProvisionHttpStatus { fatal: true, .. }
        )
    }

    pub fn is_duplicate_connection(&self) -> bool {
        matches!(self, Self::DuplicateConnection)
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::ProvisionHttpStatus { retry_after, .. } => *retry_after,
            Self::RegistrationRejected { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub fn is_permanent_registration_error(&self) -> bool {
        matches!(
            self,
            Self::RegistrationRejected {
                should_retry: false,
                ..
            }
        )
    }
}
