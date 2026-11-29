use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::core::{GUID, HRESULT};
use windows_sys::w;

const CLSID_CLR_META_HOST: GUID = GUID::from_u128(0x9280188d_0e8e_4867_b30c_7fa83884e8de);
const IID_CLR_META_HOST: GUID = GUID::from_u128(0xd332db9e_b9b3_4125_8207_a14884f53216);
const IID_CLR_RUNTIME_INFO: GUID = GUID::from_u128(0xbd39d1d2_ba2f_486a_89b0_b4b0cb466891);
const CLSID_COR_RUNTIME_HOST: GUID = GUID::from_u128(0xcb2f6723_ab3a_11d2_9c40_00c04fa30a3e);
const IID_COR_RUNTIME_HOST: GUID = GUID::from_u128(0xcb2f6722_ab3a_11d2_9c40_00c04fa30a3e);
const IID_GC_HOST: GUID = GUID::from_u128(0xfac34f6e_0dcd_47b5_8021_531bc5ecca63);

type Instance = *mut c_void;
type OutInstance = *mut Instance;
type CreateInstance = unsafe extern "system" fn(*const GUID, *const GUID, OutInstance) -> HRESULT;

// These COM vtable prefixes follow the Windows SDK's metahost.h and mscoree.h.
#[repr(C)]
struct Unknown {
    query_interface: unsafe extern "system" fn(Instance, *const GUID, OutInstance) -> HRESULT,
    _add_ref: usize,
    release: unsafe extern "system" fn(Instance) -> u32,
}

#[repr(C)]
struct MetaHost {
    unknown: Unknown,
    get_runtime:
        unsafe extern "system" fn(Instance, *const u16, *const GUID, OutInstance) -> HRESULT,
}

#[repr(C)]
struct RuntimeInfo {
    unknown: Unknown,
    _get_version_string: usize,
    _get_runtime_directory: usize,
    _is_loaded: usize,
    _load_error_string: usize,
    _load_library: usize,
    _get_proc_address: usize,
    get_interface:
        unsafe extern "system" fn(Instance, *const GUID, *const GUID, OutInstance) -> HRESULT,
    _is_loadable: usize,
    _set_default_startup_flags: usize,
    _get_default_startup_flags: usize,
    _bind_as_legacy_v2_runtime: usize,
    is_started: unsafe extern "system" fn(Instance, *mut i32, *mut u32) -> HRESULT,
}

#[repr(C)]
struct GcHost {
    unknown: Unknown,
    _set_gc_startup_limits: usize,
    collect: unsafe extern "system" fn(Instance, i32) -> HRESULT,
}

struct Interface(NonNull<c_void>);

impl Interface {
    fn receive(call: impl FnOnce(OutInstance) -> HRESULT) -> Option<Self> {
        let mut instance = null_mut();
        (call(&mut instance) >= 0).then_some(())?;
        NonNull::new(instance).map(Self)
    }

    fn as_ptr(&self) -> Instance {
        self.0.as_ptr()
    }

    unsafe fn table<V>(&self) -> &V {
        // SAFETY: The caller chooses the SDK vtable for this owned COM interface.
        unsafe { &**self.0.as_ptr().cast::<*const V>() }
    }
}

impl Drop for Interface {
    fn drop(&mut self) {
        // SAFETY: A successful COM out parameter holds a reference, and each table starts with IUnknown.
        unsafe { (self.table::<Unknown>().release)(self.as_ptr()) };
    }
}

/// Requests finalization of unreachable plugin objects in an already running .NET Framework CLR.
pub(crate) fn collect_if_running() {
    let _ = collect_in_framework();
}

fn collect_in_framework() -> Option<()> {
    // SAFETY: All interfaces are acquired using the matching SDK GUIDs, retained until their
    // last use, and released by Interface. Library lookups only borrow loaded system modules.
    unsafe {
        if GetModuleHandleW(w!("clr.dll")).is_null() {
            return None;
        }
        let shim = NonNull::new(GetModuleHandleW(w!("mscoree.dll")))?;
        let address = GetProcAddress(shim.as_ptr(), c"CLRCreateInstance".as_ptr().cast())?;
        let create: CreateInstance = std::mem::transmute(address);
        let meta = Interface::receive(|out| create(&CLSID_CLR_META_HOST, &IID_CLR_META_HOST, out))?;
        let runtime = Interface::receive(|out| {
            (meta.table::<MetaHost>().get_runtime)(
                meta.as_ptr(),
                w!("v4.0.30319"),
                &IID_CLR_RUNTIME_INFO,
                out,
            )
        })?;
        let mut started = 0;
        let mut startup_flags = 0;
        if (runtime.table::<RuntimeInfo>().is_started)(
            runtime.as_ptr(),
            &mut started,
            &mut startup_flags,
        ) < 0
            || started == 0
        {
            return None;
        }
        let host = Interface::receive(|out| {
            (runtime.table::<RuntimeInfo>().get_interface)(
                runtime.as_ptr(),
                &CLSID_COR_RUNTIME_HOST,
                &IID_COR_RUNTIME_HOST,
                out,
            )
        })?;
        // ICLRControl denies ICLRGCManager access for an already-started non-hosted CLR.
        // The SDK's IGCHost remains available from the existing legacy runtime host.
        let garbage_collector = Interface::receive(|out| {
            (host.table::<Unknown>().query_interface)(host.as_ptr(), &IID_GC_HOST, out)
        })?;
        // -1 includes all generations. The CLR finalizer thread disposes unreachable bitmaps.
        ((garbage_collector.table::<GcHost>().collect)(garbage_collector.as_ptr(), -1) >= 0)
            .then_some(())
    }
}
