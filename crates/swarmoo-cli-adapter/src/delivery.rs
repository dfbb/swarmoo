use std::time::Duration;

use swarmoo_core::BotState;
use swarmoo_vt::encode_paste;

pub const SUBMIT_DELAY: Duration = Duration::from_millis(300);
pub const CTRL_C_BYTE: [u8; 1] = [0x03];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryPlan {
    DeferredWaitingHuman,
    DeferredBusy,
    Ready {
        paste_bytes: Vec<u8>,
        submit_delay: Duration,
        submit_bytes: Vec<u8>,
    },
}

/// Returns whether a live session in `state` can safely accept a new PTY prompt
/// without corrupting an active turn or interrupting a human approval modal.
pub const fn is_state_deliverable(state: BotState) -> bool {
    matches!(state, BotState::Idle | BotState::Done | BotState::Error)
}

pub fn plan_injection(state: BotState, text: &str) -> DeliveryPlan {
    if state == BotState::WaitingHuman {
        return DeliveryPlan::DeferredWaitingHuman;
    }
    if !is_state_deliverable(state) {
        return DeliveryPlan::DeferredBusy;
    }
    DeliveryPlan::Ready {
        paste_bytes: encode_paste(text),
        submit_delay: SUBMIT_DELAY,
        submit_bytes: b"\r".to_vec(),
    }
}
