#[path = "../rm-plugin-abi/src/abi.rs"]
mod abi;
mod web_now_playing;

use abi::{BRIDGE_VERSION, MeasureBridge, MeasureCalls, SkinBridge};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, c_void};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::{Rc, Weak as RcWeak};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_APPLICATION_DIR,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW, WM_APP};
pub(crate) const PLUGIN_READY: u32 = WM_APP + 30;

type Options = HashMap<String, String>;
type Sections = HashMap<String, Options>;
type Initialize = unsafe extern "system" fn(*mut *mut c_void, *const MeasureBridge);
type Reload = unsafe extern "system" fn(*mut c_void, *const MeasureBridge, *mut f64);
type Update = unsafe extern "system" fn(*mut c_void) -> f64;
type GetString = unsafe extern "system" fn(*mut c_void) -> *const u16;
type Execute = unsafe extern "system" fn(*mut c_void, *const u16);
type Finalize = unsafe extern "system" fn(*mut c_void);

static DATA_FILE: OnceLock<PathBuf> = OnceLock::new();
static NEXT_ID: AtomicU32 = AtomicU32::new(0);

pub(crate) fn set_profile_path(profile: Option<&Path>) -> Result<(), String> {
    let profile = profile.map(Path::to_owned).unwrap_or_else(|| {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("Rainmeter/Rainmeter.ini")
    });
    let path = std::path::absolute(profile)
        .map_err(|e| e.to_string())?
        .with_extension("data");
    let _ = DATA_FILE.set(path);
    Ok(())
}

type SwapLegacy = unsafe extern "system" fn(*const MeasureBridge) -> *const MeasureBridge;
type OldInitialize = unsafe extern "C" fn(HMODULE, *const u16, *const u16, u32) -> u32;
type OldUpdate = unsafe extern "C" fn(u32) -> u32;
type OldUpdate2 = unsafe extern "C" fn(u32) -> f64;
type OldString = unsafe extern "C" fn(u32, u32) -> *const u16;
type OldExecute = unsafe extern "C" fn(*const u16, u32);
type OldFinalize = unsafe extern "C" fn(HMODULE, u32);

struct LegacyCallbacks {
    id: u32,
    swap: SwapLegacy,
    update: Option<OldUpdate>,
    update2: Option<OldUpdate2>,
    get_string: Option<OldString>,
    execute: Option<OldExecute>,
    finalize: Option<OldFinalize>,
}

impl LegacyCallbacks {
    fn with_parser<T>(&self, measure: &MeasureBridge, f: impl FnOnce() -> T) -> T {
        let previous = unsafe { (self.swap)(measure) };
        let result = f();
        unsafe { (self.swap)(previous) };
        result
    }
}
thread_local! {
    static BLUR_IMAGES_PENDING: Cell<bool> = const { Cell::new(false) };
}

/// EasyBlur leaves temporary wallpaper bitmaps to the CLR finalizer. Run after
/// the outermost callback so all the images from one load or action can be released together.
pub(crate) fn finish_blur_loads() {
    if BLUR_IMAGES_PENDING.get() {
        BLUR_IMAGES_PENDING.set(false);
        crate::managed_memory::collect_if_running();
    }
}

static LEGACY_SKINS: Mutex<Vec<Weak<LegacySkin>>> = Mutex::new(Vec::new());
pub(crate) struct LegacySkin {
    name: String,
    path: PathBuf,
    window: isize,
    variables: Mutex<Weak<Options>>,
    pending: Mutex<Vec<(String, String)>>,
    pending_changes: AtomicBool,
}
impl LegacySkin {
    pub(crate) fn register(
        window: HWND,
        folder: &Path,
        variables: &Arc<Options>,
    ) -> Option<Arc<Self>> {
        let entry = Arc::new(Self {
            name: variables.get("currentconfig")?.clone(),
            path: folder.join(variables.get("currentfile")?),
            window: window as isize,
            variables: Mutex::new(Arc::downgrade(variables)),
            pending: Mutex::default(),
            pending_changes: AtomicBool::new(false),
        });
        let mut registry = LEGACY_SKINS.lock().unwrap_or_else(|e| e.into_inner());
        registry.retain(|w| w.strong_count() != 0);
        registry.push(Arc::downgrade(&entry));
        Some(entry)
    }
    pub(crate) fn sync(&self, vars: &Arc<Options>) {
        *self.variables.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(vars);
    }
    pub(crate) fn drain(&self) -> Vec<(String, String)> {
        if !self.pending_changes.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()))
    }
}
unsafe extern "C" fn legacy_command(command: *const u16, data: *const u16) -> *const u16 {
    let command = unsafe { read_wide(command) }.to_ascii_lowercase();
    let data = unsafe { read_wide(data) };
    let registry = LEGACY_SKINS.lock().unwrap_or_else(|e| e.into_inner());
    if command == "getconfig" {
        let found = registry
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .find(|s| s.path.as_os_str().eq_ignore_ascii_case(&data));
        return output(found.map(|s| format!("\"{}\"", s.name)).unwrap_or_default());
    }
    let args = crate::skin::actions::arguments(&data);
    let skin = args.first().and_then(|config| {
        registry
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .find(|s| s.name.eq_ignore_ascii_case(config))
    });
    drop(registry);
    let result = match (command.as_str(), skin, args.as_slice()) {
        ("getwindow", Some(s), _) => (s.window as u32).to_string(),
        ("getvariable", Some(s), [_, key, ..]) => {
            let key = key.to_ascii_lowercase();
            let pending = s.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending
                .iter()
                .rev()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
                .or_else(|| {
                    s.variables
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .upgrade()
                        .and_then(|v| v.get(&key).cloned())
                })
                .unwrap_or_default()
        }
        ("getvariable", _, _) => String::new(),
        ("setvariable", Some(s), [_, key, value]) => {
            s.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((key.to_ascii_lowercase(), value.to_owned()));
            s.pending_changes.store(true, Ordering::Release);
            unsafe { PostMessageW(s.window as HWND, PLUGIN_READY, 0, 0) };
            "success".into()
        }
        ("getwindow" | "setvariable", _, _) => "error".into(),
        _ => "noop".into(),
    };
    output(result)
}

pub struct PluginHost {
    shared: Arc<HostSkin>,
    skin_bridge: Rc<SkinBridge>,
    dirs: Vec<PathBuf>,
    bridge_library: RefCell<Option<Rc<Module>>>,
    modules: RefCell<HashMap<PathBuf, Rc<Module>>>,
    use_windows_media: Cell<bool>,
}

struct HostSkin {
    path: PathBuf,
    folder: PathBuf,
    name: Vec<u16>,
    settings: Vec<u16>,
    sections: RwLock<Sections>,
    variables: RwLock<Options>,
    window: AtomicIsize,
    commands: Mutex<Vec<String>>,
    values: Mutex<HashMap<String, (f64, Option<String>)>>,
}

struct HostMeasure {
    name: Vec<u16>,
    key: String,
    shared: Arc<HostSkin>,
    skin_bridge: *const SkinBridge,
}

pub struct PluginMeasure(PluginBackend);

enum PluginBackend {
    Sdk(Box<SdkMeasure>),
    WindowsMedia {
        measure: web_now_playing::Measure,
        shared: Arc<HostSkin>,
        key: String,
    },
}

struct SdkMeasure {
    _plugin: Rc<Module>,
    _bridge_library: Rc<Module>,
    _skin_bridge: Rc<SkinBridge>,
    _measure_bridge: Box<MeasureBridge>,
    context: Box<HostMeasure>,
    data: *mut c_void,
    update: Option<Update>,
    get_string: Option<GetString>,
    execute: Option<Execute>,
    finalize: Option<Finalize>,
    easy_blur: bool,
    legacy: Option<LegacyCallbacks>,
    reload: Option<Reload>,
    dynamic: bool,
    pending_reload: bool,
    max: f64,
}

impl PluginHost {
    pub fn new(
        path: &Path,
        name: &str,
        sections: Sections,
        variables: Options,
        dirs: Vec<PathBuf>,
    ) -> Result<Self, String> {
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        let folder = path.parent().ok_or("Skin has no folder")?;
        let shared = Arc::new(HostSkin {
            folder: folder.to_path_buf(),
            name: wide(name),
            path: path.clone(),
            settings: wide(
                DATA_FILE
                    .get()
                    .cloned()
                    .unwrap_or_else(|| std::env::temp_dir().join("Rainmeter.data")),
            ),
            sections: RwLock::new(sections),
            variables: RwLock::new(variables),
            window: AtomicIsize::new(0),
            commands: Mutex::default(),
            values: Mutex::default(),
        });
        let skin_bridge = Rc::new(SkinBridge {
            data: Arc::as_ptr(&shared).cast(),
            execute: queue_command,
        });
        Ok(Self {
            shared,
            skin_bridge,
            dirs,
            bridge_library: RefCell::default(),
            modules: RefCell::default(),
            use_windows_media: Cell::default(),
        })
    }

    pub fn set_window(&self, window: HWND) {
        self.shared.window.store(window as isize, Ordering::Relaxed);
    }

    pub fn set_option(&self, section: &str, key: &str, value: &str) {
        let mut sections = self
            .shared
            .sections
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(options) = sections.get_mut(section) {
            if value.is_empty() {
                options.remove(key);
            } else {
                options.insert(key.to_owned(), value.to_owned());
            }
        }
    }

    pub fn set_variable(&self, key: &str, value: &str) {
        self.shared
            .variables
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_owned(), value.to_owned());
    }

    pub fn reset_options(&self, sections: Sections, variables: Options) {
        *self
            .shared
            .sections
            .write()
            .unwrap_or_else(|e| e.into_inner()) = sections;
        *self
            .shared
            .variables
            .write()
            .unwrap_or_else(|e| e.into_inner()) = variables;
    }
    pub fn loaded_modules(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = self.modules.borrow().keys().cloned().collect();
        paths.sort();
        paths
    }

    pub fn drain_commands(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .shared
                .commands
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    pub fn load(
        &self,
        plugin_name: &str,
        measure_name: &str,
        max: f64,
    ) -> Result<Option<PluginMeasure>, String> {
        if !cfg!(target_arch = "x86_64") {
            return Err("Rainmeter SDK plugin support requires Windows x64".into());
        }
        let name = Path::new(plugin_name);
        if !matches!(name.components().next(), Some(Component::Normal(_)))
            || name.components().count() != 1
            || plugin_name.contains(':')
        {
            return Err(format!("Plugin must be a DLL basename: {plugin_name:?}"));
        }
        let filename = if name.extension().is_none() {
            name.with_extension("dll")
        } else if name
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            name.to_path_buf()
        } else {
            return Err(format!("Unsupported plugin extension: {plugin_name:?}"));
        };
        let web_now_playing = filename
            .as_os_str()
            .eq_ignore_ascii_case("WebNowPlaying.dll");
        if web_now_playing && self.use_windows_media.get() {
            return Ok(self.windows_media_measure(measure_name));
        }
        let path = self.dirs.iter().find_map(|dir| {
            let file = dir.join(&filename);
            file.is_file().then_some(file)
        });
        if web_now_playing {
            let adapter = match &path {
                Some(_) => check_web_now_playing_listener(),
                None => Err("WebNowPlaying.dll was not found".into()),
            };
            if let Err(error) = adapter {
                eprintln!("{error}. Using the Windows media session if enabled.");
                self.use_windows_media.set(true);
                return Ok(self.windows_media_measure(measure_name));
            }
        }
        let path = path.ok_or_else(|| {
            format!(
                "Plugin {} was not found in the supplied plugin directories",
                filename.display()
            )
        })?;

        let bridge_library = self.bridge_library()?;
        let mut modules = self.modules.borrow_mut();
        let module = match modules.get(&path) {
            Some(module) => Rc::clone(module),
            None => {
                let module = Module::load_plugin(&path)?;
                modules.insert(path, Rc::clone(&module));
                module
            }
        };
        drop(modules);

        let context = Box::new(HostMeasure {
            name: wide(measure_name),
            key: measure_name.to_ascii_lowercase(),
            shared: Arc::clone(&self.shared),
            skin_bridge: Rc::as_ptr(&self.skin_bridge),
        });
        let measure_bridge = Box::new(MeasureBridge {
            data: (&*context as *const HostMeasure).cast(),
            calls: &MEASURE_CALLS,
        });
        // SAFETY: Rainmeter SDK callback names and x64 signatures are fixed by the SDK.
        unsafe {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let reload: Option<Reload> = module.function(c"Reload");
            let mut max = max;
            let mut data = id as usize as *mut c_void;
            let (update, get_string, execute, finalize, legacy) = if let Some(reload) = reload {
                if let Some(initialize) = module.function::<Initialize>(c"Initialize") {
                    initialize(&mut data, &*measure_bridge);
                }
                reload(data, &*measure_bridge, &mut max);
                (
                    module.function::<Update>(c"Update"),
                    module.function::<GetString>(c"GetString"),
                    module.function::<Execute>(c"ExecuteBang"),
                    module.function::<Finalize>(c"Finalize"),
                    None,
                )
            } else {
                let legacy = LegacyCallbacks {
                    id,
                    swap: bridge_library
                        .function(c"RmRustSwapLegacyMeasure")
                        .ok_or("Legacy plugin bridge entry missing")?,
                    update: module.function(c"Update"),
                    update2: module.function(c"Update2"),
                    get_string: module.function(c"GetString"),
                    execute: module.function(c"ExecuteBang"),
                    finalize: module.function(c"Finalize"),
                };
                let initialize = module.function::<OldInitialize>(c"Initialize");
                if initialize.is_none()
                    && legacy.update.is_none()
                    && legacy.update2.is_none()
                    && legacy.get_string.is_none()
                    && legacy.execute.is_none()
                {
                    return Err(format!("{plugin_name}: DLL has no Rainmeter entry points"));
                }
                if let Some(initialize) = initialize {
                    let ini = wide(&self.shared.path);
                    max = legacy.with_parser(&measure_bridge, || {
                        initialize(module.0, ini.as_ptr(), context.name.as_ptr(), id)
                    }) as f64;
                }
                (None, None, None, None, Some(legacy))
            };
            let easy_blur = filename.as_os_str().eq_ignore_ascii_case("EasyBlur.dll");
            if easy_blur {
                BLUR_IMAGES_PENDING.set(true);
            }
            Ok(Some(PluginMeasure(PluginBackend::Sdk(Box::new(
                SdkMeasure {
                    _plugin: module,
                    _bridge_library: bridge_library,
                    _skin_bridge: Rc::clone(&self.skin_bridge),
                    _measure_bridge: measure_bridge,
                    context,
                    data,
                    update,
                    get_string,
                    execute,
                    finalize,
                    easy_blur,
                    legacy,
                    reload,
                    dynamic: self.shared.option(
                        &measure_name.to_ascii_lowercase(),
                        "dynamicvariables",
                        "0",
                        true,
                    ) != "0",
                    pending_reload: false,
                    max,
                },
            )))))
        }
    }

    fn windows_media_measure(&self, name: &str) -> Option<PluginMeasure> {
        if std::env::var_os("LOCALAPPDATA").is_some_and(|folder| {
            Path::new(&folder)
                .join("WebNowPlaying/disable_native_apis")
                .exists()
        }) {
            return None;
        }
        let key = name.to_ascii_lowercase();
        let option = |name: &str| self.shared.option(&key, name, "", false);
        let measure = web_now_playing::Measure::new(
            &option("playertype"),
            &option("defaultpath"),
            &self.shared.folder,
        );
        Some(PluginMeasure(PluginBackend::WindowsMedia {
            measure,
            shared: Arc::clone(&self.shared),
            key,
        }))
    }

    fn bridge_library(&self) -> Result<Rc<Module>, String> {
        let mut cached = self.bridge_library.borrow_mut();
        if let Some(module) = &*cached {
            return Ok(Rc::clone(module));
        }
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        let dll = exe.with_file_name("Rainmeter.dll");
        let module = Rc::new(Module::load(&dll)?);
        // SAFETY: This Rust-only export identifies and versions the host ABI callback table.
        let version = unsafe {
            module
                .function::<unsafe extern "system" fn() -> u32>(c"RmRustBridgeVersion")
                .map(|version| version())
        };
        if version != Some(BRIDGE_VERSION) {
            return Err(format!(
                "{} is not the compatible Rainmeter Rust SDK bridge",
                dll.display()
            ));
        }
        unsafe {
            let register = module
                .function::<unsafe extern "system" fn(abi::LegacyCommand)>(
                    c"RmRustSetLegacyCommand",
                )
                .ok_or("Legacy command bridge missing")?;
            register(legacy_command);
            let set = module
                .function::<unsafe extern "system" fn(*const u16, usize)>(c"RmRustSetSettingsFile")
                .ok_or("SDK settings-file entry missing")?;
            set(self.shared.settings.as_ptr(), self.shared.settings.len());
        }
        *cached = Some(Rc::clone(&module));
        Ok(module)
    }
}

fn check_web_now_playing_listener() -> Result<(), String> {
    let name = wide("WebNowPlaying.dll");
    // SAFETY: The name is NUL-terminated. A non-null handle here refers to this process only.
    let loaded_here = unsafe { !GetModuleHandleW(name.as_ptr()).is_null() };
    let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, 8974));
    if loaded_here {
        return Ok(());
    }
    // A Windows port exclusion blocks binding without accepting TCP connections.
    TcpListener::bind(endpoint)
        .map(drop)
        .map_err(|error| format!("WebNowPlaying cannot use its extension port {endpoint}: {error}"))
}

impl PluginMeasure {
    pub fn options_changed(&mut self) {
        match &mut self.0 {
            PluginBackend::Sdk(sdk) => {
                sdk.pending_reload = sdk.reload.is_some();
                sdk.dynamic = sdk.context.option("", "dynamicvariables", "0", true) != "0";
            }
            PluginBackend::WindowsMedia {
                measure,
                shared,
                key,
            } => {
                *measure = web_now_playing::Measure::new(
                    &shared.option(key, "playertype", "", true),
                    &shared.option(key, "defaultpath", "", true),
                    &shared.folder,
                );
            }
        }
    }
    pub fn max(&self) -> f64 {
        match &self.0 {
            PluginBackend::Sdk(measure) => measure.max,
            PluginBackend::WindowsMedia { measure, .. } => measure.max(),
        }
    }

    pub fn update(&mut self) -> (f64, Option<String>) {
        let (reading, shared, key) = match &mut self.0 {
            PluginBackend::Sdk(measure) => {
                let reading = measure.update();
                (reading, &measure.context.shared, &measure.context.key)
            }
            PluginBackend::WindowsMedia {
                measure,
                shared,
                key,
            } => (measure.update(), &*shared, &*key),
        };
        let mut values = shared
            .values
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = values.get_mut(key) {
            previous.clone_from(&reading);
        } else {
            values.insert(key.clone(), reading.clone());
        }
        reading
    }

    pub fn execute(&mut self, command: &str) {
        match &mut self.0 {
            PluginBackend::Sdk(measure) => measure.execute(command),
            PluginBackend::WindowsMedia { measure, .. } => measure.execute(command),
        }
    }
}

impl SdkMeasure {
    fn update(&mut self) -> (f64, Option<String>) {
        // SAFETY: The plugin callbacks and data remain valid until Finalize in Drop.
        unsafe {
            if let Some(legacy) = &self.legacy {
                return legacy.with_parser(&self._measure_bridge, || {
                    let value = if let Some(update) = legacy.update {
                        update(legacy.id) as f64
                    } else {
                        legacy.update2.map_or(0., |f| f(legacy.id))
                    };
                    let text = legacy.get_string.and_then(|f| {
                        let p = f(legacy.id, 0);
                        (!p.is_null()).then(|| read_wide(p))
                    });
                    (value, text)
                });
            }
            if (self.pending_reload || self.dynamic)
                && let Some(reload) = self.reload
            {
                self.pending_reload = false;
                reload(self.data, &*self._measure_bridge, &mut self.max);
            }
            let value = self.update.map_or(0.0, |update| update(self.data));
            let string = self.get_string.and_then(|get_string| {
                let text = get_string(self.data);
                (!text.is_null()).then(|| read_wide(text))
            });
            (value, string)
        }
    }

    fn execute(&mut self, command: &str) {
        if let Some(legacy) = &self.legacy {
            if let Some(execute) = legacy.execute {
                let command = wide(command);
                legacy.with_parser(&self._measure_bridge, || unsafe {
                    execute(command.as_ptr(), legacy.id)
                });
            }
        } else if let Some(execute) = self.execute {
            let wide_command = wide(command);
            // SAFETY: `data` is initialized by the plugin and its command is a borrowed UTF-16 string.
            unsafe { execute(self.data, wide_command.as_ptr()) };
            if self.easy_blur && command == "!ReloadBlur" {
                BLUR_IMAGES_PENDING.set(true);
            }
        }
    }
}

impl Drop for SdkMeasure {
    fn drop(&mut self) {
        if let Some(legacy) = &self.legacy {
            if let Some(finalize) = legacy.finalize {
                legacy.with_parser(&self._measure_bridge, || unsafe {
                    finalize(self._plugin.0, legacy.id)
                });
            }
        } else if let Some(finalize) = self.finalize {
            // SAFETY: Finalize runs once while the DLL, SDK tables and context are still live.
            unsafe { finalize(self.data) };
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PluginFile {
    volume: u32,
    index: (u32, u32),
    size: (u32, u32),
    written: (u32, u32),
}

impl PluginFile {
    fn read(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut info = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
        // SAFETY: The file handle is valid while the owner is live and info accepts the result.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(format!(
                "{}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self {
            volume: info.dwVolumeSerialNumber,
            index: (info.nFileIndexHigh, info.nFileIndexLow),
            size: (info.nFileSizeHigh, info.nFileSizeLow),
            written: (
                info.ftLastWriteTime.dwHighDateTime,
                info.ftLastWriteTime.dwLowDateTime,
            ),
        })
    }
}

struct TemporaryDll(PathBuf);

impl TemporaryDll {
    fn link(path: &Path) -> Result<Self, String> {
        static NEXT_DLL: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT_DLL.fetch_add(1, Ordering::Relaxed);
            let alias =
                path.with_file_name(format!(".rainmeter-plugin-{}-{id}.dll", std::process::id()));
            match std::fs::hard_link(path, &alias) {
                Ok(()) => return Ok(Self(alias)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!(
                        "Could not stage updated plugin {}: {error}",
                        path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for TemporaryDll {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct PluginImage {
    file: PluginFile,
    module: RcWeak<Module>,
}

thread_local! {
    static PLUGIN_IMAGES: RefCell<HashMap<PathBuf, Vec<PluginImage>>> = RefCell::new(HashMap::new());
}

struct Module(HMODULE, Option<TemporaryDll>);

impl Module {
    fn load_plugin(path: &Path) -> Result<Rc<Self>, String> {
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        let file = PluginFile::read(&path)?;
        let (loaded, overlaps) = PLUGIN_IMAGES.with_borrow_mut(|images| {
            images.retain(|_, versions| {
                versions.retain(|image| image.module.strong_count() > 0);
                !versions.is_empty()
            });
            let versions = images.get(&path);
            (
                versions.and_then(|versions| {
                    versions.iter().find_map(|image| {
                        (image.file == file)
                            .then(|| image.module.upgrade())
                            .flatten()
                    })
                }),
                versions.is_some(),
            )
        });
        if let Some(module) = loaded {
            return Ok(module);
        }

        // Windows reuses the old mapping for the original filename until every owner unloads it.
        // A sibling hard link gives the new file a distinct loader path without changing dependency lookup.
        let temporary = overlaps.then(|| TemporaryDll::link(&path)).transpose()?;
        let load_path = temporary
            .as_ref()
            .map_or(path.as_path(), |alias| alias.0.as_path());
        let mut module = Self::load(load_path)?;
        module.1 = temporary;
        if PluginFile::read(&path)? != file {
            return Err(format!("Plugin changed while loading: {}", path.display()));
        }
        let module = Rc::new(module);
        PLUGIN_IMAGES.with_borrow_mut(|images| {
            images.entry(path).or_default().push(PluginImage {
                file,
                module: Rc::downgrade(&module),
            });
        });
        Ok(module)
    }

    fn load(path: &Path) -> Result<Self, String> {
        let absolute = std::path::absolute(path).map_err(|error| error.to_string())?;
        let wide_path = wide(&absolute);
        // SAFETY: The path is absolute and NUL-terminated. The handle is owned by Module.
        let module = unsafe {
            LoadLibraryExW(
                wide_path.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
                    | LOAD_LIBRARY_SEARCH_APPLICATION_DIR
                    | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            Err(format!(
                "{}: {}",
                absolute.display(),
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(Self(module, None))
        }
    }

    unsafe fn function<F: Copy>(&self, name: &std::ffi::CStr) -> Option<F> {
        // SAFETY: The caller provides the SDK function-pointer type matching the export name.
        unsafe {
            GetProcAddress(self.0, name.as_ptr().cast())
                .map(|address| std::mem::transmute_copy(&address))
        }
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: This successful load acquired one reference to the module.
        unsafe { FreeLibrary(self.0) };
    }
}

const MEASURE_CALLS: MeasureCalls = MeasureCalls {
    read_string: read_option,
    read_formula,
    replace,
    absolute,
    get,
};

unsafe extern "system" fn read_option(
    data: *const c_void,
    section: *const u16,
    option: *const u16,
    default: *const u16,
    replace_measures: i32,
) -> *const u16 {
    // SAFETY: The SDK validates the handle's origin and passes borrowed wide strings.
    let (measure, section, key, default) = unsafe {
        (
            &*data.cast::<HostMeasure>(),
            read_wide(section),
            read_wide(option),
            read_wide(default),
        )
    };
    output(measure.option(&section, &key, &default, replace_measures != 0))
}

unsafe extern "system" fn read_formula(
    data: *const c_void,
    section: *const u16,
    option: *const u16,
    default: f64,
) -> f64 {
    // SAFETY: The SDK validates the handle's origin and passes borrowed wide strings.
    let (measure, section, key) = unsafe {
        (
            &*data.cast::<HostMeasure>(),
            read_wide(section),
            read_wide(option),
        )
    };
    let value = measure.option(&section, &key, "", true);
    crate::skin::parse_number(&value).unwrap_or(default)
}

unsafe extern "system" fn replace(data: *const c_void, text: *const u16) -> *const u16 {
    // SAFETY: The SDK validates the handle's origin and passes a borrowed wide string.
    let (measure, text) = unsafe { (&*data.cast::<HostMeasure>(), read_wide(text)) };
    output(measure.shared.expand(&text, true, 0))
}

unsafe extern "system" fn absolute(data: *const c_void, path: *const u16) -> *const u16 {
    // SAFETY: The SDK validates the handle's origin and passes a borrowed wide string.
    let (measure, path) = unsafe { (&*data.cast::<HostMeasure>(), read_wide(path)) };
    if path.is_empty() {
        return output(path);
    }
    let path = measure.shared.folder.join(path);
    output_wide(wide(std::path::absolute(&path).unwrap_or(path)))
}

unsafe extern "system" fn get(data: *const c_void, kind: i32) -> *const c_void {
    // SAFETY: The SDK validates the originating measure handle.
    let measure = unsafe { &*data.cast::<HostMeasure>() };
    match kind {
        0 => measure.name.as_ptr().cast(),
        1 => measure.skin_bridge.cast(),
        2 => measure.shared.settings.as_ptr().cast(),
        3 => measure.shared.name.as_ptr().cast(),
        4 => measure.shared.window.load(Ordering::Relaxed) as *const c_void,
        _ => null(),
    }
}

unsafe extern "system" fn queue_command(data: *const c_void, command: *const u16) {
    // SAFETY: The skin handle remains live and the incoming command is a borrowed wide string.
    let (skin, command) = unsafe { (&*data.cast::<HostSkin>(), read_wide(command)) };
    if !command.is_empty() {
        let mut commands = skin
            .commands
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let wake = commands.is_empty();
        commands.push(command);
        drop(commands);
        if wake {
            let window = skin.window.load(Ordering::Relaxed) as HWND;
            if !window.is_null() {
                // SAFETY: Posts without borrowing the payload or calling into the UI thread.
                unsafe { PostMessageW(window, PLUGIN_READY, 0, 0) };
            }
        }
    }
}

impl HostMeasure {
    fn option(&self, section: &str, key: &str, default: &str, replace_measures: bool) -> String {
        let section = if section.is_empty() {
            &self.key
        } else {
            &section.to_ascii_lowercase()
        };
        self.shared.option(section, key, default, replace_measures)
    }
}

impl HostSkin {
    fn option(&self, section: &str, key: &str, default: &str, replace_measures: bool) -> String {
        let raw = self
            .sections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(section)
            .and_then(|options| options.get(&key.to_ascii_lowercase()).cloned());
        self.expand(raw.as_deref().unwrap_or(default), replace_measures, 0)
    }
    fn expand(&self, text: &str, replace_measures: bool, depth: usize) -> String {
        if depth >= 8 {
            return text.to_owned();
        }
        let mut result = replace_tokens(text, '#', '#', |label| {
            let key = label.to_ascii_lowercase();
            self.geometry_variable(&key).or_else(|| {
                let value = self
                    .variables
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&key)
                    .cloned();
                value.map(|value| self.expand(&value, false, depth + 1))
            })
        });
        if replace_measures && result.contains('[') {
            let values = self
                .values
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            result = replace_tokens(&result, '[', ']', |name| {
                values.get(&name.to_ascii_lowercase()).map(|(value, text)| {
                    text.as_ref().cloned().unwrap_or_else(|| value.to_string())
                })
            });
        }
        result
    }

    fn geometry_variable(&self, name: &str) -> Option<String> {
        let window = self.window.load(Ordering::Relaxed) as HWND;
        if window.is_null() {
            return None;
        }
        // SAFETY: This is the host's own HWND. The monitor structure has the initialized size.
        unsafe {
            let mut rect: RECT = std::mem::zeroed();
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            match name {
                "currentconfigx" | "currentconfigy" if GetWindowRect(window, &mut rect) != 0 => {
                    Some(
                        if name == "currentconfigx" {
                            rect.left
                        } else {
                            rect.top
                        }
                        .to_string(),
                    )
                }
                "screenareawidth" | "screenareaheight"
                    if GetMonitorInfoW(
                        MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
                        &mut info,
                    ) != 0 =>
                {
                    Some(
                        if name == "screenareawidth" {
                            info.rcMonitor.right - info.rcMonitor.left
                        } else {
                            info.rcMonitor.bottom - info.rcMonitor.top
                        }
                        .to_string(),
                    )
                }
                _ => None,
            }
        }
    }
}

fn replace_tokens(
    text: &str,
    opening: char,
    closing: char,
    value: impl Fn(&str) -> Option<String>,
) -> String {
    let mut remaining = text;
    let mut result = String::with_capacity(text.len());
    while let Some((before, tail)) = remaining.split_once(opening) {
        result.push_str(before);
        let Some((name, after)) = tail.split_once(closing) else {
            result.push(opening);
            remaining = tail;
            break;
        };
        if let Some(replacement) = value(name) {
            result.push_str(&replacement);
        } else {
            result.push(opening);
            result.push_str(name);
            result.push(closing);
        }
        remaining = after;
    }
    result.push_str(remaining);
    result
}

thread_local! {
    static RETURN_STRINGS: RefCell<(usize, [Vec<u16>; 16])> = const { RefCell::new((0, [const { Vec::new() }; 16])) };
}

fn output(text: String) -> *const u16 {
    output_wide(wide(text))
}

fn output_wide(text: Vec<u16>) -> *const u16 {
    RETURN_STRINGS.with(|buffers| {
        // The slot owns the UTF-16 value until reused by a later SDK call on this thread.
        let (next, slots) = &mut *buffers.borrow_mut();
        *next = (*next + 1) % slots.len();
        slots[*next] = text;
        slots[*next].as_ptr()
    })
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value
        .as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn read_wide(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: SDK wide strings are borrowed, readable and terminated by one UTF-16 zero.
    unsafe {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}
