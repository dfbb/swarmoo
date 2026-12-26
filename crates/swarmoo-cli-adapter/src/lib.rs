pub mod delivery;
pub mod detect;
pub mod profile;

pub use delivery::{
    CTRL_C_BYTE, DeliveryPlan, SUBMIT_DELAY, inject_with_delay, inject_with_sleep, plan_injection,
};
pub use detect::{
    EngineManifest, ManifestRule, RuleSource, StateDetector, load_embedded_manifest,
};
pub use profile::{
    AdapterError, LaunchPlan, ProfileSpec, build_launch_plan, is_bare_profile_default,
};
