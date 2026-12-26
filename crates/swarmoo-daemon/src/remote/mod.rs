pub mod actor;
pub mod auth;
pub mod http;
pub mod protocol;
pub mod web_assets;

pub use actor::RemoteActor;
pub use auth::{AUTH_COOKIE_NAME, SESSION_TTL_SECS, SessionAuth};
pub use protocol::{
    WS_TAG_PTY_INPUT, WS_TAG_PTY_OUTPUT, WS_TAG_PTY_SNAPSHOT, WsClientMsg, WsServerMsg,
};
pub use web_assets::{AssetResponse, serve_embedded_asset};
