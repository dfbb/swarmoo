pub mod delivery;
pub mod detect;
pub mod profile;

pub use delivery::{CTRL_C_BYTE, DeliveryPlan, SUBMIT_DELAY, plan_injection};
pub use detect::{
    EngineManifest, ManifestRule, RuleSource, StateDetector, load_embedded_manifest,
};
pub use profile::{
    AdapterError, CliCapabilities, LaunchPlan, ProfileSpec, build_launch_plan,
    is_bare_profile_default,
};
