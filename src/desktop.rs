mod administration;
use crate::layered::AlphaSurface;
use crate::settings_watch::{DirectoryWatch, FileStamp};
use crate::skin::{
    DelayedActions, InlineRange, InlineStyle, Meter, MeterKind, MouseAction, Profile, Selection,
    Skin, SkinChanges, SkinEffect, TextAlign, VerticalAlign,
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
    VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MENU, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    keybd_event,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const UPDATE_TIMER: usize = 1;
const FADE_TIMER: usize = 2;
const HOVER_CHECK_TIMER: usize = 3;
const TRANSITION_TIMER: usize = 4;
const FIRST_DELAY_TIMER: usize = 5;
const RUN_ACTIONS: u32 = WM_APP + 20;
const SNAPSHOT_TRACE: u32 = WM_APP + 83;

thread_local! {
    // Only windows owned by this process participate in a drag.
    static DRAG_SELECTION: RefCell<HashMap<HWND, bool>> = RefCell::new(HashMap::new());
}

fn is_drag_selected(window: HWND) -> bool {
    DRAG_SELECTION.with_borrow(|windows| windows.get(&window).copied().unwrap_or(false))
}

fn clear_drag_selection() {
    DRAG_SELECTION.with_borrow_mut(|windows| windows.values_mut().for_each(|v| *v = false));
}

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
        if skin.is_none() && profile.is_none() && std::env::args_os().len() == 1 {
            let path = crate::controller::default_profile()?;
            if let Some(dir) = path.parent() {
                plugin_dirs.push(dir.join("Plugins"));
            }
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                plugin_dirs.push(dir.join("Plugins"));
            }
            profile = Some(path);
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
    diagnostic_trace: Option<File>,
    error: Option<String>,
    window: HWND,
    count: Rc<Cell<usize>>,
    draggable: bool,
    alpha: Option<AlphaSurface>,
    opacity: u8,
    hovered: Option<usize>,
    pressed_button: Option<usize>,
    inside: bool,
    selection: Selection,
    effects: Vec<(SkinEffect, ActionOrigin)>,
    next_delay_timer: usize,
    transition_timer: bool,
    delayed: HashMap<usize, (DelayedActions, ActionOrigin)>,
    fade: Option<Fade>,
    alpha_size: (i32, i32),
    toggle_drag_selection: bool,
    suppress_click: bool,
    drag_origin: Option<(i32, i32)>,
    drag_finished: Option<(i32, i32)>,
    fade_hidden: bool,
    cursors: CursorCache,
    tooltip: Option<Tooltip>,
    tooltip_point: Option<(i32, i32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionOrigin {
    Automatic,
    User,
    DelayedAutomatic,
}

struct Fade {
    start: std::time::Instant,
    from: u8,
    to: u8,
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
        mut selection: Selection,
        mut skin: Skin,
        trace: Option<File>,
        profile_trace: &mut Option<File>,
    ) -> Result<(), String> {
        if self.using_profile {
            skin.fade_duration = selection.fade_duration;
            (selection.x, selection.y) = selection.placement.resolve((skin.width, skin.height));
        }
        skin.set_screen_position(selection.x, selection.y);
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
            diagnostic_trace: profile_trace
                .as_ref()
                .map(File::try_clone)
                .transpose()
                .map_err(|e| e.to_string())?,
            error: None,
            window: null_mut(),
            count: Rc::clone(self.count),
            draggable: selection.draggable,
            alpha,
            opacity,
            hovered: None,
            pressed_button: None,
            inside: false,
            selection: selection.clone(),
            effects: changes
                .effects
                .into_iter()
                .map(|effect| (effect, ActionOrigin::Automatic))
                .collect(),
            next_delay_timer: FIRST_DELAY_TIMER,
            transition_timer: false,
            delayed: HashMap::new(),
            fade: None,
            alpha_size: size,
            toggle_drag_selection: false,
            suppress_click: false,
            drag_origin: None,
            drag_finished: None,
            fade_hidden: false,
            cursors: CursorCache::default(),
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
            if state.skin.blur.enabled {
                state.skin.blur.apply(window);
            }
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
                            | SkinEffect::Route { .. }
                            | SkinEffect::Clipboard(_)
                            | SkinEffect::Refresh(Some(_))
                            | SkinEffect::RefreshGroup(_)
                            | SkinEffect::Activate { .. }
                    )
                {
                    continue;
                }
                if let Err(error) = self.effect(states, index, effect, input, trace) {
                    let _ = record_profile(trace, "error", &states[index].selection, &error);
                    if self.using_profile && trace.is_none() {
                        log_skin_error(&states[index].selection.path, &error);
                    }
                    eprintln!("{error}");
                }
            }
        }
        for index in 0..states.len() {
            if std::mem::take(&mut states[index].toggle_drag_selection) {
                let source = &states[index];
                let mut groups = source.skin.drag_groups.clone();
                groups.extend_from_slice(&source.selection.profile_drag_groups);
                DRAG_SELECTION.with_borrow_mut(|windows| {
                    if let Some(selected) = windows.get_mut(&source.window) {
                        *selected = !*selected;
                        if !*selected {
                            return;
                        }
                    }
                    for state in states.iter() {
                        if state
                            .skin
                            .drag_groups
                            .iter()
                            .chain(&state.selection.profile_drag_groups)
                            .any(|group| groups.contains(group))
                            && let Some(selected) = windows.get_mut(&state.window)
                        {
                            *selected = true;
                        }
                    }
                });
            }
        }
        for index in 0..states.len() {
            let Some((dx, dy)) = states[index].drag_finished.take() else {
                continue;
            };
            if (dx, dy) == (0, 0) {
                continue;
            }
            let group_drag = is_drag_selected(states[index].window);
            for (other, state) in states.iter_mut().enumerate() {
                if state.window.is_null()
                    || (other != index && !(group_drag && is_drag_selected(state.window)))
                {
                    continue;
                }
                if other != index {
                    let (x, y) = window_position(state.window);
                    move_window(state.window, x.saturating_add(dx), y.saturating_add(dy));
                }
                let (x, y) = window_position(state.window);
                (state.selection.x, state.selection.y) = (x, y);
                state.skin.set_screen_position(x, y);
                let [sx, sy] = state.selection.placement.moved(
                    (x, y),
                    (state.skin.width, state.skin.height),
                    state.selection.auto_select_screen,
                );
                if state.selection.save_position
                    && let Some(profile) = self.profile
                    && let Some(config) = self.config(&state.selection)
                {
                    let _ = write_ini(profile, &config, "WindowX", &sx);
                    let _ = write_ini(profile, &config, "WindowY", &sy);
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
        origin: ActionOrigin,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let input = origin == ActionOrigin::User;
        let source = states[index].window;
        let selection = states[index].selection.clone();
        match effect {
            SkinEffect::Delay(millis, actions) => {
                let state = &mut states[index];
                let id = state.next_delay_timer;
                state.next_delay_timer = id.checked_add(1).ok_or("Ran out of delay timer IDs")?;
                if unsafe { SetTimer(source, id, millis, None) } == 0 {
                    return Err(last_error("SetTimer"));
                }
                state.delayed.insert(id, (actions, origin));
            }
            SkinEffect::EmptyRecycleBin(silent) => {
                if input {
                    use windows_sys::Win32::UI::Shell::{
                        SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
                    };
                    let flags = if silent {
                        SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND
                    } else {
                        0
                    };
                    let result = unsafe { SHEmptyRecycleBinW(source, std::ptr::null(), flags) };
                    if result < 0 {
                        return Err(format!("EmptyRecycleBin failed ({result:#x})"));
                    }
                }
            }
            SkinEffect::Application(verb, mut args) => {
                if verb == "!editskin" && args.is_empty() {
                    args.push(self.config(&selection).unwrap_or_default());
                }
                if verb == "!setwallpaper"
                    && let Some(file) = args.first_mut()
                {
                    *file = states[index]
                        .skin
                        .folder
                        .join(&*file)
                        .to_string_lossy()
                        .into_owned();
                }
                crate::controller::enqueue(crate::controller::Event::Application(verb, args));
            }
            SkinEffect::Open(command) => {
                crate::external_open::open(&command, &states[index].skin.folder, source)?;
                if trace.is_some() {
                    record_profile(
                        trace,
                        "opened",
                        &selection,
                        "Windows accepted the external action",
                    )?;
                }
            }
            SkinEffect::Menu(custom) if input => {
                let items: Vec<_> = states[index]
                    .skin
                    .menu
                    .iter()
                    .map(|entry| (entry.title.clone(), entry.action.clone()))
                    .collect();
                if let Some(action) = popup(source, &selection, &items, custom)
                    && states[index].window == source
                {
                    states[index].invoke(&action, true);
                }
            }
            SkinEffect::Menu(_) => {}
            SkinEffect::FadeDuration(ms) => {
                states[index].selection.fade_duration = ms;
                if let (Some(profile), Some(config)) = (self.profile, self.config(&selection)) {
                    write_ini(profile, &config, "FadeDuration", &ms.to_string())?;
                }
            }
            SkinEffect::ZPosition(z) => {
                states[index].selection.z = z;
                set_order(source, z);
                if let (Some(profile), Some(config)) = (self.profile, self.config(&selection)) {
                    write_ini(profile, &config, "AlwaysOnTop", &z.to_string())?;
                }
            }
            SkinEffect::Route {
                command,
                target,
                group,
            } => {
                let targets = if group {
                    states
                        .iter()
                        .enumerate()
                        .filter(|(_, state)| {
                            !state.window.is_null()
                                && state
                                    .skin
                                    .groups
                                    .iter()
                                    .any(|g| g.eq_ignore_ascii_case(&target))
                        })
                        .map(|(i, _)| i)
                        .collect()
                } else {
                    self.find_target(states, index, Some(&target))
                };
                for target in targets {
                    let state = &mut states[target];
                    let changes = state.skin.dispatch_bang(command.clone(), state.tick);
                    state.apply_changes(changes, origin)?;
                }
            }
            SkinEffect::Visibility { show, fade } => {
                let state = &mut states[index];
                let showing = show.unwrap_or(state.fade_hidden);
                show_fade(state, showing, fade);
            }
            SkinEffect::Move(x, y) => {
                move_window(source, x, y);
                let state = &mut states[index];
                state.skin.set_screen_position(x, y);
                let sel = &mut state.selection;
                (sel.x, sel.y) = (x, y);
                let [sx, sy] = sel.placement.moved(
                    (x, y),
                    (state.skin.width, state.skin.height),
                    sel.auto_select_screen,
                );
                if sel.save_position
                    && let (Some(profile), Some(config)) = (self.profile, self.config(sel))
                {
                    write_ini(profile, &config, "WindowX", &sx)?;
                    write_ini(profile, &config, "WindowY", &sy)?;
                }
            }
            SkinEffect::Placement { position, anchor } => {
                let state = &mut states[index];
                state.selection.placement.set(
                    position.as_ref().map(|(x, y)| (x.as_str(), y.as_str())),
                    anchor.as_ref().map(|(x, y)| (x.as_str(), y.as_str())),
                )?;
                let (x, y) = state
                    .selection
                    .placement
                    .resolve((state.skin.width, state.skin.height));
                move_window(source, x, y);
                (state.selection.x, state.selection.y) = (x, y);
                state.skin.set_screen_position(x, y);
                if let (Some(profile), Some(config)) = (self.profile, self.config(&state.selection))
                {
                    for (pair, xkey, ykey) in [
                        (position, "WindowX", "WindowY"),
                        (anchor, "AnchorX", "AnchorY"),
                    ] {
                        if let Some((x, y)) = pair {
                            write_ini(profile, &config, xkey, &x)?;
                            write_ini(profile, &config, ykey, &y)?;
                        }
                    }
                }
            }
            SkinEffect::WindowFlag(key, value) => {
                let state = &mut states[index];
                let flag = match key {
                    "ClickThrough" => &mut state.selection.click_through,
                    "Draggable" => &mut state.selection.draggable,
                    "SnapEdges" => &mut state.selection.snap_edges,
                    "KeepOnScreen" => &mut state.selection.keep_on_screen,
                    _ => &mut state.selection.auto_select_screen,
                };
                *flag = if value == -1 { !*flag } else { value != 0 };
                let enabled = *flag;
                if key == "ClickThrough" {
                    if enabled {
                        state.ensure_alpha()?;
                    }
                    unsafe {
                        let style = GetWindowLongPtrW(source, GWL_EXSTYLE);
                        let flag = WS_EX_TRANSPARENT as isize;
                        SetWindowLongPtrW(
                            source,
                            GWL_EXSTYLE,
                            if enabled { style | flag } else { style & !flag },
                        );
                    }
                } else if key == "Draggable" {
                    state.draggable = enabled;
                }
                if let (Some(profile), Some(config)) = (self.profile, self.config(&state.selection))
                {
                    write_ini(profile, &config, key, if enabled { "1" } else { "0" })?;
                }
            }
            SkinEffect::Clipboard(text) => set_clipboard(source, &text)?,
            SkinEffect::Deactivate(config) => {
                let config = config.map(|config| states[index].skin.config_target(&config, None).0);
                let found = self.find_target(states, index, config.as_deref());
                for target in found {
                    self.deactivate(&states[target], true)?;
                }
            }
            SkinEffect::Refresh(config) => {
                let config = config.map(|config| states[index].skin.config_target(&config, None).0);
                let targets = self.find_target(states, index, config.as_deref());
                self.refresh_targets(states, targets, trace);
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
                self.refresh_targets(states, targets, trace);
            }
            SkinEffect::Update => states[index].update(true)?,
            SkinEffect::Activate {
                config,
                file,
                toggle,
            } => {
                let root = self.root.ok_or("ActivateConfig needs a skin root")?;
                let (config, file) = states[index].skin.config_target(&config, file.as_deref());
                let current = self
                    .find_target(states, index, Some(&config))
                    .first()
                    .copied();
                if toggle && let Some(i) = current {
                    return self.deactivate(&states[i], true);
                }
                let mut next = current
                    .map_or(&selection, |i| &states[i].selection)
                    .configured(root, &config, file.as_deref())?;
                if current.is_none()
                    && let Some(profile) = self.profile
                {
                    next.restore_settings(profile, &config, cursor_position())?;
                }
                if let Some(i) = current
                    && states[i].selection.path == next.path
                {
                    show_fade(&mut states[i], true, false);
                    return Ok(());
                }
                let (skin, _) = Skin::load_selected(&next, Some(root))?;
                self.add(states, next, skin, None, trace)?;
                if let Some(i) = current {
                    unsafe { DestroyWindow(states[i].window) };
                }
                if let Some(profile) = self.profile {
                    let active = &states.last().ok_or("Missing activated skin")?.selection;
                    write_ini(
                        profile,
                        &config,
                        "Active",
                        &active.active_index()?.to_string(),
                    )?;
                    if active.save_position {
                        for (key, coordinate) in [("WindowX", active.x), ("WindowY", active.y)] {
                            if read_ini(profile, &config, key)?.is_empty() {
                                write_ini(profile, &config, key, &coordinate.to_string())?;
                            }
                        }
                    }
                }
            }
            SkinEffect::WriteKey(values) => {
                let path = if values.len() == 3 {
                    selection.path.clone()
                } else {
                    states[index].skin.folder.join(values[3..].join(" "))
                };
                if path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(format!("!WriteKeyValue: Invalid path {}", path.display()));
                }
                let canonical =
                    std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let within_root = self
                    .root
                    .and_then(|root| std::fs::canonicalize(root).ok())
                    .is_some_and(|root| canonical.starts_with(root));
                let current_file = std::fs::canonicalize(&selection.path)
                    .is_ok_and(|current| current == canonical);
                let within_settings = self
                    .profile
                    .and_then(Path::parent)
                    .and_then(|p| std::fs::canonicalize(p).ok())
                    .is_some_and(|p| canonical.starts_with(p));
                if !(within_root || within_settings || current_file) {
                    return Err(format!(
                        "!WriteKeyValue: Outside skin and settings directories: {}",
                        path.display()
                    ));
                }
                let info = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
                if !info.is_file() || info.permissions().readonly() {
                    return Err(format!(
                        "!WriteKeyValue: File is not writable: {}",
                        path.display()
                    ));
                }
                write_ini(&canonical, &values[0], &values[1], &values[2])?;
            }
        }
        Ok(())
    }

    fn deactivate(&self, state: &WindowState, persist: bool) -> Result<(), String> {
        if persist
            && let Some(profile) = self.profile
            && let Some(config) = self.config(&state.selection)
        {
            write_ini(profile, &config, "Active", "0")?;
        }
        // SAFETY: All windows belong to the current message loop.
        unsafe { DestroyWindow(state.window) };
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
            state.cancel_delays();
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
            if skin.blur.enabled || state.skin.blur.enabled {
                skin.blur.apply(state.window);
            }
            skin.fade_duration = selected.fade_duration;
            state.skin = skin;
            state.selection = selected;
            state.tick = 0;
            state.apply_changes(initial, ActionOrigin::Automatic)?;
            state.update(false)?;
            let dimensions = format!("{}x{}", state.skin.width, state.skin.height);
            return record_profile(trace, "reloaded", &state.selection, &dimensions);
        }
        let hidden = state.fade_hidden;
        let previous = state.window;
        self.add(states, selected, skin, None, trace)?;
        // Keep the live widget until the replacement has loaded its plugins and drawn a frame.
        unsafe { DestroyWindow(previous) };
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
        self.refresh_targets(states, changed, trace);
    }

    fn refresh_targets(
        &self,
        states: &mut Vec<Box<WindowState>>,
        targets: Vec<usize>,
        trace: &mut Option<File>,
    ) {
        for index in targets {
            if let Err(error) = self.refresh(states, index, trace) {
                let _ = record_profile(trace, "error", &states[index].selection, &error);
                if self.using_profile && trace.is_none() {
                    log_skin_error(&states[index].selection.path, &error);
                }
                eprintln!("Could not reload changed skin: {error}");
            }
        }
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

pub(crate) fn read_ini(file: &Path, section: &str, key: &str) -> Result<String, String> {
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

#[derive(Default)]
struct CursorCache(HashMap<PathBuf, HCURSOR>);
impl Drop for CursorCache {
    fn drop(&mut self) {
        for &cursor in self.0.values().filter(|h| !h.is_null()) {
            unsafe {
                DestroyCursor(cursor);
            }
        }
    }
}

impl WindowState {
    fn set_cursor_at(&mut self, x: i32, y: i32) {
        let name = self.skin.cursor_name(x, y);
        if name.contains('.')
            && let Some(file) = self.skin.cursor_file(name)
        {
            let handle = *self
                .cursors
                .0
                .entry(file.clone())
                .or_insert_with(|| unsafe { LoadCursorFromFileW(wide(&file).as_ptr()) });
            if !handle.is_null() {
                unsafe {
                    SetCursor(handle);
                }
                return;
            }
        }
        let system = match name {
            "hand" => IDC_HAND,
            "text" => IDC_IBEAM,
            "help" => IDC_HELP,
            "busy" => IDC_APPSTARTING,
            "cross" => IDC_CROSS,
            "pen" => 32631usize as *const u16,
            "no" => IDC_NO,
            "size_all" => IDC_SIZEALL,
            "size_nesw" => IDC_SIZENESW,
            "size_ns" => IDC_SIZENS,
            "size_nwse" => IDC_SIZENWSE,
            "size_we" => IDC_SIZEWE,
            "uparrow" => IDC_UPARROW,
            "wait" => IDC_WAIT,
            _ => IDC_ARROW,
        };
        unsafe {
            SetCursor(LoadCursorW(null_mut(), system));
        }
    }

    fn ensure_alpha(&mut self) -> Result<(), String> {
        if self.alpha.is_some() {
            return Ok(());
        }
        let mut alpha = AlphaSurface::new(self.skin.width, self.skin.height)?;
        unsafe {
            let style = GetWindowLongPtrW(self.window, GWL_EXSTYLE);
            SetLastError(0);
            if SetWindowLongPtrW(self.window, GWL_EXSTYLE, style | WS_EX_LAYERED as isize) == 0
                && GetLastError() != 0
            {
                return Err(last_error("SetWindowLongPtrW"));
            }
        }
        alpha.present(self.window, self.current_alpha(), &self.skin)?;
        self.alpha = Some(alpha);
        Ok(())
    }

    fn target_alpha(&self) -> u8 {
        if self.fade_hidden {
            return 0;
        }
        match (self.selection.on_hover, self.inside) {
            (1, true) => 0,
            (2, true) | (3, false) => 255,
            _ => self.opacity,
        }
    }

    fn current_alpha(&self) -> u8 {
        self.fade.as_ref().map_or_else(
            || self.target_alpha(),
            |f| {
                let t = (f.start.elapsed().as_secs_f32() * 1000.
                    / self.skin.fade_duration.max(1) as f32)
                    .clamp(0., 1.);
                (f32::from(f.from) + (f32::from(f.to) - f32::from(f.from)) * t).round() as u8
            },
        )
    }

    fn transition(&mut self, from: u8, animate: bool) {
        let to = self.target_alpha();
        if (animate && from != to || to < 255)
            && self.alpha.is_none()
            && self.ensure_alpha().is_err()
        {
            return;
        }
        self.fade = None;
        unsafe {
            KillTimer(self.window, FADE_TIMER);
            if animate
                && from != to
                && self.skin.fade_duration > 0
                && let Some(alpha) = &self.alpha
            {
                let _ = alpha.submit(self.window, from);
                if SetTimer(self.window, FADE_TIMER, 15, None) != 0 {
                    self.fade = Some(Fade {
                        start: std::time::Instant::now(),
                        from,
                        to,
                    });
                    return;
                }
            }
            if let Some(alpha) = &self.alpha {
                let _ = alpha.submit(self.window, to);
            }
            if self.fade_hidden {
                ShowWindow(self.window, SW_HIDE);
            }
        }
    }

    fn cancel_delays(&mut self) {
        for (timer, _) in self.delayed.drain() {
            unsafe {
                KillTimer(self.window, timer);
            }
        }
    }

    fn resume_delay(&mut self, timer: usize) {
        let Some((commands, origin)) = self.delayed.remove(&timer) else {
            return;
        };
        unsafe {
            KillTimer(self.window, timer);
        }
        let origin = if origin == ActionOrigin::User {
            origin
        } else {
            ActionOrigin::DelayedAutomatic
        };
        let changes = self.skin.resume_actions(commands, self.tick);
        if let Err(error) = self.apply_changes(changes, origin) {
            self.error = Some(error);
        }
    }
    fn update(&mut self, force_present: bool) -> Result<(), String> {
        // SAFETY: GetLocalTime initializes the SYSTEMTIME passed by reference.
        let time = unsafe {
            let mut time = std::mem::zeroed();
            GetLocalTime(&mut time);
            time
        };
        self.tick += 1;
        let mut changes = self.skin.update(self.tick, &time);
        if let Some(error) = self.skin.script_error.take() {
            return Err(error);
        }
        if let Some(trace) = &mut self.trace {
            writeln!(
                trace,
                "{},{:02}:{:02}:{:02}",
                self.tick, time.wHour, time.wMinute, time.wSecond
            )
            .map_err(|error| error.to_string())?;
        }
        changes.drawing_changed |= force_present;
        self.apply_changes(changes, ActionOrigin::Automatic)
    }

    fn apply_changes(&mut self, changes: SkinChanges, origin: ActionOrigin) -> Result<(), String> {
        let moving = self.skin.has_active_transitions();
        if moving != self.transition_timer {
            if moving {
                if unsafe {
                    SetTimer(
                        self.window,
                        TRANSITION_TIMER,
                        self.skin.bitmap_transition_ms.unwrap_or(100),
                        None,
                    )
                } == 0
                {
                    return Err(last_error("SetTimer"));
                }
            } else {
                unsafe { KillTimer(self.window, TRANSITION_TIMER) };
            }
            self.transition_timer = moving;
        }
        if !changes.effects.is_empty() {
            // SAFETY: This wakes GetMessage if the callback was invoked by a sent Win32 message.
            unsafe { PostMessageW(self.window, RUN_ACTIONS, 0, 0) };
        }
        self.effects
            .extend(changes.effects.into_iter().map(|effect| (effect, origin)));
        let new_opacity = changes.opacity.filter(|opacity| *opacity != self.opacity);
        let size = (self.skin.width, self.skin.height);
        let resize = self.alpha_size != size;
        if !changes.drawing_changed && new_opacity.is_none() && !resize {
            return Ok(());
        }
        if let Some(opacity) = new_opacity {
            if opacity < 255 {
                self.ensure_alpha()?;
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
        let opacity = self.current_alpha();
        if let Some(alpha) = &mut self.alpha {
            let skin = &self.skin;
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
        let origin = if input {
            ActionOrigin::User
        } else {
            ActionOrigin::Automatic
        };
        if let Err(error) = self.apply_changes(changes, origin) {
            self.error = Some(error);
        }
    }

    fn button_pointer(&mut self, message: u32, point: (i32, i32)) {
        if !self.skin.has_buttons {
            return;
        }
        let hit = if matches!(message, WM_MOUSELEAVE | WM_CAPTURECHANGED) {
            None
        } else {
            self.skin.hit_meter(point.0, point.1, |m| {
                matches!(&m.kind, MeterKind::Image { frame: Some(_), .. })
            })
        };
        if message == WM_LBUTTONDOWN {
            self.pressed_button = hit;
        }
        if matches!(message, WM_LBUTTONUP | WM_CAPTURECHANGED) {
            self.pressed_button = None;
        }
        let mut changed = false;
        for (i, meter) in self.skin.meters.iter_mut().enumerate() {
            let MeterKind::Image {
                frame: Some(frame),
                image: Some(img),
                ..
            } = &mut meter.kind
            else {
                continue;
            };
            let (w, h) = img.size();
            let idx = if hit == Some(i) {
                if self.pressed_button == Some(i) {
                    1
                } else if self.pressed_button.is_none() {
                    2
                } else {
                    0
                }
            } else {
                0
            };
            let next = if w >= h {
                let width = w / 3;
                [idx * width, 0, (idx + 1) * width, h]
            } else {
                let height = h / 3;
                [0, idx * height, w, (idx + 1) * height]
            };
            changed |= *frame != next;
            *frame = next;
        }
        if changed
            && let Err(error) = self.apply_changes(
                SkinChanges {
                    drawing_changed: true,
                    ..Default::default()
                },
                ActionOrigin::User,
            )
        {
            self.error = Some(error);
        }
    }
    fn mouse_over(&mut self, point: Option<(i32, i32)>) {
        let entering = point.is_some();
        if self.inside != entering {
            let from = self.current_alpha();
            self.inside = entering;
            if !self.fade_hidden && self.selection.on_hover != 0 {
                self.transition(from, true);
                if self.selection.on_hover == 1 {
                    unsafe {
                        if entering {
                            SetTimer(self.window, HOVER_CHECK_TIMER, 100, None);
                        } else {
                            KillTimer(self.window, HOVER_CHECK_TIMER);
                        }
                    }
                }
            }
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
    if let Some(package) = std::env::args_os().nth(1).map(PathBuf::from)
        && package
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rmskin"))
    {
        let exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("SkinInstaller.exe");
        std::process::Command::new(exe)
            .arg(package)
            .arg("--profile")
            .arg(crate::controller::default_profile()?)
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    if crate::controller::send_if_command()? {
        return Ok(());
    }
    let options = Options::from_args()?;
    if let Some(profile) = &options.profile {
        // This runs at startup, before creating any worker threads. Helpers inherit their owning profile.
        unsafe {
            std::env::set_var(
                "RAINMETER_RUST_PROFILE",
                std::path::absolute(profile).map_err(|e| e.to_string())?,
            );
        }
    }
    crate::plugins::set_profile_path(options.profile.as_deref())?;
    let _net_stats = crate::skin::network_stats_profile(options.profile.as_deref());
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
    let (root, selections, mut errors) = if let Some(path) = &profile_path {
        let profile = Profile::read(path)?;
        (Some(profile.root), profile.selections, profile.errors)
    } else {
        let selection = Selection {
            path: options.skin.ok_or("missing skin path")?,
            x: options.x,
            y: options.y,
            placement: crate::skin::profile::Placement::pixels(options.x, options.y),
            auto_select_screen: false,
            z: 0,
            alpha: 255,
            on_hover: 0,
            fade_duration: 250,
            click_through: false,
            draggable: true,
            save_position: true,
            profile_drag_groups: Vec::new(),
            snap_edges: false,
            keep_on_screen: false,
            settings_dir: None,
            program_dir: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf)),
        };
        (options.skins_root, vec![selection], Vec::new())
    };
    let mut prepared = Vec::new();
    let log_skips = using_profile && !options.check && profile_trace.is_none();
    if let Some(path) = &profile_path {
        for error in &errors {
            record_entry(&mut profile_trace, "error", path, error)?;
            if log_skips {
                log_skin_error(path, error);
            }
        }
    }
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
                if log_skips {
                    log_skin_error(&selection.path, &error);
                }
                errors.push(error);
            }
        }
    }
    if prepared.is_empty() && (!using_profile || !errors.is_empty()) {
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
        return if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        };
    }
    let _com = ComApartment::initialize()?;
    let control = profile_path
        .as_deref()
        .map(|profile| {
            crate::controller::Controller::new(
                profile,
                read_ini(profile, "Rainmeter", "TrayIcon").unwrap_or_default() != "0",
            )
        })
        .transpose()?;
    let _query_window = profile_path
        .as_deref()
        .zip(root.as_deref())
        .map(|(profile, skins)| crate::query::QueryWindow::new(profile, skins))
        .transpose()?;
    let mut administration = administration::Administration::new(profile_path.as_deref());
    if let Some(controller) = &control {
        controller.game_timer(administration.monitor_games());
    }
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
                let path = selection.path.clone();
                if let Err(error) = runtime.add(
                    &mut states,
                    selection,
                    skin,
                    trace.take(),
                    &mut profile_trace,
                ) {
                    record_entry(&mut profile_trace, "error", &path, &error)?;
                    if log_skips {
                        log_skin_error(&path, &error);
                    }
                    errors.push(format!("{}: {error}", path.display()));
                }
            }
            if states.is_empty() && (!using_profile || !errors.is_empty()) {
                return Err(errors.join("\n"));
            }
            runtime.dispatch(&mut states, &mut profile_trace);
            let mut message = std::mem::zeroed();
            let mut reload_at: Option<std::time::Instant> = None;
            'messages: while count.get() != 0 || control.is_some() {
                for event in crate::controller::take() {
                    if let Err(error) = administration.handle(
                        event,
                        &runtime,
                        &mut states,
                        &mut profile_trace,
                        control.as_ref(),
                    ) {
                        eprintln!("{error}");
                        if let Some(path) = runtime.profile {
                            log_skin_error(path, &error);
                        }
                    }
                    runtime.dispatch(&mut states, &mut profile_trace);
                }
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

pub(crate) fn log_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join(r"Rainmeter Rust\logs\skin-errors.log"),
    )
}

fn log_skin_error(path: &Path, message: &str) {
    log_message(path, "ERROR", message);
}

fn log_message(path: &Path, level: &str, message: &str) {
    let Some(log) = log_path() else {
        return;
    };
    let Some(dir) = log.parent() else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if std::fs::metadata(&log).is_ok_and(|m| m.len() >= 512 * 1024) {
        let _ = std::fs::rename(&log, dir.join("skin-errors.previous.log"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        let mut now = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut now) };
        let _ = writeln!(
            file,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}\t{level}\t{}\t{}",
            now.wYear,
            now.wMonth,
            now.wDay,
            now.wHour,
            now.wMinute,
            now.wSecond,
            path.display(),
            message.replace(['\r', '\n', '\t'], " ")
        );
    }
}

fn record_profile(
    trace: &mut Option<File>,
    marker: &str,
    selection: &Selection,
    message: &str,
) -> Result<(), String> {
    record_entry(trace, marker, &selection.path, message)
}

fn record_entry(
    trace: &mut Option<File>,
    marker: &str,
    path: &Path,
    message: &str,
) -> Result<(), String> {
    if let Some(trace) = trace {
        writeln!(
            trace,
            "{marker}\t{}\t{}",
            path.display(),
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
        DRAG_SELECTION.with_borrow_mut(|windows| windows.insert(window, false));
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
        if !state.is_null()
            && matches!(
                message,
                WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_MOUSELEAVE | WM_CAPTURECHANGED
            )
        {
            (*state).button_pointer(message, mouse_point(lparam));
        }
        match message {
            SNAPSHOT_TRACE if !state.is_null() => {
                let state = &mut *state;
                if let Some(trace) = &mut state.diagnostic_trace {
                    let _ = state.skin.write_snapshot(trace, state.tick);
                }
                0
            }
            WM_TIMER if wparam >= FIRST_DELAY_TIMER && !state.is_null() => {
                (*state).resume_delay(wparam);
                0
            }
            WM_TIMER if wparam == TRANSITION_TIMER && !state.is_null() => {
                let state = &mut *state;
                let changed = state.skin.advance_transitions(std::time::Instant::now());
                if let Err(error) = state.apply_changes(
                    SkinChanges {
                        drawing_changed: changed,
                        ..Default::default()
                    },
                    ActionOrigin::Automatic,
                ) {
                    state.error = Some(error);
                }
                0
            }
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
            WM_TIMER if wparam == HOVER_CHECK_TIMER && !state.is_null() => {
                let (x, y) = cursor_position();
                let (left, top) = window_position(window);
                let state = &mut *state;
                if x < left
                    || y < top
                    || x >= left.saturating_add(state.skin.width)
                    || y >= top.saturating_add(state.skin.height)
                {
                    state.mouse_over(None);
                }
                0
            }
            WM_TIMER if wparam == FADE_TIMER && !state.is_null() => {
                let state = &mut *state;
                if let Some(fade) = &state.fade {
                    let value = state.current_alpha();
                    if let Some(alpha) = &state.alpha {
                        let _ = alpha.submit(window, value);
                    }
                    if fade.start.elapsed().as_millis() >= u128::from(state.skin.fade_duration) {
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
                let (x, y) = cursor_position();
                let (left, top) = window_position(window);
                if (*state).selection.on_hover != 1
                    || x < left
                    || y < top
                    || x >= left.saturating_add((*state).skin.width)
                    || y >= top.saturating_add((*state).skin.height)
                {
                    (*state).mouse_over(None);
                }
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
            WM_ACTIVATE if !state.is_null() => {
                let action = if wparam as u16 == WA_INACTIVE as u16 {
                    (*state).skin.lifecycle.unfocus.clone()
                } else {
                    (*state).skin.lifecycle.focus.clone()
                };
                if !action.is_empty() {
                    (*state).invoke(&action, false);
                }
                DefWindowProcW(window, message, wparam, lparam)
            }
            WM_POWERBROADCAST if !state.is_null() && wparam == PBT_APMRESUMEAUTOMATIC as usize => {
                let action = (*state).skin.lifecycle.wake.clone();
                if !action.is_empty() {
                    (*state).invoke(&action, false);
                }
                1
            }
            WM_ACTIVATEAPP if wparam == 0 => {
                clear_drag_selection();
                DefWindowProcW(window, message, wparam, lparam)
            }
            WM_LBUTTONDOWN if !state.is_null() => {
                if GetKeyState(VK_CONTROL as i32) < 0 && GetKeyState(VK_MENU as i32) < 0 {
                    (*state).toggle_drag_selection = true;
                    (*state).suppress_click = true;
                    PostMessageW(window, RUN_ACTIONS, 0, 0);
                    return 0;
                }
                let selected = is_drag_selected(window);
                if !selected {
                    clear_drag_selection();
                }
                let (x, y) = mouse_point(lparam);
                if let Some(action) = (*state).skin.mouse_command(MouseAction::LeftDown, x, y) {
                    (*state).invoke(&action, true);
                    return 0;
                }
                let skin = &(*state).skin;
                if selected
                    || ((*state).draggable
                        && skin.mouse_at(MouseAction::Left, x, y).is_none()
                        && skin.mouse_at(MouseAction::Double, x, y).is_none())
                {
                    ReleaseCapture();
                    SendMessageW(window, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
                }
                0
            }
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK | WM_XBUTTONDOWN | WM_XBUTTONUP
            | WM_XBUTTONDBLCLK
                if !state.is_null() =>
            {
                (*state).hide_tooltip();
                if message == WM_LBUTTONUP
                    && (std::mem::take(&mut (*state).suppress_click) || is_drag_selected(window))
                {
                    return 0;
                }
                let (x, y) = mouse_point(lparam);
                let event = match message {
                    WM_LBUTTONUP => MouseAction::Left,
                    WM_LBUTTONDBLCLK => MouseAction::Double,
                    WM_RBUTTONUP => MouseAction::Right,
                    WM_RBUTTONDOWN => MouseAction::RightDown,
                    WM_RBUTTONDBLCLK => MouseAction::RightDouble,
                    WM_MBUTTONDOWN => MouseAction::MiddleDown,
                    WM_MBUTTONUP => MouseAction::Middle,
                    WM_MBUTTONDBLCLK => MouseAction::MiddleDouble,
                    WM_XBUTTONUP if (wparam >> 16) == 1 => MouseAction::X1Up,
                    WM_XBUTTONDOWN if (wparam >> 16) == 1 => MouseAction::X1Down,
                    WM_XBUTTONDBLCLK if (wparam >> 16) == 1 => MouseAction::X1Double,
                    WM_XBUTTONDOWN => MouseAction::X2Down,
                    WM_XBUTTONUP => MouseAction::X2Up,
                    _ => MouseAction::X2Double,
                };
                if message == WM_RBUTTONUP && GetKeyState(VK_CONTROL as i32) < 0 {
                    (*state)
                        .effects
                        .push((SkinEffect::Menu(false), ActionOrigin::User));
                } else if let Some(action) = (*state).skin.mouse_command(event, x, y) {
                    (*state).invoke(&action, true);
                } else if message == WM_RBUTTONUP {
                    (*state)
                        .effects
                        .push((SkinEffect::Menu(false), ActionOrigin::User));
                }
                isize::from(matches!(
                    message,
                    WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK
                ))
            }
            WM_CONTEXTMENU if !state.is_null() => {
                (*state)
                    .effects
                    .push((SkinEffect::Menu(false), ActionOrigin::User));
                PostMessageW(window, RUN_ACTIONS, 0, 0);
                0
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if !state.is_null() => {
                let (x, y) = mouse_point(lparam);
                let (left, top) = window_position(window);
                let event = if message == WM_MOUSEHWHEEL {
                    if (wparam >> 16) as i16 > 0 {
                        MouseAction::WheelRight
                    } else {
                        MouseAction::WheelLeft
                    }
                } else if (wparam >> 16) as i16 > 0 {
                    MouseAction::WheelUp
                } else {
                    MouseAction::WheelDown
                };
                if let Some(action) = (*state).skin.mouse_command(event, x - left, y - top) {
                    (*state).invoke(&action, true);
                }
                0
            }
            WM_SETCURSOR if !state.is_null() && (lparam as u16) == HTCLIENT as u16 => {
                let (x, y) = cursor_position();
                let (left, top) = window_position(window);
                (*state).set_cursor_at(x - left, y - top);
                1
            }
            WM_ENTERSIZEMOVE if !state.is_null() => {
                (*state).drag_origin = Some(window_position(window));
                0
            }
            WM_MOVING if !state.is_null() && lparam != 0 => {
                constrain_drag(window, &mut *(lparam as *mut RECT), &(*state).selection);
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
                DRAG_SELECTION.with_borrow_mut(|windows| windows.remove(&window));
                KillTimer(window, UPDATE_TIMER);
                KillTimer(window, FADE_TIMER);
                if !state.is_null() && (*state).window == window {
                    let action = (*state).skin.lifecycle.close.clone();
                    if !action.is_empty() {
                        (*state).invoke(&action, false);
                    }
                    (*state).cancel_delays();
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

fn constrain_drag(window: HWND, rect: &mut RECT, selection: &Selection) {
    let snap = selection.snap_edges && unsafe { GetKeyState(VK_CONTROL as i32) } >= 0;
    let keep = selection.keep_on_screen && !is_drag_selected(window);
    if !snap && !keep {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    unsafe {
        let monitor = MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
    }
    let work = info.rcWork;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let mut dx = None;
    let mut dy = None;
    if snap {
        let nearer = |best: &mut Option<i32>, delta: i32| {
            if (-10..=10).contains(&delta) && best.is_none_or(|n| delta.abs() < n.abs()) {
                *best = Some(delta);
            }
        };
        nearer(&mut dx, work.left - rect.left);
        nearer(&mut dx, work.right - rect.right);
        nearer(&mut dy, work.top - rect.top);
        nearer(&mut dy, work.bottom - rect.bottom);
        DRAG_SELECTION.with_borrow(|windows| {
            for (&other, &selected) in windows {
                if other == window || selected || unsafe { IsWindowVisible(other) } == 0 {
                    continue;
                }
                let mut neighbor: RECT = unsafe { std::mem::zeroed() };
                if unsafe { GetWindowRect(other, &mut neighbor) } == 0 {
                    continue;
                }
                if rect.top < neighbor.bottom && rect.bottom > neighbor.top {
                    nearer(&mut dx, neighbor.left - rect.right);
                    nearer(&mut dx, neighbor.right - rect.left);
                }
                if rect.left < neighbor.right && rect.right > neighbor.left {
                    nearer(&mut dy, neighbor.top - rect.bottom);
                    nearer(&mut dy, neighbor.bottom - rect.top);
                }
            }
        });
    }
    rect.left += dx.unwrap_or_default();
    rect.top += dy.unwrap_or_default();
    if keep {
        rect.left = rect
            .left
            .clamp(work.left, (work.right - width).max(work.left));
        rect.top = rect
            .top
            .clamp(work.top, (work.bottom - height).max(work.top));
    }
    rect.right = rect.left + width;
    rect.bottom = rect.top + height;
}

fn show_fade(state: &mut WindowState, showing: bool, animate: bool) {
    let from = state.current_alpha();
    state.fade_hidden = !showing;
    if showing {
        unsafe {
            ShowWindow(state.window, SW_SHOWNOACTIVATE);
        }
    }
    state.transition(from, animate);
}

fn set_clipboard(window: HWND, text: &str) -> Result<(), String> {
    use windows_sys::Win32::System::{DataExchange::*, Memory::*};
    let words = wide(text);
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, words.len() * size_of::<u16>());
        if block.is_null() {
            return Err(last_error("GlobalAlloc"));
        }
        let ptr = GlobalLock(block);
        if ptr.is_null() {
            windows_sys::Win32::Foundation::GlobalFree(block);
            return Err(last_error("GlobalLock"));
        }
        std::ptr::copy_nonoverlapping(words.as_ptr(), ptr.cast(), words.len());
        GlobalUnlock(block);
        if OpenClipboard(window) == 0 {
            windows_sys::Win32::Foundation::GlobalFree(block);
            return Err(last_error("OpenClipboard"));
        }
        let result = if EmptyClipboard() != 0 && !SetClipboardData(13, block).is_null() {
            Ok(())
        } else {
            let err = last_error("SetClipboardData");
            windows_sys::Win32::Foundation::GlobalFree(block);
            Err(err)
        };
        CloseClipboard();
        result
    }
}

fn popup(
    window: HWND,
    selection: &Selection,
    items: &[(String, String)],
    custom: bool,
) -> Option<String> {
    let on_off = |active: bool| if active { "0" } else { "1" };
    let standard = vec![
        ("Refresh skin".to_owned(), "!Refresh".to_owned()),
        ("Edit skin".into(), "!EditSkin".into()),
        ("Close skin".into(), "!DeactivateConfig".into()),
        ("Manage skins and layouts".into(), "!Manage".into()),
        ("Information".into(), "!About".into()),
        (
            format!(
                "Draggable {}",
                if selection.draggable { "(on)" } else { "(off)" }
            ),
            format!("!Draggable {}", on_off(selection.draggable)),
        ),
        (
            format!(
                "Click through {}",
                if selection.click_through {
                    "(on)"
                } else {
                    "(off)"
                }
            ),
            format!("!ClickThrough {}", on_off(selection.click_through)),
        ),
        (
            "Snap to edges".into(),
            format!("!SnapEdges {}", on_off(selection.snap_edges)),
        ),
        (
            "Keep on screen".into(),
            format!("!KeepOnScreen {}", on_off(selection.keep_on_screen)),
        ),
    ];
    let mut commands = standard;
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
            for (index, (title, _)) in commands.iter().enumerate() {
                AppendMenuW(menu, MF_STRING, index + 1, wide(title).as_ptr());
            }
            for (name, entries) in [
                (
                    "Position",
                    vec![
                        ("On desktop", "!ZPos -2"),
                        ("Bottom", "!ZPos -1"),
                        ("Normal", "!ZPos 0"),
                        ("Top", "!ZPos 1"),
                        ("Stay topmost", "!ZPos 2"),
                    ],
                ),
                (
                    "Opacity",
                    vec![
                        ("100%", "!SetTransparency 255"),
                        ("75%", "!SetTransparency 191"),
                        ("50%", "!SetTransparency 128"),
                        ("25%", "!SetTransparency 64"),
                    ],
                ),
            ] {
                let sub = CreatePopupMenu();
                if !sub.is_null() {
                    for (title, action) in entries {
                        commands.push((title.into(), action.into()));
                        AppendMenuW(sub, MF_STRING, commands.len(), wide(title).as_ptr());
                    }
                    AppendMenuW(menu, MF_POPUP, sub as usize, wide(name).as_ptr());
                }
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
        } else {
            commands.get(index).map(|(_, action)| action.clone())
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
    if let Some(image) = &skin.background_image {
        image.draw_background(dc, &panel, skin.background_margins);
    }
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
            let outline = match &meter.kind {
                MeterKind::Shape { layers } if layers.len() == 1 => layers[0].outline,
                _ => crate::shape::Outline::Rectangle(0.0),
            };
            if let Some(_clip) = crate::shape::Clip::for_outline(dc, &clip, outline) {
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
    if let Some(gradient) = &meter.background_gradient {
        crate::shape::draw(
            dc,
            &bounds,
            crate::shape::Outline::Rectangle(0.0),
            gradient,
            None,
        );
    }
    let base = |color| {
        if meter.background_gradient.is_none() {
            fill(dc, &bounds, color)
        }
    };
    match &meter.kind {
        MeterKind::ImageBar {
            image,
            fraction,
            horizontal,
            flip,
            border,
            tint,
            background,
            ..
        } => {
            base(*background);
            crate::image::ImageLayout::draw_bar(
                image,
                dc,
                &bounds,
                *fraction,
                *horizontal,
                *flip,
                *border,
                *tint,
            );
        }
        MeterKind::Line(graph) => {
            base(graph.background);
            graph.draw(dc, &bounds);
        }
        MeterKind::Bitmap(bitmap) => {
            base(bitmap.background);
            bitmap.draw(dc, &bounds);
        }
        MeterKind::Histogram { graph, background } => {
            base(*background);
            graph.draw(&bounds, |rect, color| fill(dc, &rect, color));
        }
        MeterKind::RoundLine {
            line,
            fraction,
            background,
        } => {
            base(*background);
            let _ = line.draw(dc, &bounds, *fraction as f32);
        }
        MeterKind::Box { color } => base(*color),
        MeterKind::Shape { layers } => {
            for layer in layers {
                if let Some(path) = &layer.path {
                    path.draw(
                        dc,
                        meter.x.saturating_add(x),
                        meter.y.saturating_add(y),
                        &layer.fill,
                        layer.stroke.as_ref().map(|(p, w)| (p, *w)),
                    );
                    continue;
                }
                let r = layer.bounds(meter.x.saturating_add(x), meter.y.saturating_add(y));
                crate::shape::draw(
                    dc,
                    &r,
                    layer.outline,
                    &layer.fill,
                    layer.stroke.as_ref().map(|(p, w)| (p, *w)),
                );
            }
        }
        MeterKind::Image {
            image,
            tint,
            background,
            frame,
            effects,
            rotation,
            layout,
        } => {
            base(*background);
            if let Some(image) = image {
                if let Some(rotation) = rotation {
                    image.draw_rotated(
                        dc,
                        &bounds,
                        rotation.pivot,
                        rotation.angle,
                        *tint,
                        *effects,
                    );
                    return;
                }
                let source = frame.map(|[left, top, right, bottom]| RECT {
                    left,
                    top,
                    right,
                    bottom,
                });
                if let Some(layout) = layout
                    && source.is_none()
                {
                    layout.draw(image, dc, &bounds, *tint, *effects);
                } else {
                    image.draw_effects(dc, &bounds, source, *tint, *effects);
                }
            }
        }
        MeterKind::Bar {
            fraction,
            color,
            background,
            horizontal,
            flip,
        } => {
            base(*background);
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
            vertical,
            background,
            ..
        } => {
            base(*background);
            let style = TextStyle {
                size: *size,
                color: *color,
                clip: *clip,
                antialias: *antialias,
                face,
                bold: *bold,
                italic: *italic,
                align: *align,
                vertical: *vertical,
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
                            vertical: style.vertical,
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
        crate::shape::draw(
            dc,
            rect,
            crate::shape::Outline::Rectangle(0.0),
            &crate::shape::Paint::Solid(color),
            None,
        );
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
    vertical: VerticalAlign,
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
                vertical: VerticalAlign::Top,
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
    let text_top = rect.top.saturating_add(
        style.vertical.offset(
            rect.bottom
                .saturating_sub(rect.top)
                .saturating_sub(max_height),
        ),
    );
    for (text, style, (width, height)) in runs {
        let right = x.saturating_add(width);
        let top = text_top.saturating_add((max_height - height) * 3 / 4);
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
                    | match style.vertical {
                        VerticalAlign::Top => DT_TOP,
                        VerticalAlign::Center => DT_VCENTER,
                        VerticalAlign::Bottom => DT_BOTTOM,
                    }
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

pub(crate) fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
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
