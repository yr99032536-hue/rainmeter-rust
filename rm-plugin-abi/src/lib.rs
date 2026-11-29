#![allow(non_snake_case)]
#![expect(
    clippy::missing_safety_doc,
    reason = "The SDK exports share the host-pointer contract documented below"
)]

//! Implements the Rainmeter SDK entry points used by x64 plugins.
//! Every `rm` or `skin` must be a live handle from the matching host. Inbound strings must be
//! readable and NUL terminated. The DLL forwards callbacks without taking ownership of any handle.

mod abi;

use abi::{MeasureBridge, SkinBridge};
use std::ffi::c_void;
use std::io::Write;
use std::ptr::null;

#[unsafe(no_mangle)]
pub extern "system" fn RmRustBridgeVersion() -> u32 {
    abi::BRIDGE_VERSION
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmReadString(
    rm: *const MeasureBridge,
    option: *const u16,
    default: *const u16,
    replace: i32,
) -> *const u16 {
    // SAFETY: The handle and string pointers are borrowed only for the duration of this call.
    unsafe { RmReadStringFromSection(rm, null(), option, default, replace) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmReadStringFromSection(
    rm: *const MeasureBridge,
    section: *const u16,
    option: *const u16,
    default: *const u16,
    replace: i32,
) -> *const u16 {
    // SAFETY: The plugin received `rm` from the running host.
    unsafe {
        rm.as_ref().map_or(default, |rm| {
            (rm.calls.read_string)(rm.data, section, option, default, replace)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmReadFormula(
    rm: *const MeasureBridge,
    option: *const u16,
    default: f64,
) -> f64 {
    // SAFETY: The handle and string pointers are borrowed only for the duration of this call.
    unsafe { RmReadFormulaFromSection(rm, null(), option, default) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmReadFormulaFromSection(
    rm: *const MeasureBridge,
    section: *const u16,
    option: *const u16,
    default: f64,
) -> f64 {
    // SAFETY: The plugin received `rm` from the running host.
    unsafe {
        rm.as_ref().map_or(default, |rm| {
            (rm.calls.read_formula)(rm.data, section, option, default)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmReplaceVariables(
    rm: *const MeasureBridge,
    text: *const u16,
) -> *const u16 {
    // SAFETY: The plugin received `rm` from the running host.
    unsafe {
        rm.as_ref()
            .map_or(text, |rm| (rm.calls.replace)(rm.data, text))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmPathToAbsolute(
    rm: *const MeasureBridge,
    path: *const u16,
) -> *const u16 {
    // SAFETY: The plugin received `rm` from the running host.
    unsafe {
        rm.as_ref()
            .map_or(path, |rm| (rm.calls.absolute)(rm.data, path))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmGet(rm: *const MeasureBridge, kind: i32) -> *const c_void {
    // SAFETY: The plugin received `rm` from the running host.
    unsafe {
        rm.as_ref()
            .map_or(null(), |rm| (rm.calls.get)(rm.data, kind))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmExecute(skin: *const SkinBridge, command: *const u16) {
    // SAFETY: The plugin received `skin` through RmGet and retains it only while initialized.
    if let Some(skin) = unsafe { skin.as_ref() } {
        // SAFETY: The callback immediately copies the command into the running host.
        unsafe { (skin.execute)(skin.data, command) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn RmLog(_rm: *const MeasureBridge, level: i32, message: *const u16) {
    if level != 4 {
        // SAFETY: The plugin supplied a borrowed, NUL-terminated wide string.
        unsafe { log(message) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn LSLog(level: i32, _unused: *const u16, message: *const u16) -> i32 {
    if level != 4 {
        // SAFETY: The plugin supplied a borrowed, NUL-terminated wide string.
        unsafe { log(message) };
    }
    1
}

/// On Windows x64 the optional C varargs follow the three parameters already supplied in registers.
/// Preserve the format text even when the Rust bridge cannot decode its optional values.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RmLogF(rm: *mut c_void, level: i32, format: *const u16) {
    // SAFETY: The same incoming SDK pointers are valid for the duration of this call.
    unsafe { RmLog(rm.cast(), level, format) };
}

unsafe fn log(message: *const u16) {
    if message.is_null() {
        return;
    }
    let mut count = 0;
    // SAFETY: This export is called with a borrowed, NUL-terminated UTF-16 string.
    unsafe {
        while *message.add(count) != 0 {
            count += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(message, count));
        let _ = writeln!(std::io::stderr().lock(), "Rainmeter plugin: {text}");
    }
}
