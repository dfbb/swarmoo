use std::time::Duration;

use swarmoo_core::BotState;
use swarmoo_vt::encode_paste;

pub const SUBMIT_DELAY: Duration = Duration::from_millis(300);
pub const CTRL_C_BYTE: [u8; 1] = [0x03];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryPlan {
    DeferredWaitingHuman,
    Ready {
        paste_bytes: Vec<u8>,
        submit_delay: Duration,
        submit_bytes: Vec<u8>,
    },
}

pub fn plan_injection(state: BotState, text: &str) -> DeliveryPlan {
    if state == BotState::WaitingHuman {
        return DeliveryPlan::DeferredWaitingHuman;
    }
    DeliveryPlan::Ready {
        paste_bytes: encode_paste(text),
        submit_delay: SUBMIT_DELAY,
        submit_bytes: b"\r".to_vec(),
    }
}
