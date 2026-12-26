//! Shared binary + JSON WebSocket protocol for Remote PTY & Global User Inbox drawer.

use serde::{Deserialize, Serialize};
use swarmoo_core::{Bot, BotState, InboxItem};

/// Binary WS frame tag: server -> client raw VT replay bytes for the attached Bot.
pub const WS_TAG_PTY_SNAPSHOT: u8 = 0x01;
/// Binary WS frame tag: server -> client raw VT output delta bytes for the attached Bot.
pub const WS_TAG_PTY_OUTPUT: u8 = 0x02;
/// Binary WS frame tag: client -> server raw PTY input bytes (incl. `0x03` Ctrl+C).
pub const WS_TAG_PTY_INPUT: u8 = 0x03;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMsg {
    ListBots,
    PtyAttach {
        bot_id: String,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    PtyResize {
        bot_id: String,
        cols: u16,
        rows: u16,
    },
    PtyInput {
        bot_id: String,
        text: String,
    },
    InboxList,
    InboxResolve {
        item_id: String,
        approved: bool,
        #[serde(default)]
        note: Option<String>,
    },
}

fn default_cols() -> u16 {
    120
}

fn default_rows() -> u16 {
    36
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMsg {
    Bots {
        bots: Vec<Bot>,
    },
    PtyAttached {
        bot_id: String,
        cols: u16,
        rows: u16,
    },
    BotState {
        bot_id: String,
        state: BotState,
    },
    InboxItems {
        items: Vec<InboxItem>,
    },
    InboxUpdated {
        item_id: String,
        scope: String,
        items: Vec<InboxItem>,
    },
    InboxResolved {
        item_id: String,
        approved: bool,
    },
    Error {
        message: String,
    },
}
