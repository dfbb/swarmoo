pub mod delivery;
pub mod detect;
pub mod headless;
pub mod profile;
pub mod prompt;

pub use delivery::{
    CTRL_C_BYTE, DeliveryPlan, SUBMIT_DELAY, is_state_deliverable, plan_injection,
};
pub use detect::{
    EngineManifest, ManifestRule, RuleSource, StateDetector, load_embedded_manifest,
};
pub use headless::{
    WorkerLaunchPlan, WorkerLaunchSpec, WorkerStreamEvent, build_worker_launch_plan,
    parse_stream_json_line,
};
pub use profile::{
    AdapterError, CliCapabilities, LaunchPlan, ProfileSpec, build_launch_plan,
    is_bare_profile_default,
};
pub use prompt::{
    PromptTracker, PromptTransition, RESOLVE_FLICKER_COOLDOWN, capture_waiting_human_tail,
    has_active_choice_chrome, has_yn_prompt, modal_anchor, selector_on_no,
};
