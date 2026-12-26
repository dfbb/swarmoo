use std::io;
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

pub fn inject_with_sleep<W, S>(
    state: BotState,
    text: &str,
    mut write_fn: W,
    mut sleep_fn: S,
) -> io::Result<bool>
where
    W: FnMut(&[u8]) -> io::Result<()>,
    S: FnMut(Duration),
{
    match plan_injection(state, text) {
        DeliveryPlan::DeferredWaitingHuman => Ok(false),
        DeliveryPlan::Ready {
            paste_bytes,
            submit_delay,
            submit_bytes,
        } => {
            write_fn(&paste_bytes)?;
            sleep_fn(submit_delay);
            write_fn(&submit_bytes)?;
            Ok(true)
        }
    }
}

pub fn inject_with_delay<W>(state: BotState, text: &str, write_fn: W) -> io::Result<bool>
where
    W: FnMut(&[u8]) -> io::Result<()>,
{
    inject_with_sleep(state, text, write_fn, std::thread::sleep)
}
