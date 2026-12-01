use std::ffi::c_void;

pub const BRIDGE_VERSION: u32 = 3;

#[repr(C)]
pub struct MeasureBridge {
    pub data: *const c_void,
    pub calls: &'static MeasureCalls,
}

#[repr(C)]
pub struct MeasureCalls {
    pub read_string: unsafe extern "system" fn(
        *const c_void,
        *const u16,
        *const u16,
        *const u16,
        i32,
    ) -> *const u16,
    pub read_formula: unsafe extern "system" fn(*const c_void, *const u16, *const u16, f64) -> f64,
    pub replace: unsafe extern "system" fn(*const c_void, *const u16) -> *const u16,
    pub absolute: unsafe extern "system" fn(*const c_void, *const u16) -> *const u16,
    pub get: unsafe extern "system" fn(*const c_void, i32) -> *const c_void,
}

#[repr(C)]
pub struct SkinBridge {
    pub data: *const c_void,
    pub execute: unsafe extern "system" fn(*const c_void, *const u16),
}

pub type LegacyCommand = unsafe extern "C" fn(*const u16, *const u16) -> *const u16;
