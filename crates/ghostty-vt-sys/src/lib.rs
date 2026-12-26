#![allow(non_camel_case_types, non_upper_case_globals)]

use core::ffi::c_int;

pub const SWARMOO_VT_BUILD_ID: &str = env!("SWARMOO_VT_BUILD_ID");
pub const HAS_LIBGHOSTTY_VT: bool = cfg!(has_libghostty_vt);

pub type GhosttyResult = c_int;
pub const GHOSTTY_SUCCESS: GhosttyResult = 0;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GhosttyColorRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

#[cfg(has_libghostty_vt)]
unsafe extern "C" {
    pub fn ghostty_version() -> *const core::ffi::c_char;
}
