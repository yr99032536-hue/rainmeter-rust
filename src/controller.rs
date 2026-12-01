use crate::desktop::wide;
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::{
        DataExchange::COPYDATASTRUCT, Environment::GetCommandLineW, LibraryLoader::GetModuleHandleW,
    },
    UI::{Shell::*, WindowsAndMessaging::*},
};
use windows_sys::core::w;

const WAKE: u32 = WM_APP + 95;
const TRAY: u32 = WM_APP + 96;
const LIST: usize = 100;
const NAME: usize = 101;
const TOGGLE: usize = 102;
const REFRESH: usize = 103;
const LOAD: usize = 104;
const SAVE: usize = 105;
const GAME: usize = 106;
const INFO: usize = 107;
const AUTO: usize = 108;
const INSTALL: usize = 109;
const PROCESSES: usize = 110;
const START_LAYOUT: usize = 111;
const STOP_LAYOUT: usize = 112;
const APPLY_GAME: usize = 113;
const EDITOR: usize = 114;
const DEBUG_SETTING: usize = 115;
const SAVE_SETTINGS: usize = 116;
const ABOUT_VIEWS: [&str; 4] = ["Log", "Skins", "Plugins", "Version"];

thread_local! {
    static CONTROL: Cell<HWND> = const { Cell::new(null_mut()) };
    static DIAGNOSTICS: Cell<HWND> = const { Cell::new(null_mut()) };
    static MANAGER: Cell<HWND> = const { Cell::new(null_mut()) };
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

pub enum Event {
    Command(String),
    Application(String, Vec<String>),
    Toggle(String, String),
    Save(String),
    ProgramSettings(String, bool),
    ToggleGame,
    ToggleAuto,
    GameSettings(String, String, String),
    Install,
    CheckGame,
}

pub fn enqueue(event: Event) {
    EVENTS.with_borrow_mut(|q| q.push(event));
    let hwnd = CONTROL.get();
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, WAKE, 0, 0);
        }
    }
}
pub fn take() -> Vec<Event> {
    EVENTS.with_borrow_mut(std::mem::take)
}

pub fn default_profile() -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os("RAINMETER_RUST_PROFILE") {
        return Ok(value.into());
    }
    let portable = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("Rainmeter.ini");
    if portable.is_file() {
        return Ok(portable);
    }
    roaming_profile()
}
fn roaming_profile() -> Result<PathBuf, String> {
    Ok(
        PathBuf::from(std::env::var_os("APPDATA").ok_or("Missing APPDATA")?)
            .join("Rainmeter/Rainmeter.ini"),
    )
}
fn caption(profile: &Path) -> String {
    if roaming_profile().is_ok_and(|p| same_path(&p, profile)) {
        "Rainmeter control window".into()
    } else {
        format!(
            "Rainmeter control window [{}]",
            std::fs::canonicalize(profile)
                .unwrap_or_else(|_| profile.into())
                .display()
        )
        .to_lowercase()
    }
}
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
}

pub fn send_if_command() -> Result<bool, String> {
    let first = std::env::args_os().nth(1).unwrap_or_default();
    if !first.to_string_lossy().starts_with(['!', '[']) {
        return Ok(false);
    }
    unsafe {
        let line = GetCommandLineW();
        let mut end = 0;
        while *line.add(end) != 0 {
            end += 1;
        }
        let raw = String::from_utf16_lossy(std::slice::from_raw_parts(line, end));
        let raw = raw.trim_start();
        let tail = if let Some(quoted) = raw.strip_prefix('"') {
            quoted.split_once('"').map(|(_, args)| args)
        } else {
            raw.split_once(char::is_whitespace).map(|(_, args)| args)
        };
        let tail = tail.unwrap_or("").trim_start();
        let single = std::env::args_os().nth(1).unwrap_or_default();
        let command = if std::env::args_os().len() == 2 && tail.starts_with('"') {
            wide(single)
        } else {
            wide(tail)
        };
        let hwnd = FindWindowW(
            w!("DummyRainWClass"),
            wide(caption(&default_profile()?)).as_ptr(),
        );
        if hwnd.is_null() {
            return Err("Rainmeter is not running for this profile".into());
        }
        let cd = COPYDATASTRUCT {
            dwData: 1,
            cbData: (command.len() * 2)
                .try_into()
                .map_err(|_| "Command too long")?,
            lpData: command.as_ptr() as *mut c_void,
        };
        let mut ignored = 0;
        if SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            &cd as *const _ as isize,
            SMTO_ABORTIFHUNG,
            4000,
            &mut ignored,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    Ok(true)
}

pub struct Controller {
    hwnd: HWND,
}
impl Controller {
    pub fn new(profile: &Path, show_icon: bool) -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(null());
            for (class, proc) in [
                (
                    w!("DummyRainWClass"),
                    control_proc as unsafe extern "system" fn(_, _, _, _) -> _,
                ),
                (w!("RainmeterRustManager"), manager_proc),
            ] {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance,
                    lpszClassName: class,
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    hbrBackground: (windows_sys::Win32::Graphics::Gdi::COLOR_BTNFACE as usize + 1)
                        as _,
                    ..std::mem::zeroed()
                };
                if RegisterClassW(&wc) == 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
            }
            let title = wide(caption(profile));
            if !FindWindowW(w!("DummyRainWClass"), title.as_ptr()).is_null() {
                return Err("Rainmeter already runs this profile".into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("DummyRainWClass"),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            CONTROL.set(hwnd);
            DATA.with_borrow_mut(|d| d.tray = show_icon);
            if show_icon {
                tray_icon(hwnd, NIM_ADD);
            }
            Ok(Self { hwnd })
        }
    }
    pub fn game_timer(&self, enabled: bool) {
        unsafe {
            if enabled {
                SetTimer(self.hwnd, 1, 1000, None);
            } else {
                KillTimer(self.hwnd, 1);
            }
        }
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        unsafe {
            tray_icon(self.hwnd, NIM_DELETE);
            let m = MANAGER.get();
            if !m.is_null() {
                DestroyWindow(m);
            }
            CONTROL.set(null_mut());
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe fn tray_icon(hwnd: HWND, action: u32) {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        let tip = wide("Rainmeter Rust");
        data.szTip[..tip.len()].copy_from_slice(&tip);
        Shell_NotifyIconW(action, &data);
    }
}

unsafe extern "system" fn control_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COPYDATA if lp != 0 => {
                let data = &*(lp as *const COPYDATASTRUCT);
                let n = data.cbData as usize;
                if data.dwData != 1
                    || data.lpData.is_null()
                    || !(2..=131072).contains(&n)
                    || !n.is_multiple_of(2)
                {
                    return 0;
                }
                let units = std::slice::from_raw_parts(data.lpData.cast::<u16>(), n / 2);
                if let Some(raw) = units.strip_suffix(&[0])
                    && !raw.contains(&0)
                    && let Ok(command) = String::from_utf16(raw)
                    && command.trim_start().starts_with(['!', '['])
                {
                    enqueue(Event::Command(command));
                    return 1;
                }
                0
            }
            WM_TIMER => {
                enqueue(Event::CheckGame);
                0
            }
            WM_CLOSE => {
                enqueue(Event::Application("!quit".into(), vec![]));
                0
            }
            TRAY => {
                match lp as u32 {
                    WM_LBUTTONUP => enqueue(Event::Application("!manage".into(), vec![])),
                    WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(),
                    _ => {}
                };
                0
            }
            WAKE => 0,
            _ if DATA.with_borrow(|d| d.tray)
                && msg == RegisterWindowMessageW(w!("TaskbarCreated")) =>
            {
                tray_icon(h, NIM_ADD);
                0
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

pub fn tray_menu() {
    unsafe {
        let hwnd = CONTROL.get();
        if hwnd.is_null() {
            return;
        }
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (id, label) in [
            (1, "Manage skins and layouts"),
            (2, "Refresh all"),
            (3, "Game mode"),
            (4, "About and diagnostics"),
            (5, "Exit"),
        ] {
            AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
        }
        let mut p: POINT = std::mem::zeroed();
        GetCursorPos(&mut p);
        SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        match id {
            1 => enqueue(Event::Application("!manage".into(), vec![])),
            2 => enqueue(Event::Application("!refreshapp".into(), vec![])),
            3 => enqueue(Event::ToggleGame),
            4 => enqueue(Event::Application("!about".into(), vec![])),
            5 => enqueue(Event::Application("!quit".into(), vec![])),
            _ => {}
        }
    }
}

#[derive(Default)]
struct ManagerData {
    entries: Vec<(String, String)>,
    layouts: Vec<String>,
    tray: bool,
}
thread_local! {static DATA:RefCell<ManagerData>=RefCell::new(ManagerData::default());}

pub fn list_configs(root: &Path) -> Vec<(String, String)> {
    let mut stack = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(children) = std::fs::read_dir(&dir) else {
            continue;
        };
        for child in children.flatten() {
            let Ok(kind) = child.file_type() else {
                continue;
            };
            let path = child.path();
            if kind.is_dir() && !child.file_name().to_string_lossy().starts_with('@') {
                stack.push(path);
            } else if kind.is_file()
                && dir != root
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ini"))
            {
                files.push((
                    dir.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    child.file_name().to_string_lossy().into_owned(),
                ));
            }
        }
    }
    files.sort_by_cached_key(|(c, f)| (c.to_lowercase(), f.to_lowercase()));
    files
}
pub fn manage(
    root: &Path,
    profile: &Path,
    active: &[PathBuf],
    game: bool,
    auto: bool,
    game_settings: [&str; 3],
) {
    let files = list_configs(root);
    let mut layouts: Vec<_> = std::fs::read_dir(profile.parent().unwrap_or(root).join("Layouts"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("Rainmeter.ini").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    layouts.sort_by_key(|s| s.to_lowercase());
    unsafe {
        let mut h = MANAGER.get();
        if h.is_null() {
            h = CreateWindowExW(
                0,
                w!("RainmeterRustManager"),
                w!("Rainmeter Rust - Manage"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                650,
                686,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if h.is_null() {
                return;
            }
            MANAGER.set(h);
            child(h, w!("STATIC"), "Installed skins", 0, (12, 10, 360, 20), 0);
            child(
                h,
                w!("LISTBOX"),
                "",
                WS_BORDER | WS_VSCROLL | LBS_NOTIFY as u32,
                (12, 35, 600, 224),
                LIST,
            );
            child(
                h,
                w!("BUTTON"),
                "Load / unload",
                0,
                (12, 265, 132, 30),
                TOGGLE,
            );
            child(
                h,
                w!("BUTTON"),
                "Refresh all",
                0,
                (154, 265, 120, 30),
                REFRESH,
            );
            child(h, w!("BUTTON"), "Diagnostics", 0, (286, 265, 120, 30), INFO);
            child(
                h,
                w!("BUTTON"),
                "Install package...",
                0,
                (426, 265, 182, 30),
                INSTALL,
            );
            child(h, w!("STATIC"), "Layout name", 0, (12, 312, 110, 23), 0);
            child(
                h,
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWN as u32 | WS_VSCROLL,
                (128, 307, 248, 140),
                NAME,
            );
            child(h, w!("BUTTON"), "Load layout", 0, (385, 305, 108, 30), LOAD);
            child(h, w!("BUTTON"), "Save layout", 0, (502, 305, 110, 30), SAVE);
            child(h, w!("BUTTON"), "", 0, (12, 358, 246, 30), GAME);
            child(h, w!("BUTTON"), "", 0, (268, 358, 344, 30), AUTO);
            child(
                h,
                w!("STATIC"),
                "Game processes (use | between names)",
                0,
                (12, 402, 285, 20),
                0,
            );
            child(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | ES_AUTOHSCROLL as u32,
                (304, 399, 308, 24),
                PROCESSES,
            );
            child(
                h,
                w!("STATIC"),
                "On start: layout (blank unloads skins)",
                0,
                (12, 433, 285, 23),
                0,
            );
            child(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | ES_AUTOHSCROLL as u32,
                (304, 430, 308, 24),
                START_LAYOUT,
            );
            child(
                h,
                w!("STATIC"),
                "On stop: layout (blank restores)",
                0,
                (12, 464, 285, 23),
                0,
            );
            child(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | ES_AUTOHSCROLL as u32,
                (304, 461, 308, 24),
                STOP_LAYOUT,
            );
            child(
                h,
                w!("BUTTON"),
                "Save game settings",
                0,
                (416, 496, 196, 30),
                APPLY_GAME,
            );
            child(h, w!("STATIC"), "Skin editor", 0, (12, 544, 89, 22), 0);
            child(
                h,
                w!("EDIT"),
                "",
                WS_BORDER | ES_AUTOHSCROLL as u32,
                (112, 541, 500, 23),
                EDITOR,
            );
            child(
                h,
                w!("BUTTON"),
                "Debug logging",
                BS_AUTOCHECKBOX as u32,
                (12, 576, 180, 25),
                DEBUG_SETTING,
            );
            child(
                h,
                w!("BUTTON"),
                "Save program settings",
                0,
                (416, 573, 196, 30),
                SAVE_SETTINGS,
            );
        }
        let setting = |key| crate::desktop::read_ini(profile, "Rainmeter", key).unwrap_or_default();
        SetWindowTextW(
            GetDlgItem(h, EDITOR as i32),
            wide(setting("ConfigEditor")).as_ptr(),
        );
        SendMessageW(
            GetDlgItem(h, DEBUG_SETTING as i32),
            BM_SETCHECK,
            usize::from(setting("Debug").parse::<i32>().unwrap_or(0) != 0),
            0,
        );
        for (id, value) in [PROCESSES, START_LAYOUT, STOP_LAYOUT]
            .into_iter()
            .zip(game_settings)
        {
            SetWindowTextW(GetDlgItem(h, id as i32), wide(value).as_ptr());
        }
        let list = GetDlgItem(h, LIST as i32);
        let combo = GetDlgItem(h, NAME as i32);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
        for (config, file) in &files {
            let mark = if active.contains(&root.join(config).join(file)) {
                "[Loaded] "
            } else {
                ""
            };
            SendMessageW(
                list,
                LB_ADDSTRING,
                0,
                wide(format!("{mark}{config}\\{file}")).as_ptr() as isize,
            );
        }
        for layout in &layouts {
            SendMessageW(combo, CB_ADDSTRING, 0, wide(layout).as_ptr() as isize);
        }
        SetWindowTextW(
            GetDlgItem(h, GAME as i32),
            wide(if game {
                "Exit game mode"
            } else {
                "Enter game mode"
            })
            .as_ptr(),
        );
        SetWindowTextW(
            GetDlgItem(h, AUTO as i32),
            wide(if auto {
                "Disable full-screen game detection"
            } else {
                "Enable full-screen game detection"
            })
            .as_ptr(),
        );
        DATA.with_borrow_mut(|d| {
            d.entries = files;
            d.layouts = layouts
        });
        ShowWindow(h, SW_SHOWNORMAL);
        SetForegroundWindow(h);
    }
}
unsafe fn child(
    parent: HWND,
    class: *const u16,
    title: &str,
    style: u32,
    bounds: (i32, i32, i32, i32),
    id: usize,
) {
    let (x, y, w, h) = bounds;
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            class,
            wide(title).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
            x,
            y,
            w,
            h,
            parent,
            id as _,
            GetModuleHandleW(null()),
            null(),
        );
        SendMessageW(
            hwnd,
            WM_SETFONT,
            windows_sys::Win32::Graphics::Gdi::GetStockObject(
                windows_sys::Win32::Graphics::Gdi::DEFAULT_GUI_FONT,
            ) as usize,
            1,
        );
    }
}
unsafe extern "system" fn manager_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_DESTROY {
            MANAGER.set(null_mut());
            return 0;
        }
        if msg != WM_COMMAND {
            return DefWindowProcW(h, msg, wp, lp);
        }
        let id = wp & 65535;
        match id {
            TOGGLE | LIST if id == TOGGLE || wp >> 16 == LBN_DBLCLK as usize => {
                let idx = SendMessageW(GetDlgItem(h, LIST as i32), LB_GETCURSEL, 0, 0);
                if let Some((c, f)) = DATA.with_borrow(|d| d.entries.get(idx as usize).cloned()) {
                    enqueue(Event::Toggle(c, f));
                }
            }
            REFRESH => enqueue(Event::Application("!refreshapp".into(), vec![])),
            SAVE_SETTINGS => {
                let editor = GetDlgItem(h, EDITOR as i32);
                let mut buf = vec![0u16; GetWindowTextLengthW(editor) as usize + 1];
                let n = GetWindowTextW(editor, buf.as_mut_ptr(), buf.len() as i32);
                let debug =
                    SendMessageW(GetDlgItem(h, DEBUG_SETTING as i32), BM_GETCHECK, 0, 0) != 0;
                enqueue(Event::ProgramSettings(
                    String::from_utf16_lossy(&buf[..n as usize]),
                    debug,
                ));
            }
            APPLY_GAME => {
                let value = |id| {
                    let mut buf = vec![0u16; 2048];
                    let n = GetWindowTextW(
                        GetDlgItem(h, id as i32),
                        buf.as_mut_ptr(),
                        buf.len() as i32,
                    );
                    String::from_utf16_lossy(&buf[..n as usize])
                };
                enqueue(Event::GameSettings(
                    value(PROCESSES),
                    value(START_LAYOUT),
                    value(STOP_LAYOUT),
                ));
            }
            INSTALL => enqueue(Event::Install),
            INFO => enqueue(Event::Application("!about".into(), vec![])),
            GAME => enqueue(Event::ToggleGame),
            AUTO => enqueue(Event::ToggleAuto),
            LOAD | SAVE => {
                let mut name = [0u16; 260];
                let n = GetWindowTextW(GetDlgItem(h, NAME as i32), name.as_mut_ptr(), 260);
                let name = String::from_utf16_lossy(&name[..n as usize]);
                if !name.trim().is_empty() {
                    if id == LOAD {
                        enqueue(Event::Application("!loadlayout".into(), vec![name]));
                    } else {
                        enqueue(Event::Save(name));
                    }
                }
            }
            _ => {}
        };
        0
    }
}
pub fn manager_open() -> bool {
    !MANAGER.get().is_null()
}

pub fn select_manager_view(args: &[String]) {
    let h = MANAGER.get();
    if h.is_null() {
        return;
    }
    let view = args
        .first()
        .map(|a| a.to_ascii_lowercase())
        .unwrap_or_default();
    let id = match view.as_str() {
        "layouts" | "themes" => NAME,
        "gamemode" => PROCESSES,
        "settings" => EDITOR,
        _ => LIST,
    };
    unsafe {
        let control = GetDlgItem(h, id as i32);
        if id == LIST
            && let Some(config) = args.get(1)
        {
            let index = DATA.with_borrow(|d| {
                d.entries.iter().position(|(c, f)| {
                    c.eq_ignore_ascii_case(config)
                        && args
                            .get(2)
                            .is_none_or(|wanted| wanted.eq_ignore_ascii_case(f))
                })
            });
            if let Some(i) = index {
                SendMessageW(control, LB_SETCURSEL, i, 0);
            }
        }
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(control);
    }
}

pub fn diagnostics(text: &str) -> Result<(), String> {
    unsafe {
        let class = windows_sys::core::w!("RainmeterRustDiagnostics");
        let hinst = GetModuleHandleW(null());
        let existing = DIAGNOSTICS.get();
        let hwnd = if !existing.is_null() {
            existing
        } else {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(info_proc),
                hInstance: hinst,
                lpszClassName: class,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let h = CreateWindowExW(
                0,
                class,
                windows_sys::core::w!("Rainmeter Rust - Diagnostics"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                750,
                540,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            );
            if h.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            for (i, label) in ABOUT_VIEWS.iter().enumerate() {
                child(
                    h,
                    w!("BUTTON"),
                    label,
                    0,
                    (8 + 100 * i as i32, 4, 96, 25),
                    200 + i,
                );
            }
            child(
                h,
                windows_sys::core::w!("EDIT"),
                "",
                ES_MULTILINE as u32 | ES_READONLY as u32 | WS_VSCROLL | WS_HSCROLL,
                (0, 34, 720, 466),
                1,
            );
            DIAGNOSTICS.set(h);
            h
        };
        SetWindowTextW(GetDlgItem(hwnd, 1), wide(text).as_ptr());
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
    }
    Ok(())
}
unsafe extern "system" fn info_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_DESTROY {
            DIAGNOSTICS.set(null_mut());
        }
        if msg == WM_COMMAND
            && let Some(view) = (wp & 65535)
                .checked_sub(200)
                .and_then(|i| ABOUT_VIEWS.get(i))
        {
            enqueue(Event::Application(
                "!about".into(),
                vec![(*view).to_owned()],
            ));
            return 0;
        }
        if msg == WM_SIZE {
            let child = GetDlgItem(h, 1);
            if !child.is_null() {
                MoveWindow(
                    child,
                    0,
                    34,
                    lp as i32 & 65535,
                    ((lp as u32 >> 16) as i32 - 34).max(0),
                    1,
                );
            }
            return 0;
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}
