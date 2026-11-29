use crate::layered::AlphaSurface;
use crate::settings_watch::{DirectoryWatch, FileStamp};
use crate::skin::{
    InlineRange, InlineStyle, Meter, MeterKind, MouseAction, Profile, Selection, Skin, SkinChanges,
    SkinEffect, TextAlign,
};
use crate::tooltip::Tooltip;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, RECT, SIZE, SetLastError, WAIT_FAILED, WAIT_TIMEOUT,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::WindowsProgramming::{
    GetPrivateProfileStringW, WritePrivateProfileStringW,
};
use windows_sys::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, KEYEVENTF_KEYUP, ReleaseCapture, TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_CONTROL, VK_ESCAPE, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP, keybd_event,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const UPDATE_TIMER: usize = 1;
const FADE_TIMER: usize = 2;
const RUN_ACTIONS: u32 = WM_APP + 20;

struct Options {
    skin: Option<PathBuf>,
    profile: Option<PathBuf>,
    skins_root: Option<PathBuf>,
    trace: Option<PathBuf>,
    profile_trace: Option<PathBuf>,
    plugin_dirs: Vec<PathBuf>,
    check: bool,
    x: i32,
    y: i32,
}

impl Options {
    fn from_args() -> Result<Self, String> {
        let mut args = std::env::args_os().skip(1);
        let mut skin = None;
        let mut profile = None;
        let mut skins_root = None;
        let mut trace = None;
        let mut profile_trace = None;
        let mut plugin_dirs = Vec::new();
        let mut check = false;
        let mut x = 32;
        let mut y = 32;
        while let Some(arg) = args.next() {
            let flag = arg.to_string_lossy();
            if flag == "--check" {
                check = true;
                continue;
            }
            if !matches!(
                flag.as_ref(),
                "--skin"
                    | "--profile"
                    | "--skins-root"
                    | "--trace"
                    | "--profile-trace"
                    | "--plugin-dir"
                    | "--x"
                    | "--y"
            ) {
                return Err(format!("Unknown option {flag}"));
            }
            let value = args
                .next()
                .ok_or_else(|| format!("Missing value for {flag}"))?;
            match flag.as_ref() {
                "--skin" => skin = Some(PathBuf::from(value)),
                "--profile" => profile = Some(PathBuf::from(value)),
                "--skins-root" => skins_root = Some(PathBuf::from(value)),
                "--trace" => trace = Some(PathBuf::from(value)),
                "--profile-trace" => profile_trace = Some(PathBuf::from(value)),
                "--plugin-dir" => plugin_dirs.push(PathBuf::from(value)),
                position => {
                    let coordinate = value
                        .to_str()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| format!("Invalid coordinate for {position}"))?;
                    if position == "--x" {
                        x = coordinate;
                    } else {
                        y = coordinate;
                    }
                }
            }
        }
        if skin.is_some() == profile.is_some() {
            return Err(
                "Usage: rainmeter-rust --skin <file.ini> or --profile <Rainmeter.ini>".into(),
            );
        }
        if profile.is_some() && (trace.is_some() || skins_root.is_some()) {
            return Err("--profile uses SkinPath and supports --profile-trace".into());
        }
        Ok(Self {
            skin,
            profile,
            skins_root,
            trace,
            profile_trace,
            plugin_dirs,
            check,
            x,
            y,
        })
    }
}

struct WindowState {
    skin: Skin,
    tick: u64,
    trace: Option<File>,
    error: Option<String>,
    window: HWND,
    count: Rc<Cell<usize>>,
    draggable: bool,
    alpha: Option<AlphaSurface>,
    opacity: u8,
    hovered: Option<usize>,
    inside: bool,
    selection: Selection,
    effects: Vec<(SkinEffect, bool)>,
    fade: Option<Fade>,
    alpha_size: (i32, i32),
    drag_origin: Option<(i32, i32)>,
    drag_finished: Option<(i32, i32)>,
    fade_hidden: bool,
    tooltip: Option<Tooltip>,
    tooltip_point: Option<(i32, i32)>,
}

struct Fade {
    start: std::time::Instant,
    showing: bool,
}

struct Runtime<'a> {
    instance: windows_sys::Win32::Foundation::HINSTANCE,
    class_name: &'a [u16],
    root: Option<&'a Path>,
    profile: Option<&'a Path>,
    plugin_dirs: &'a [PathBuf],
    count: &'a Rc<Cell<usize>>,
    using_profile: bool,
}

#[allow(
    clippy::vec_box,
    reason = "Win32 retains each boxed state address in GWLP_USERDATA"
)]
impl Runtime<'_> {
    fn add(
        &self,
        states: &mut Vec<Box<WindowState>>,
        selection: Selection,
        mut skin: Skin,
        trace: Option<File>,
        profile_trace: &mut Option<File>,
    ) -> Result<(), String> {
        let changes = skin.refresh_actions();
        let opacity = changes.opacity.unwrap_or(selection.alpha);
        let size = (skin.width, skin.height);
        let layered = skin.background[3] != 255 || opacity < 255 || selection.click_through;
        let alpha = layered
            .then(|| AlphaSurface::new(size.0, size.1))
            .transpose()?;
        let mut state = Box::new(WindowState {
            skin,
            tick: 0,
            trace,
            error: None,
            window: null_mut(),
            count: Rc::clone(self.count),
            draggable: selection.draggable,
            alpha,
            opacity,
            hovered: None,
            inside: false,
            selection: selection.clone(),
            effects: changes
                .effects
                .into_iter()
                .map(|effect| (effect, false))
                .collect(),
            fade: None,
            alpha_size: size,
            drag_origin: None,
            drag_finished: None,
            fade_hidden: false,
            tooltip: None,
            tooltip_point: None,
        });
        let title = if self.using_profile {
            wide(&selection.path)
        } else {
            wide("Rainmeter Rust")
        };
        // SAFETY: The boxed state stays fixed through each callback and until DestroyWindow.
        let window = unsafe {
            create_widget(
                &mut *state,
                &selection,
                self.instance,
                self.class_name,
                &title,
            )?
        };
        let result = (|| {
            state.skin.initialize_plugins(window, self.plugin_dirs)?;
            state.update(true)?;
            // SAFETY: This thread owns the live window and the timer.
            unsafe {
                if state.skin.interval_ms != 0
                    && SetTimer(window, UPDATE_TIMER, state.skin.interval_ms, None) == 0
                {
                    return Err(last_error("SetTimer"));
                }
                ShowWindow(window, SW_SHOWNOACTIVATE);
                UpdateWindow(window);
            }
            record_profile(
                profile_trace,
                "ready",
                &selection,
                &format!("{}x{}", state.skin.width, state.skin.height),
            )
        })();
        if let Err(error) = result {
            // SAFETY: No other thread uses the window's state.
            unsafe { DestroyWindow(window) };
            record_profile(profile_trace, "error", &selection, &error)?;
            return Err(error);
        }
        states.push(state);
        crate::plugins::finish_blur_loads();
        Ok(())
    }

    fn dispatch(&mut self, states: &mut Vec<Box<WindowState>>, trace: &mut Option<File>) {
        for _ in 0..16 {
            let pending: Vec<_> = states
                .iter_mut()
                .enumerate()
                .flat_map(|(index, state)| {
                    std::mem::take(&mut state.effects)
                        .into_iter()
                        .map(move |(effect, input)| (index, effect, input))
                })
                .collect();
            if pending.is_empty() {
                break;
            }
            for (index, effect, input) in pending {
                if states[index].window.is_null()
                    && !matches!(
                        effect,
                        SkinEffect::Open(_)
                            | SkinEffect::WriteKey(_)
                            | SkinEffect::Refresh(Some(_))
                            | SkinEffect::RefreshGroup(_)
                            | SkinEffect::Activate(_, _)
                    )
                {
                    continue;
                }
                if let Err(error) = self.effect(states, index, effect, input, trace) {
                    eprintln!("{error}");
                }
            }
        }
        for index in 0..states.len() {
            let Some((dx, dy)) = states[index].drag_finished.take() else {
                continue;
            };
            let groups = states[index].skin.drag_groups.clone();
            for (other, state) in states.iter_mut().enumerate() {
                if state.window.is_null()
                    || (other != index
                        && !state.skin.drag_groups.iter().any(|g| groups.contains(g)))
                {
                    continue;
                }
                if other != index {
                    let (x, y) = window_position(state.window);
                    move_window(state.window, x.saturating_add(dx), y.saturating_add(dy));
                }
                let (x, y) = window_position(state.window);
                state.selection.x = x;
                state.selection.y = y;
                if let Some(profile) = self.profile
                    && let Some(config) = self.config(&state.selection)
                {
                    let _ = write_ini(profile, &config, "WindowX", &x.to_string());
                    let _ = write_ini(profile, &config, "WindowY", &y.to_string());
                }
            }
        }
        states.retain(|state| !state.window.is_null() || state.error.is_some());
    }

    fn config(&self, selection: &Selection) -> Option<String> {
        selection
            .path
            .parent()?
            .strip_prefix(self.root?)
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
    }

    fn effect(
        &self,
        states: &mut Vec<Box<WindowState>>,
        index: usize,
        effect: SkinEffect,
        input: bool,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let source = states[index].window;
        let selection = states[index].selection.clone();
        match effect {
            SkinEffect::Open(command) if input => {
                let folder = states[index].skin.folder.clone();
                let config = self.config(&selection);
                if config.as_deref().is_some_and(|config| {
                    config
                        .to_ascii_lowercase()
                        .starts_with("bigsur\\shortcuts\\")
                }) && helper_arguments(&command, "GetIcon.exe").is_some()
                {
                    if let Some(path) = crate::program_picker::pick(source)? {
                        let variables = folder.join("UserVariables.inc");
                        crate::program_picker::save_icon(&path, &folder.join("Icon.png"))?;
                        write_ini(
                            &variables,
                            "Variables",
                            "PanelAction",
                            &path.to_string_lossy(),
                        )?;
                        write_ini(
                            &variables,
                            "Variables",
                            "PanelName",
                            &path.file_stem().unwrap_or_default().to_string_lossy(),
                        )?;
                        write_ini(&variables, "Variables", "IconLocation", "Icon.png")?;
                        if states[index].window == source {
                            self.refresh(states, index, trace)?;
                        }
                    }
                } else if config
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case("BigSur"))
                    && let Some(arguments) = helper_arguments(&command, "Align.exe")
                {
                    self.bigsur_layout(states, index, arguments, trace)?;
                } else {
                    crate::external_open::open(&command, &folder, source)?;
                }
            }
            SkinEffect::Open(_) => {}
            SkinEffect::Menu(custom) if input => {
                let items: Vec<_> = states[index]
                    .skin
                    .menu
                    .iter()
                    .map(|entry| (entry.title.clone(), entry.action.clone()))
                    .collect();
                if let Some(action) = popup(source, &selection.path, &items, custom)
                    && states[index].window == source
                {
                    states[index].invoke(&action, true);
                }
            }
            SkinEffect::Menu(_) => {}
            SkinEffect::ZPosition(z) => {
                states[index].selection.z = z;
                set_order(source, z);
            }
            SkinEffect::Show => show_fade(&mut states[index], true, false),
            SkinEffect::GroupFade(group) => {
                for state in states.iter_mut().filter(|state| {
                    !state.window.is_null()
                        && state
                            .skin
                            .groups
                            .iter()
                            .any(|item| item.eq_ignore_ascii_case(&group))
                }) {
                    let showing = state
                        .fade
                        .as_ref()
                        .map_or(state.fade_hidden, |fade| !fade.showing);
                    show_fade(state, showing, true);
                }
            }
            SkinEffect::Deactivate(config) => {
                let found = self.find_target(states, index, config.as_deref());
                for target in found {
                    let state = &states[target];
                    if input
                        && let Some(profile) = self.profile
                        && let Some(config) = self.config(&state.selection)
                    {
                        write_ini(profile, &config, "Active", "0")?;
                    }
                    // SAFETY: All windows belong to the current message loop.
                    unsafe { DestroyWindow(state.window) };
                }
            }
            SkinEffect::Refresh(config) => {
                let targets = self.find_target(states, index, config.as_deref());
                for target in targets {
                    self.refresh(states, target, trace)?;
                }
            }
            SkinEffect::RefreshGroup(group) => {
                let targets = states
                    .iter()
                    .enumerate()
                    .filter_map(|(index, state)| {
                        (!state.window.is_null()
                            && state
                                .skin
                                .groups
                                .iter()
                                .any(|g| g.eq_ignore_ascii_case(&group)))
                        .then_some(index)
                    })
                    .collect::<Vec<_>>();
                for target in targets {
                    self.refresh(states, target, trace)?;
                }
            }
            SkinEffect::Update => states[index].update(true)?,
            SkinEffect::Activate(config, file) if input => {
                let root = self.root.ok_or("ActivateConfig needs a skin root")?;
                let current = self
                    .find_target(states, index, Some(&config))
                    .first()
                    .copied();
                let mut next = current
                    .map_or(&selection, |i| &states[i].selection)
                    .configured(root, &config, file.as_deref())?;
                if current.is_none() {
                    (next.x, next.y) = cursor_position();
                }
                let (skin, _) = Skin::load_selected(&next, Some(root))?;
                if let Some(i) = current {
                    if states[i].selection.path == next.path {
                        show_fade(&mut states[i], true, false);
                        return Ok(());
                    }
                    unsafe { DestroyWindow(states[i].window) };
                }
                self.add(states, next, skin, None, trace)?;
                if let Some(profile) = self.profile {
                    let active = &states.last().ok_or("Missing activated skin")?.selection;
                    write_ini(
                        profile,
                        &config,
                        "Active",
                        &active.active_index()?.to_string(),
                    )?;
                    write_ini(profile, &config, "WindowX", &active.x.to_string())?;
                    write_ini(profile, &config, "WindowY", &active.y.to_string())?;
                }
            }
            SkinEffect::Activate(_, _) => {}
            SkinEffect::WriteKey(values) => {
                let path = if values.len() == 3 {
                    selection.path.clone()
                } else {
                    states[index].skin.folder.join(values[3..].join(" "))
                };
                let canonical = std::fs::canonicalize(&path)
                    .or_else(|error| {
                        if error.kind() != io::ErrorKind::NotFound {
                            return Err(error);
                        }
                        let (Some(parent), Some(file)) = (path.parent(), path.file_name()) else {
                            return Err(error);
                        };
                        std::fs::canonicalize(parent).map(|parent| parent.join(file))
                    })
                    .map_err(|err| format!("{}: {err}", path.display()))?;
                let within_root = self
                    .root
                    .and_then(|root| std::fs::canonicalize(root).ok())
                    .is_some_and(|root| canonical.starts_with(root));
                let current_file = std::fs::canonicalize(&selection.path)
                    .is_ok_and(|current| current == canonical);
                if (within_root || current_file)
                    && path.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("ini") || ext.eq_ignore_ascii_case("inc")
                    })
                {
                    write_ini(&canonical, &values[0], &values[1], &values[2])?;
                }
            }
        }
        Ok(())
    }

    fn refresh(
        &self,
        states: &mut Vec<Box<WindowState>>,
        target: usize,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let state = &mut states[target];
        let mut selected = state.selection.clone();
        (selected.x, selected.y) = window_position(state.window);
        let (mut skin, warnings) = Skin::load_selected(&selected, self.root)?;
        if skin.reuse_plugins_from(&mut state.skin) {
            state.hide_tooltip();
            state.hovered = None;
            state.inside = false;
            let mut initial = skin.refresh_actions();
            initial.opacity = initial.opacity.or(Some(selected.alpha));
            initial.drawing_changed = true;
            // SAFETY: The existing widget belongs to this loop. Retain its identity and plugin handles.
            unsafe {
                KillTimer(state.window, UPDATE_TIMER);
                if skin.interval_ms != 0
                    && SetTimer(state.window, UPDATE_TIMER, skin.interval_ms, None) == 0
                {
                    return Err(last_error("SetTimer"));
                }
            }
            state.skin = skin;
            state.selection = selected;
            state.tick = 0;
            state.apply_changes(initial, false)?;
            state.update(false)?;
            let dimensions = format!("{}x{}", state.skin.width, state.skin.height);
            return record_profile(trace, "reloaded", &state.selection, &dimensions);
        }
        let hidden = state.fade_hidden;
        // SAFETY: Plugin ownership is released on this thread before recreating the window.
        unsafe { DestroyWindow(state.window) };
        self.add(states, selected, skin, None, trace)?;
        if hidden && let Some(new) = states.last_mut() {
            show_fade(new, false, false);
        }
        for warning in warnings {
            eprintln!("{warning}");
        }
        Ok(())
    }

    fn refresh_edited(&self, states: &mut Vec<Box<WindowState>>, trace: &mut Option<File>) {
        let changed = {
            let mut stamps = HashMap::new();
            states
                .iter()
                .enumerate()
                .filter_map(|(index, state)| {
                    (!state.window.is_null()
                        && state.skin.settings_files.iter().any(|(path, stamp)| {
                            stamps.entry(path).or_insert_with(|| FileStamp::read(path)) != stamp
                        }))
                    .then_some(index)
                })
                .collect::<Vec<_>>()
        };
        for index in changed {
            if let Err(error) = self.refresh(states, index, trace) {
                eprintln!("Could not reload changed skin: {error}");
            }
        }
    }

    fn bigsur_layout(
        &self,
        states: &mut Vec<Box<WindowState>>,
        source: usize,
        args: &str,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let root = self.root.ok_or("BigSur settings need a skins root")?;
        let profile = self.profile.ok_or("BigSur settings need a profile")?;
        let settings = root.join("BigSur").join("@Resources").join("Global.inc");
        let mode = args.split_whitespace().next().unwrap_or("");
        if mode.eq_ignore_ascii_case("LockUnlockPanels") {
            let draggable = crate::bigsur_layout::next_draggable(&read_ini(
                &settings,
                "Variables",
                "Draggable",
            )?);
            let value = if draggable { "1" } else { "0" };
            write_ini(&settings, "Variables", "Draggable", value)?;
            let launcher_ini = &states[source].selection.path;
            write_ini(
                launcher_ini,
                "Rainmeter",
                "ContextTitle6",
                if draggable { "#Lock#" } else { "#Unlock#" },
            )?;
            for state in states.iter_mut().filter(|state| !state.window.is_null()) {
                if let Some(config) = self.config(&state.selection) {
                    write_ini(profile, &config, "Draggable", value)?;
                    state.draggable = draggable;
                    state.selection.draggable = draggable;
                }
            }
            return self.refresh(states, source, trace);
        }
        if !mode.eq_ignore_ascii_case("Align") {
            return Err("Unknown BigSur alignment command".into());
        }
        let mut numbers = args.split_whitespace().rev().take(3).map(|value| {
            value
                .trim_matches('"')
                .parse::<f64>()
                .map_err(|_| "Invalid BigSur alignment coordinate")
        });
        let mut coordinate = || {
            numbers
                .next()
                .ok_or("Missing BigSur alignment coordinate")?
        };
        let (anchor, x, y) = (coordinate()?, coordinate()?, coordinate()?);
        let (scale, desktop_width) = (
            read_ini(&settings, "Variables", "ScaleDpi")?
                .parse()
                .unwrap_or(1.0),
            unsafe { GetSystemMetrics(SM_CXSCREEN) },
        );
        let panels: Vec<_> = states
            .iter()
            .enumerate()
            .filter_map(|(index, state)| {
                (!state.window.is_null())
                    .then(|| (index, self.config(&state.selection)))?
                    .1
                    .map(|config| (index, config, state.selection.active_index().unwrap_or(0)))
            })
            .collect();
        let input: Vec<_> = panels
            .iter()
            .map(|(index, name, active)| (*index, name.as_str(), *active))
            .collect();
        for (index, x, y) in crate::bigsur_layout::align(
            &input,
            crate::bigsur_layout::AlignOptions {
                scale,
                desktop_width,
                x,
                y,
                anchor,
            },
        ) {
            let state = &mut states[index];
            move_window(state.window, x, y);
            (state.selection.x, state.selection.y) = (x, y);
            if let Some(config) = self.config(&state.selection) {
                write_ini(profile, &config, "WindowX", &x.to_string())?;
                write_ini(profile, &config, "WindowY", &y.to_string())?;
            }
        }
        Ok(())
    }

    fn find_target(
        &self,
        states: &[Box<WindowState>],
        source: usize,
        config: Option<&str>,
    ) -> Vec<usize> {
        states
            .iter()
            .enumerate()
            .filter(|(index, state)| {
                !state.window.is_null()
                    && match config {
                        None | Some("") => *index == source,
                        Some("*") => true,
                        Some(name) => self
                            .config(&state.selection)
                            .is_some_and(|config| config.eq_ignore_ascii_case(name)),
                    }
            })
            .map(|(index, _)| index)
            .collect()
    }
}

fn helper_arguments<'a>(command: &'a str, exe: &str) -> Option<&'a str> {
    let (file, args) = command.trim_start().strip_prefix('"')?.split_once('"')?;
    Path::new(file)
        .file_name()?
        .eq_ignore_ascii_case(exe)
        .then_some(args.trim_start())
}

fn read_ini(file: &Path, section: &str, key: &str) -> Result<String, String> {
    let absolute = std::path::absolute(file).map_err(|err| err.to_string())?;
    let (file, section, key) = (wide(absolute), wide(section), wide(key));
    let mut value = vec![0u16; 4096];
    let length = unsafe {
        GetPrivateProfileStringW(
            section.as_ptr(),
            key.as_ptr(),
            null(),
            value.as_mut_ptr(),
            value.len() as u32,
            file.as_ptr(),
        )
    } as usize;
    Ok(String::from_utf16_lossy(&value[..length]))
}

fn write_ini(file: &Path, section: &str, key: &str, value: &str) -> Result<(), String> {
    let absolute = std::path::absolute(file).map_err(|err| err.to_string())?;
    let (file, section, key, value) = (wide(absolute), wide(section), wide(key), wide(value));
    let mut existing = vec![0u16; 4096];
    // SAFETY: All strings have terminating nulls and the read buffer matches its reported size.
    let length = unsafe {
        GetPrivateProfileStringW(
            section.as_ptr(),
            key.as_ptr(),
            null(),
            existing.as_mut_ptr(),
            existing.len() as u32,
            file.as_ptr(),
        )
    } as usize;
    if length == value.len() - 1 && existing[..length] == value[..length] {
        return Ok(());
    }
    if unsafe {
        WritePrivateProfileStringW(
            section.as_ptr(),
            key.as_ptr(),
            value.as_ptr(),
            file.as_ptr(),
        )
    } == 0
    {
        return Err(last_error("WritePrivateProfileStringW"));
    }
    Ok(())
}

impl WindowState {
    fn update(&mut self, force_present: bool) -> Result<(), String> {
        // SAFETY: GetLocalTime initializes the SYSTEMTIME passed by reference.
        let time = unsafe {
            let mut time = std::mem::zeroed();
            GetLocalTime(&mut time);
            time
        };
        self.tick += 1;
        let mut changes = self.skin.update(self.tick, &time);
        if let Some(trace) = &mut self.trace {
            writeln!(
                trace,
                "{},{:02}:{:02}:{:02}",
                self.tick, time.wHour, time.wMinute, time.wSecond
            )
            .map_err(|error| error.to_string())?;
        }
        changes.drawing_changed |= force_present;
        self.apply_changes(changes, false)
    }

    fn apply_changes(&mut self, changes: SkinChanges, input: bool) -> Result<(), String> {
        if !changes.effects.is_empty() {
            // SAFETY: This wakes GetMessage if the callback was invoked by a sent Win32 message.
            unsafe { PostMessageW(self.window, RUN_ACTIONS, 0, 0) };
        }
        self.effects
            .extend(changes.effects.into_iter().map(|effect| (effect, input)));
        let new_opacity = changes.opacity.filter(|opacity| *opacity != self.opacity);
        let size = (self.skin.width, self.skin.height);
        let resize = self.alpha_size != size;
        if !changes.drawing_changed && new_opacity.is_none() && !resize {
            return Ok(());
        }
        if let Some(opacity) = new_opacity {
            if self.alpha.is_none() && opacity < 255 {
                let alpha = AlphaSurface::new(self.skin.width, self.skin.height)?;
                // SAFETY: The window and its state are live on this UI thread. Retain all
                // existing extended style bits and distinguish a zero return from a failure.
                unsafe {
                    let style = GetWindowLongPtrW(self.window, GWL_EXSTYLE);
                    SetLastError(0);
                    if SetWindowLongPtrW(self.window, GWL_EXSTYLE, style | WS_EX_LAYERED as isize)
                        == 0
                        && GetLastError() != 0
                    {
                        return Err(last_error("SetWindowLongPtrW"));
                    }
                }
                self.alpha = Some(alpha);
            }
            self.opacity = opacity;
        }
        if resize {
            if self.alpha.is_some() {
                self.alpha = Some(AlphaSurface::new(size.0, size.1)?);
            } else {
                unsafe {
                    SetWindowPos(
                        self.window,
                        null_mut(),
                        0,
                        0,
                        size.0,
                        size.1,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }
            self.alpha_size = size;
        }
        if let Some(alpha) = &mut self.alpha {
            let skin = &self.skin;
            let opacity = if self.fade_hidden { 0 } else { self.opacity };
            alpha.present(self.window, opacity, skin)?;
        } else {
            // SAFETY: The window belongs to the UI thread and remains alive through this call.
            unsafe {
                InvalidateRect(self.window, null(), 0);
            }
        }
        Ok(())
    }

    fn invoke(&mut self, action: &str, input: bool) {
        let changes = self.skin.apply_actions(action, self.tick);
        if let Err(error) = self.apply_changes(changes, input) {
            self.error = Some(error);
        }
    }

    fn mouse_over(&mut self, point: Option<(i32, i32)>) {
        let entering = point.is_some();
        if self.inside != entering {
            self.inside = entering;
            let event = if entering {
                MouseAction::Enter
            } else {
                MouseAction::Leave
            };
            if let Some(action) = self.skin.hover_action(None, event).map(str::to_owned) {
                self.invoke(&action, false);
            }
        }
        for _ in 0..16 {
            let hit = point.and_then(|(x, y)| self.skin.hover_target(x, y));
            if self.hovered == hit {
                break;
            }
            if let Some(old) = self.hovered.take()
                && let Some(action) = self
                    .skin
                    .hover_action(Some(old), MouseAction::Leave)
                    .map(str::to_owned)
            {
                self.invoke(&action, false);
                continue;
            }
            self.hovered = hit;
            if let Some(index) = hit
                && let Some(action) = self
                    .skin
                    .hover_action(Some(index), MouseAction::Enter)
                    .map(str::to_owned)
            {
                self.invoke(&action, false);
            }
        }
    }

    fn hide_tooltip(&mut self) {
        if let Some(tip) = &mut self.tooltip {
            tip.hide();
        }
        self.tooltip_point = None;
    }
}

pub fn run() -> Result<(), String> {
    let options = Options::from_args()?;
    let mut trace = options
        .trace
        .map(File::create_new)
        .transpose()
        .map_err(|error| error.to_string())?;
    if let Some(trace) = &mut trace {
        writeln!(trace, "tick,local_time").map_err(|error| error.to_string())?;
    }

    let mut profile_trace = options
        .profile_trace
        .map(File::create_new)
        .transpose()
        .map_err(|error| error.to_string())?;
    let using_profile = options.profile.is_some();
    let profile_path = options.profile;
    let (root, selections) = if let Some(path) = &profile_path {
        let profile = Profile::read(path)?;
        (Some(profile.root), profile.selections)
    } else {
        let selection = Selection {
            path: options.skin.ok_or("missing skin path")?,
            x: options.x,
            y: options.y,
            z: 0,
            alpha: 255,
            click_through: false,
            draggable: true,
            snap_edges: false,
            keep_on_screen: false,
            settings_dir: None,
            program_dir: None,
        };
        (options.skins_root, vec![selection])
    };
    let mut prepared = Vec::new();
    let mut errors = Vec::new();
    for selection in selections {
        match Skin::load_selected(&selection, root.as_deref()) {
            Ok((skin, warnings)) => {
                for warning in warnings {
                    record_profile(&mut profile_trace, "warning", &selection, &warning)?;
                }
                prepared.push((skin, selection));
            }
            Err(error) => {
                record_profile(&mut profile_trace, "error", &selection, &error)?;
                errors.push(error);
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    if options.check {
        for (skin, selection) in &prepared {
            record_profile(
                &mut profile_trace,
                "parsed",
                selection,
                &format!("{}x{}", skin.width, skin.height),
            )?;
            if profile_trace.is_some() {
                for meter in &skin.meters {
                    if meter.visible && meter.container.is_none() {
                        record_profile(
                            &mut profile_trace,
                            "meter",
                            selection,
                            &format!(
                                "{} {} {} {} {}",
                                meter.name, meter.x, meter.y, meter.width, meter.height
                            ),
                        )?;
                    }
                }
            }
        }
        return Ok(());
    }
    let _com = ComApartment::initialize()?;
    let watch_root = root
        .as_deref()
        .map(Path::to_path_buf)
        .or_else(|| prepared.first().map(|(skin, _)| skin.folder.clone()));
    let mut watch =
        watch_root
            .as_deref()
            .and_then(|folder| match DirectoryWatch::new(folder, true) {
                Ok(watch) => Some(watch),
                Err(error) => {
                    eprintln!("Could not watch {}: {error}", folder.display());
                    None
                }
            });

    let class_name = wide("RainmeterRustWidget");
    let count = Rc::new(Cell::new(0));
    let mut states = Vec::new();
    // SAFETY: Windows and their callbacks run on this thread. The boxed states stay alive until
    // their windows are destroyed. The class and title buffers live through their Win32 calls.
    unsafe {
        let instance = GetModuleHandleW(null());
        if instance.is_null() {
            return Err(last_error("GetModuleHandleW"));
        }
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&class) == 0 {
            return Err(last_error("RegisterClassW"));
        }
        let result = (|| {
            let mut runtime = Runtime {
                instance,
                class_name: &class_name,
                root: root.as_deref(),
                profile: profile_path.as_deref(),
                plugin_dirs: &options.plugin_dirs,
                count: &count,
                using_profile,
            };
            for (skin, selection) in prepared {
                runtime.add(
                    &mut states,
                    selection,
                    skin,
                    trace.take(),
                    &mut profile_trace,
                )?;
            }
            runtime.dispatch(&mut states, &mut profile_trace);
            let mut message = std::mem::zeroed();
            let mut reload_at: Option<std::time::Instant> = None;
            'messages: while count.get() != 0 {
                let now = std::time::Instant::now();
                if reload_at.is_some_and(|when| when <= now) {
                    reload_at = None;
                    runtime.refresh_edited(&mut states, &mut profile_trace);
                    runtime.dispatch(&mut states, &mut profile_trace);
                }
                let timeout = reload_at.map_or(u32::MAX, |when| {
                    when.saturating_duration_since(now)
                        .as_millis()
                        .min(u128::from(u32::MAX - 1)) as u32
                        + 1
                });
                let handle = watch.as_ref().map(DirectoryWatch::handle);
                let result = MsgWaitForMultipleObjectsEx(
                    u32::from(handle.is_some()),
                    handle.as_slice().as_ptr(),
                    timeout,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if result == WAIT_FAILED {
                    return Err(last_error("MsgWaitForMultipleObjectsEx"));
                }
                if result == WAIT_TIMEOUT {
                    continue;
                }
                if result == 0
                    && let Some(active_watch) = &watch
                {
                    if !active_watch.rearm() {
                        eprintln!("{}", last_error("FindNextChangeNotificationW"));
                        watch = None;
                    }
                    reload_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(160));
                    continue;
                }
                while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if message.message == WM_QUIT {
                        break 'messages;
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                    runtime.dispatch(&mut states, &mut profile_trace);
                    crate::plugins::finish_blur_loads();
                }
            }
            Ok(())
        })();
        for state in &states {
            let window = state.window;
            if !window.is_null() {
                DestroyWindow(window);
            }
        }
        result?;
    }
    states
        .iter_mut()
        .find_map(|state| state.error.take())
        .map_or(Ok(()), Err)
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> Result<Self, String> {
        // SAFETY: This is the window thread and the COM guard balances every success.
        let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        if result < 0 {
            Err(format!("CoInitializeEx failed with {result:#x}"))
        } else {
            Ok(Self)
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: The guard drops on the same thread as its successful initialization.
        unsafe { CoUninitialize() };
    }
}

fn record_profile(
    trace: &mut Option<File>,
    marker: &str,
    selection: &Selection,
    message: &str,
) -> Result<(), String> {
    if let Some(trace) = trace {
        writeln!(
            trace,
            "{marker}\t{}\t{}",
            selection.path.display(),
            message.replace(['\t', '\n', '\r'], " ")
        )
        .map_err(|error| error.to_string())?;
    } else if marker != "ready" {
        eprintln!("{message}");
    }
    Ok(())
}

unsafe fn create_widget(
    state: *mut WindowState,
    selection: &Selection,
    instance: windows_sys::Win32::Foundation::HINSTANCE,
    class: &[u16],
    title: &[u16],
) -> Result<HWND, String> {
    // SAFETY: The caller has allocated `state` and keeps it alive through window destruction.
    unsafe {
        let (width, height) = ((*state).skin.width, (*state).skin.height);
        let mut extended_style = WS_EX_TOOLWINDOW;
        if (*state).alpha.is_some() {
            extended_style |= WS_EX_LAYERED;
        }
        if selection.click_through {
            extended_style |= WS_EX_TRANSPARENT;
        }
        let window = CreateWindowExW(
            extended_style,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            selection.x,
            selection.y,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            state.cast(),
        );
        if window.is_null() {
            return Err(last_error("CreateWindowExW"));
        }
        (*state).window = window;
        (*state).count.set((*state).count.get() + 1);
        set_order(window, selection.z);
        Ok(window)
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows supplies valid per-message pointers. GWLP_USERDATA holds the window's
    // live, thread-confined state. State borrows end before calls that may dispatch messages.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
            return DefWindowProcW(window, message, wparam, lparam);
        }
        let state = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut WindowState;
        match message {
            WM_TIMER if wparam == UPDATE_TIMER && !state.is_null() => {
                if let Err(error) = (*state).update(false) {
                    (*state).error = Some(error);
                    DestroyWindow(window);
                }
                0
            }
            crate::plugins::PLUGIN_READY | crate::gallery_measures::WEB_READY
                if !state.is_null() =>
            {
                if let Err(error) = (*state).update(false) {
                    (*state).error = Some(error);
                }
                0
            }
            WM_TIMER if wparam == FADE_TIMER && !state.is_null() => {
                let state = &mut *state;
                if let Some(fade) = &state.fade {
                    let progress = (fade.start.elapsed().as_secs_f32() / 0.18).min(1.0);
                    let visible = if fade.showing {
                        progress
                    } else {
                        1.0 - progress
                    };
                    if let Some(alpha) = &state.alpha {
                        let _ = alpha
                            .submit(window, (f32::from(state.opacity) * visible).round() as u8);
                    }
                    if progress >= 1.0 {
                        state.fade_hidden = !fade.showing;
                        state.fade = None;
                        KillTimer(window, FADE_TIMER);
                        if state.fade_hidden {
                            ShowWindow(window, SW_HIDE);
                        }
                    }
                }
                0
            }
            WM_PAINT if !state.is_null() => {
                let mut paint = std::mem::zeroed();
                let dc = BeginPaint(window, &mut paint);
                if !dc.is_null() && (*state).alpha.is_none() {
                    draw_skin(dc, &(*state).skin);
                }
                EndPaint(window, &paint);
                0
            }
            WM_PRINTCLIENT if !state.is_null() && wparam != 0 => {
                if let Some(alpha) = &(*state).alpha {
                    let _ = alpha.capture(wparam as HDC);
                } else {
                    draw_skin(wparam as HDC, &(*state).skin);
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_MOUSEMOVE if !state.is_null() => {
                let (x, y) = mouse_point(lparam);
                (*state).mouse_over(Some((x, y)));
                if (*state)
                    .tooltip_point
                    .is_some_and(|(old_x, old_y)| (old_x - x).abs() > 4 || (old_y - y).abs() > 4)
                {
                    (*state).hide_tooltip();
                }
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_HOVER,
                    hwndTrack: window,
                    dwHoverTime: 650,
                };
                TrackMouseEvent(&mut track);
                0
            }
            WM_MOUSELEAVE if !state.is_null() => {
                (*state).hide_tooltip();
                (*state).mouse_over(None);
                0
            }
            WM_MOUSEHOVER if !state.is_null() => {
                let (x, y) = mouse_point(lparam);
                let state = &mut *state;
                if let Some((title, text)) = state.skin.tooltip_at(x, y, state.tick) {
                    let (left, top) = window_position(window);
                    if state.tooltip.is_none() {
                        state.tooltip = Tooltip::new(window);
                    }
                    if let Some(tip) = &mut state.tooltip {
                        tip.show(left + x + 12, top + y + 20, &title, &text);
                        state.tooltip_point = Some((x, y));
                    }
                }
                0
            }
            WM_LBUTTONDOWN if !state.is_null() => {
                let (x, y) = mouse_point(lparam);
                let skin = &(*state).skin;
                if (*state).draggable
                    && skin.mouse_at(MouseAction::Left, x, y).is_none()
                    && skin.mouse_at(MouseAction::Double, x, y).is_none()
                {
                    ReleaseCapture();
                    SendMessageW(window, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
                }
                0
            }
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP | WM_MBUTTONUP if !state.is_null() => {
                (*state).hide_tooltip();
                let (x, y) = mouse_point(lparam);
                let event = match message {
                    WM_LBUTTONUP => MouseAction::Left,
                    WM_LBUTTONDBLCLK => MouseAction::Double,
                    WM_RBUTTONUP => MouseAction::Right,
                    _ => MouseAction::Middle,
                };
                if message == WM_RBUTTONUP && GetKeyState(VK_CONTROL as i32) < 0 {
                    (*state).effects.push((SkinEffect::Menu(false), true));
                } else if let Some(action) = (*state).skin.mouse_at(event, x, y).map(str::to_owned)
                {
                    (*state).invoke(&action, true);
                } else if message == WM_RBUTTONUP {
                    (*state).effects.push((SkinEffect::Menu(false), true));
                }
                0
            }
            WM_CONTEXTMENU if !state.is_null() => {
                (*state).effects.push((SkinEffect::Menu(false), true));
                PostMessageW(window, RUN_ACTIONS, 0, 0);
                0
            }
            WM_MOUSEWHEEL if !state.is_null() => {
                let (x, y) = mouse_point(lparam);
                let (left, top) = window_position(window);
                let event = if (wparam >> 16) as i16 > 0 {
                    MouseAction::WheelUp
                } else {
                    MouseAction::WheelDown
                };
                if let Some(action) = (*state)
                    .skin
                    .mouse_at(event, x - left, y - top)
                    .map(str::to_owned)
                {
                    (*state).invoke(&action, true);
                }
                0
            }
            WM_SETCURSOR if !state.is_null() && (lparam as u16) == HTCLIENT as u16 => {
                let (x, y) = cursor_position();
                let (left, top) = window_position(window);
                let name = if (*state).skin.mouse_hand(x - left, y - top) {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                SetCursor(LoadCursorW(null_mut(), name));
                1
            }
            WM_ENTERSIZEMOVE if !state.is_null() => {
                (*state).drag_origin = Some(window_position(window));
                0
            }
            WM_MOVING if !state.is_null() && lparam != 0 => {
                constrain_drag(&mut *(lparam as *mut RECT), &(*state).selection);
                1
            }
            WM_EXITSIZEMOVE if !state.is_null() => {
                if let Some((left, top)) = (*state).drag_origin.take() {
                    let (x, y) = window_position(window);
                    (*state).drag_finished = Some((x - left, y - top));
                }
                0
            }
            WM_KEYDOWN if wparam == usize::from(VK_ESCAPE) => {
                DestroyWindow(window);
                0
            }
            WM_DESTROY => {
                KillTimer(window, UPDATE_TIMER);
                KillTimer(window, FADE_TIMER);
                if !state.is_null() && (*state).window == window {
                    (*state).skin.finalize_plugins();
                    (*state).tooltip.take();
                    (*state).window = null_mut();
                    let remaining = (*state).count.get() - 1;
                    (*state).count.set(remaining);
                }
                0
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                DefWindowProcW(window, message, wparam, lparam)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

fn set_order(window: HWND, z: i32) {
    let order = match z {
        z if z >= 1 => HWND_TOPMOST,
        z if z < 0 => HWND_BOTTOM,
        _ => HWND_NOTOPMOST,
    };
    unsafe {
        SetWindowPos(
            window,
            order,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
}

fn window_position(window: HWND) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetWindowRect(window, &mut rect) };
    (rect.left, rect.top)
}

fn cursor_position() -> (i32, i32) {
    let mut point = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point) };
    (point.x, point.y)
}

fn move_window(window: HWND, x: i32, y: i32) {
    unsafe {
        SetWindowPos(
            window,
            null_mut(),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

fn constrain_drag(rect: &mut RECT, selection: &Selection) {
    if !selection.snap_edges && !selection.keep_on_screen {
        return;
    }
    unsafe {
        let monitor = MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..std::mem::zeroed()
        };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        let work = info.rcWork;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let align = |start: i32, len: i32, min: i32, end: i32| {
            let max = (end - len).max(min);
            if selection.snap_edges && (start - min).abs() <= 10 {
                min
            } else if selection.snap_edges && (start - max).abs() <= 10 {
                max
            } else if selection.keep_on_screen {
                start.clamp(min, max)
            } else {
                start
            }
        };
        rect.left = align(rect.left, width, work.left, work.right);
        rect.top = align(rect.top, height, work.top, work.bottom);
        rect.right = rect.left + width;
        rect.bottom = rect.top + height;
    }
}

fn show_fade(state: &mut WindowState, showing: bool, animate: bool) {
    unsafe {
        if animate && let Some(alpha) = &state.alpha {
            state.fade = Some(Fade {
                start: std::time::Instant::now(),
                showing,
            });
            if showing {
                let _ = alpha.submit(state.window, 0);
                ShowWindow(state.window, SW_SHOWNOACTIVATE);
            }
            if SetTimer(state.window, FADE_TIMER, 15, None) != 0 {
                return;
            }
        }
        state.fade = None;
        state.fade_hidden = !showing;
        KillTimer(state.window, FADE_TIMER);
        if showing && let Some(alpha) = &state.alpha {
            let _ = alpha.submit(state.window, state.opacity);
        }
        ShowWindow(
            state.window,
            if showing { SW_SHOWNOACTIVATE } else { SW_HIDE },
        );
    }
}

fn popup(window: HWND, file: &Path, items: &[(String, String)], custom: bool) -> Option<String> {
    let standard = [
        ("Refresh skin", "!Refresh"),
        ("Edit skin", ""),
        ("Close skin", "!DeactivateConfig"),
    ];
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        let use_custom = custom && !items.is_empty();
        if use_custom {
            for (index, (title, _)) in items.iter().enumerate() {
                if title.chars().all(|ch| ch == '-') {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                } else {
                    AppendMenuW(menu, MF_STRING, index + 1, wide(title).as_ptr());
                }
            }
        } else {
            for (index, (title, _)) in standard.iter().enumerate() {
                AppendMenuW(menu, MF_STRING, index + 1, wide(title).as_ptr());
            }
        }
        let (x, y) = cursor_position();
        SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            x,
            y,
            0,
            window,
            null(),
        );
        DestroyMenu(menu);
        let index = usize::try_from(selected).ok()?.checked_sub(1)?;
        if use_custom {
            items.get(index).map(|(_, action)| action.clone())
        } else if index == 1 {
            Some(format!("\"{}\"", file.display()))
        } else {
            standard.get(index).map(|(_, action)| (*action).to_owned())
        }
    }
}

fn mouse_point(value: LPARAM) -> (i32, i32) {
    (i32::from(value as i16), i32::from((value >> 16) as i16))
}

pub(crate) fn send_media_key(command: &str) {
    let key = match command.to_ascii_lowercase().as_str() {
        "playpause" => VK_MEDIA_PLAY_PAUSE,
        "stop" => VK_MEDIA_STOP,
        "nexttrack" | "next" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" | "previous" => VK_MEDIA_PREV_TRACK,
        "volumedown" => VK_VOLUME_DOWN,
        "volumeup" => VK_VOLUME_UP,
        "volumemute" | "mute" => VK_VOLUME_MUTE,
        _ => return,
    } as u8;
    // SAFETY: This sends only the selected standard media key for an explicit skin action.
    unsafe {
        keybd_event(key, 0, 0, 0);
        keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
    }
}

fn draw_skin(target: HDC, skin: &Skin) {
    // SAFETY: Called with a live paint or print DC. Every selected object is restored before
    // deleting the bitmap or DC. The target DC is owned by the caller.
    unsafe {
        let buffer = CreateCompatibleDC(target);
        if buffer.is_null() {
            draw_contents(target, skin);
            return;
        }
        let bitmap = CreateCompatibleBitmap(target, skin.width, skin.height);
        if bitmap.is_null() {
            DeleteDC(buffer);
            draw_contents(target, skin);
            return;
        }
        let previous = SelectObject(buffer, bitmap);
        if previous.is_null() {
            DeleteObject(bitmap);
            DeleteDC(buffer);
            draw_contents(target, skin);
            return;
        }
        draw_contents(buffer, skin);
        BitBlt(target, 0, 0, skin.width, skin.height, buffer, 0, 0, SRCCOPY);
        SelectObject(buffer, previous);
        DeleteObject(bitmap);
        DeleteDC(buffer);
    }
}

pub(crate) fn draw_contents(dc: HDC, skin: &Skin) {
    let panel = RECT {
        left: 0,
        top: 0,
        right: skin.width,
        bottom: skin.height,
    };
    fill(dc, &panel, skin.background);
    for meter in skin
        .meters
        .iter()
        .filter(|meter| meter.visible && meter.container.is_none())
    {
        let mut children = skin
            .meters
            .iter()
            .filter(|child| child.container.as_deref() == Some(&meter.name));
        if let Some(first) = children.next() {
            let clip = meter.geometry_bounds();
            let radius = match &meter.kind {
                MeterKind::Shape { radius, .. } => *radius,
                _ => 0.0,
            };
            if let Some(_clip) = crate::shape::Clip::rounded(dc, &clip, radius) {
                for child in std::iter::once(first)
                    .chain(children)
                    .filter(|child| child.visible)
                {
                    draw_meter(dc, child, meter.left(), meter.y);
                }
            }
        } else {
            draw_meter(dc, meter, 0, 0);
        }
    }
}

fn draw_meter(dc: HDC, meter: &Meter, x: i32, y: i32) {
    let bounds = meter.geometry_bounds();
    let mut bounds = RECT {
        left: bounds.left.saturating_add(x),
        top: bounds.top.saturating_add(y),
        right: bounds.right.saturating_add(x),
        bottom: bounds.bottom.saturating_add(y),
    };
    match &meter.kind {
        MeterKind::Box { color } => fill(dc, &bounds, *color),
        MeterKind::Shape {
            radius,
            fill,
            stroke,
            ..
        } => {
            crate::shape::draw(
                dc,
                &bounds,
                *radius,
                fill,
                stroke.as_ref().map(|(paint, width)| (paint, *width)),
            );
        }
        MeterKind::Image {
            image,
            tint,
            background,
            frame,
            effects,
        } => {
            fill(dc, &bounds, *background);
            if let Some(image) = image {
                let source = frame.map(|[left, top, right, bottom]| RECT {
                    left,
                    top,
                    right,
                    bottom,
                });
                image.draw_effects(dc, &bounds, source, *tint, *effects);
            }
        }
        MeterKind::Bar {
            fraction,
            color,
            background,
            horizontal,
            flip,
        } => {
            fill(dc, &bounds, *background);
            let bar = crate::shape::filled_bar(bounds, *fraction, *horizontal, *flip);
            fill(dc, &bar, *color);
        }
        MeterKind::Text {
            text,
            size,
            color,
            clip,
            antialias,
            inline,
            accurate_font,
            face,
            bold,
            italic,
            align,
            background,
            ..
        } => {
            fill(dc, &bounds, *background);
            let style = TextStyle {
                size: *size,
                color: *color,
                clip: *clip,
                antialias: *antialias,
                face,
                bold: *bold,
                italic: *italic,
                align: *align,
            };
            if !text.is_empty()
                && !accurate_font.as_ref().is_some_and(|font| {
                    font.draw(
                        dc,
                        &bounds,
                        text,
                        inline,
                        crate::accurate_text::TextPaint {
                            align: style.align,
                            color: style.color,
                            antialias: style.antialias,
                            clip: style.clip,
                        },
                    )
                    .is_ok()
                })
            {
                draw_text(dc, &mut bounds, text, style, inline);
            }
        }
    }
}

fn fill(dc: HDC, rect: &RECT, color: [u8; 4]) {
    if color[3] == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    if color[3] < 255 {
        crate::shape::draw(dc, rect, 0.0, &crate::shape::Paint::Solid(color), None);
        return;
    }
    // SAFETY: `dc` is live during drawing and FillRect does not take ownership of the brush.
    unsafe {
        let brush = CreateSolidBrush(color_ref(color));
        if !brush.is_null() {
            FillRect(dc, rect, brush);
            DeleteObject(brush);
        }
    }
}

#[derive(Clone, Copy)]
struct TextStyle<'a> {
    size: f64,
    clip: bool,
    antialias: bool,
    color: [u8; 4],
    face: &'a str,
    bold: bool,
    italic: bool,
    align: TextAlign,
}

fn draw_text(dc: HDC, rect: &mut RECT, text: &str, style: TextStyle<'_>, inline: &[InlineRange]) {
    if text.is_empty() {
        return;
    }
    if inline.is_empty() {
        draw_text_run(dc, rect, text, style);
        return;
    }
    let mut boundaries = vec![0, text.len()];
    for rule in inline {
        boundaries.extend([rule.range.start, rule.range.end]);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let runs: Vec<_> = boundaries
        .windows(2)
        .map(|pair| {
            let (start, end) = (pair[0], pair[1]);
            let mut run_style = TextStyle {
                align: TextAlign::Left,
                ..style
            };
            for rule in inline.iter().filter(|rule| rule.range.contains(&start)) {
                match rule.style {
                    InlineStyle::Size(size) => run_style.size = size,
                    InlineStyle::Color(color) => run_style.color = color,
                }
            }
            let run = &text[start..end];
            let extent = text_extent(
                run,
                run_style.size,
                run_style.face,
                run_style.bold,
                run_style.italic,
            );
            (run, run_style, extent)
        })
        .collect();
    let total_width: i32 = runs.iter().map(|run| run.2.0).sum();
    let max_height = runs.iter().map(|run| run.2.1).max().unwrap_or(0);
    let remaining = rect
        .right
        .saturating_sub(rect.left)
        .saturating_sub(total_width);
    let mut x = rect.left.saturating_add(match style.align {
        TextAlign::Left => 0,
        TextAlign::Center => remaining / 2,
        TextAlign::Right => remaining,
    });
    for (text, style, (width, height)) in runs {
        let right = x.saturating_add(width);
        let top = rect.top.saturating_add((max_height - height) * 3 / 4);
        let mut bounds = RECT {
            left: x,
            top,
            right: if style.clip {
                right.min(rect.right)
            } else {
                right
            },
            bottom: rect.bottom,
        };
        draw_text_run(dc, &mut bounds, text, style);
        x = right;
    }
}

fn draw_text_run(dc: HDC, rect: &mut RECT, text: &str, style: TextStyle<'_>) {
    if style.color[3] == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let text: Vec<u16> = text.encode_utf16().collect();
    if style.color[3] < 255 {
        crate::layered::blend_text_mask(dc, rect, style.color, |mask, bounds| {
            draw_gdi_text(
                mask,
                bounds,
                &text,
                TextStyle {
                    color: [255; 4],
                    ..style
                },
            );
        });
    } else {
        draw_gdi_text(dc, rect, &text, style);
    }
}

fn draw_gdi_text(dc: HDC, rect: &mut RECT, text: &[u16], style: TextStyle<'_>) {
    let align = match style.align {
        TextAlign::Left => DT_LEFT,
        TextAlign::Center => DT_CENTER,
        TextAlign::Right => DT_RIGHT,
    };
    // SAFETY: The DC and buffers are valid. Restore the DC state and font before releasing it.
    unsafe {
        let font = make_font(
            style.size,
            style.face,
            style.bold,
            style.italic,
            style.antialias,
        );
        if font.is_null() {
            return;
        }
        let previous_font = SelectObject(dc, font);
        if !previous_font.is_null() {
            let previous_color = SetTextColor(dc, color_ref(style.color));
            let previous_mode = SetBkMode(dc, TRANSPARENT as i32);
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                rect,
                align
                    | DT_TOP
                    | DT_SINGLELINE
                    | DT_NOPREFIX
                    | if style.clip {
                        DT_END_ELLIPSIS
                    } else {
                        DT_NOCLIP
                    },
            );
            SetBkMode(dc, previous_mode);
            SetTextColor(dc, previous_color);
            SelectObject(dc, previous_font);
        }
        DeleteObject(font);
    }
}

fn make_font(size: f64, face: &str, bold: bool, italic: bool, antialias: bool) -> HFONT {
    let face = wide(face);
    let pixels = (size.clamp(1.0, 512.0) * 4.0 / 3.0).round() as i32;
    // SAFETY: CreateFontW copies the face name from the supplied UTF-16 string.
    unsafe {
        CreateFontW(
            -pixels,
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            u32::from(italic),
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            0,
            0,
            u32::from(if antialias {
                ANTIALIASED_QUALITY
            } else {
                NONANTIALIASED_QUALITY
            }),
            0,
            face.as_ptr(),
        )
    }
}

pub(crate) fn text_extent(
    text: &str,
    size: f64,
    face: &str,
    bold: bool,
    italic: bool,
) -> (i32, i32) {
    let text: Vec<u16> = text.encode_utf16().collect();
    let font = make_font(size, face, bold, italic, true);
    // SAFETY: The memory DC and font are owned here. The old font is restored before cleanup.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let mut extent: SIZE = std::mem::zeroed();
        if !dc.is_null() && !font.is_null() {
            let original = SelectObject(dc, font);
            GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut extent);
            if !original.is_null() {
                SelectObject(dc, original);
            }
        }
        if !font.is_null() {
            DeleteObject(font);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        (extent.cx, extent.cy)
    }
}

pub(crate) fn load_private_fonts(resources: &Path) {
    thread_local! {
        static LOADED_FOLDERS: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    }
    let folder = resources.join("Fonts");
    if !LOADED_FOLDERS.with(|loaded| loaded.borrow_mut().insert(folder.clone())) {
        return;
    }
    let Ok(files) = std::fs::read_dir(folder) else {
        return;
    };
    for file in files.flatten() {
        let path = file.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"))
        {
            let path = wide(path);
            // SAFETY: The path is NUL terminated and private fonts are scoped to this process.
            unsafe {
                AddFontResourceExW(path.as_ptr(), FR_PRIVATE, null_mut());
            }
        }
    }
}

fn color_ref([r, g, b, _]: [u8; 4]) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value
        .as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn last_error(operation: &str) -> String {
    // SAFETY: Reading the current thread's last-error value has no preconditions.
    format!(
        "{operation}: {}",
        io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
    )
}
