#![allow(
    clippy::vec_box,
    reason = "Win32 window procedures retain each boxed WindowState address"
)]
use super::*;
use crate::controller::{self, Controller, Event};

pub(super) struct Administration {
    game: bool,
    manual: bool,
    options: GameOptions,
}
#[derive(Default)]
struct GameOptions {
    full: bool,
    processes: Vec<String>,
    start: String,
    stop: String,
}
impl GameOptions {
    fn write(&self, profile: &Path) -> Result<(), String> {
        let path = profile.with_file_name("Rainmeter.data");
        let full = if self.full { "1" } else { "0" };
        let mode = if self.processes.is_empty() { "0" } else { "1" };
        let list = self.processes.join("|");
        let input = format!("{}{}{}{}{}", self.start, self.stop, full, mode, list);
        let hash = input
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .fold(0xcbf29ce484222325u64, |n, b| {
                (n ^ u64::from(b)).wrapping_mul(0x100000001b3)
            })
            .wrapping_add(527)
            .to_string();
        let mut entries = Vec::new();
        for (key, val) in [
            ("star", self.start.as_str()),
            ("stop", self.stop.as_str()),
            ("full", full),
            ("mode", mode),
            ("list", list.as_str()),
        ] {
            entries.extend(wide(format!(
                "{key}{hash}={}",
                if val.is_empty() { &hash } else { val }
            )));
        }
        entries.push(0);
        unsafe {
            if windows_sys::Win32::System::WindowsProgramming::WritePrivateProfileSectionW(
                windows_sys::core::w!("GameMode_v1"),
                entries.as_ptr(),
                wide(path).as_ptr(),
            ) == 0
            {
                return Err(io::Error::last_os_error().to_string());
            }
        }
        Ok(())
    }
    fn read(profile: &Path) -> Self {
        let Some(dir) = profile.parent() else {
            return Self::default();
        };
        let path = dir.join("Rainmeter.data");
        let mut keys = vec![0u16; 32768];
        unsafe {
            GetPrivateProfileStringW(
                windows_sys::core::w!("GameMode_v1"),
                null(),
                null(),
                keys.as_mut_ptr(),
                keys.len() as u32,
                wide(&path).as_ptr(),
            );
        }
        for key in keys.split(|u| *u == 0).take_while(|k| !k.is_empty()) {
            let key = String::from_utf16_lossy(key);
            let Some(id) = key.strip_prefix("full") else {
                continue;
            };
            if !id.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let read = |prefix: &str| {
                read_ini(&path, "GameMode_v1", &format!("{prefix}{id}")).unwrap_or_default()
            };
            let val = |prefix: &str| {
                let s = read(prefix);
                if s == id { String::new() } else { s }
            };
            return Self {
                full: read("full") == "1",
                processes: if read("mode") == "1" {
                    val("list")
                        .split('|')
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| s.trim().to_lowercase())
                        .collect()
                } else {
                    vec![]
                },
                start: val("star"),
                stop: val("stop"),
            };
        }
        Self::default()
    }
}
impl Administration {
    pub(super) fn new(profile: Option<&Path>) -> Self {
        let options = profile.map(GameOptions::read).unwrap_or_default();
        Self {
            game: false,
            manual: false,
            options,
        }
    }
    pub(super) fn monitor_games(&self) -> bool {
        self.options.full || !self.options.processes.is_empty()
    }
    fn manager(&self, rt: &Runtime<'_>, states: &[Box<WindowState>]) {
        if let (Some(root), Some(profile)) = (rt.root, rt.profile) {
            let active = states
                .iter()
                .filter(|s| !s.window.is_null())
                .map(|s| s.selection.path.clone())
                .collect::<Vec<_>>();
            controller::manage(
                root,
                profile,
                &active,
                self.game,
                self.options.full,
                [
                    &self.options.processes.join("|"),
                    &self.options.start,
                    &self.options.stop,
                ],
            );
        }
    }
    pub(super) fn handle(
        &mut self,
        event: Event,
        rt: &Runtime<'_>,
        states: &mut Vec<Box<WindowState>>,
        trace: &mut Option<File>,
        control: Option<&Controller>,
    ) -> Result<(), String> {
        match event {
            Event::Command(command) => {
                if let Some(s) = states.iter_mut().find(|s| !s.window.is_null()) {
                    let changes = s.skin.apply_external_actions(&command, s.tick);
                    s.apply_changes(changes, ActionOrigin::User)?;
                } else {
                    for cmd in crate::skin::actions::commands(&command) {
                        if let crate::skin::actions::Command::Bang(parts) = cmd
                            && let Some((name, args)) = parts.split_first()
                        {
                            self.application(&name.to_lowercase(), args, rt, states, trace)?;
                        }
                    }
                }
            }
            Event::Application(verb, args) => self.application(&verb, &args, rt, states, trace)?,
            Event::Install => {
                let bin = std::env::current_exe()
                    .map_err(|e| e.to_string())?
                    .with_file_name("SkinInstaller.exe");
                let mut command = std::process::Command::new(bin);
                if let Some(p) = rt.profile {
                    command.arg("--profile").arg(p);
                }
                if let Some(p) = rt.root {
                    command.arg("--skins-root").arg(p);
                }
                command.spawn().map_err(|e| e.to_string())?;
            }
            Event::Save(name) => {
                let p = rt.profile.ok_or("Saving a layout requires a profile")?;
                let path = layout_path(p, &name)?;
                std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
                if !path.exists()
                    || unsafe {
                        MessageBoxW(
                            null_mut(),
                            wide(format!("Replace layout {name}?")).as_ptr(),
                            wide("Rainmeter Rust").as_ptr(),
                            MB_YESNO | MB_ICONQUESTION,
                        )
                    } == IDYES
                {
                    replace_copy(p, &path, None)?;
                }
                self.manager(rt, states);
            }
            Event::Toggle(config, file) => {
                let active = rt
                    .find_target(states, 0, Some(&config))
                    .into_iter()
                    .find(|i| {
                        states[*i]
                            .selection
                            .path
                            .file_name()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&file))
                    });
                if let Some(i) = active {
                    rt.deactivate(&states[i], true)?;
                } else {
                    activate(rt, states, &config, Some(&file), trace)?;
                }
                self.manager(rt, states);
            }
            Event::ProgramSettings(editor, debug) => {
                let p = rt.profile.ok_or("Missing profile")?;
                write_ini(p, "Rainmeter", "ConfigEditor", &editor)?;
                write_ini(p, "Rainmeter", "Debug", if debug { "1" } else { "0" })?;
            }
            Event::GameSettings(processes, start, stop) => {
                let profile = rt.profile.ok_or("Missing profile")?;
                for name in [&start, &stop] {
                    if !name.is_empty() && !layout_path(profile, name)?.is_file() {
                        return Err(format!("Unknown layout {name}"));
                    }
                }
                let options = GameOptions {
                    full: self.options.full,
                    processes: processes
                        .split('|')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_lowercase)
                        .collect(),
                    start,
                    stop,
                };
                options.write(profile)?;
                self.options = options;
                if let Some(c) = control {
                    c.game_timer(self.monitor_games());
                }
                controller::enqueue(Event::CheckGame);
            }
            Event::ToggleAuto => {
                self.options.full = !self.options.full;
                if let Some(profile) = rt.profile {
                    self.options.write(profile)?;
                }
                if let Some(c) = control {
                    c.game_timer(self.monitor_games());
                }
                controller::enqueue(Event::CheckGame);
                self.manager(rt, states);
            }
            Event::ToggleGame | Event::CheckGame => {
                if matches!(event, Event::ToggleGame) {
                    self.manual = !self.game;
                }
                let want = self.manual
                    || self.options.full && fullscreen()
                    || !self.options.processes.is_empty() && running(&self.options.processes);
                if want != self.game {
                    if want {
                        if self.options.start.is_empty() {
                            for s in states.iter().filter(|s| !s.window.is_null()) {
                                rt.deactivate(s, false)?;
                            }
                        } else {
                            load_layout(rt, states, &self.options.start, trace)?;
                        }
                    } else if self.options.stop.is_empty() {
                        if self.options.start.is_empty() {
                            reload_profile(rt, states, trace)?;
                        } else {
                            load_layout(rt, states, "@Backup", trace)?;
                        }
                    } else {
                        load_layout(rt, states, &self.options.stop, trace)?;
                    }
                    self.game = want;
                    if controller::manager_open() {
                        self.manager(rt, states);
                    }
                }
            }
        }
        Ok(())
    }
    fn application(
        &self,
        verb: &str,
        args: &[String],
        rt: &Runtime<'_>,
        states: &mut Vec<Box<WindowState>>,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        match verb {
            "!lsboxhook" => {} // Deprecated; valid even with no active skins.
            "!quit" => unsafe { PostQuitMessage(0) },
            "!traymenu" => controller::tray_menu(),
            "!resetstats" => crate::skin::reset_network_stats(),
            "!manage" => {
                self.manager(rt, states);
                controller::select_manager_view(args);
            }
            "!about" => {
                let view = args
                    .first()
                    .map(|v| v.to_ascii_lowercase())
                    .unwrap_or_default();
                let mut text = Vec::new();
                match view.as_str() {
                    "skins" | "measures" => {
                        for s in states.iter().filter(|s| !s.window.is_null()) {
                            writeln!(text, "\n{}", s.selection.path.display()).unwrap();
                            s.skin
                                .write_diagnostics(&mut text, s.tick)
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    "plugins" => {
                        let loaded: std::collections::BTreeSet<_> = states
                            .iter()
                            .filter(|s| !s.window.is_null())
                            .flat_map(|s| s.skin.loaded_plugins())
                            .collect();
                        for dir in rt.plugin_dirs {
                            let mut files: Vec<_> = std::fs::read_dir(dir)
                                .into_iter()
                                .flatten()
                                .flatten()
                                .map(|e| e.path())
                                .filter(|p| {
                                    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                                })
                                .collect();
                            files.sort();
                            for p in files {
                                writeln!(
                                    text,
                                    "{}  {}",
                                    if loaded.contains(&p) {
                                        "Loaded"
                                    } else {
                                        "Available"
                                    },
                                    p.display()
                                )
                                .unwrap();
                            }
                        }
                    }
                    "version" => {
                        writeln!(
                            text,
                            "Rainmeter Rust {} ({})",
                            env!("CARGO_PKG_VERSION"),
                            std::env::consts::ARCH
                        )
                        .unwrap();
                        if let Ok(exe) = std::env::current_exe() {
                            writeln!(text, "Program: {}", exe.display()).unwrap();
                        }
                        if let Some(p) = rt.profile {
                            writeln!(text, "Settings: {}", p.display()).unwrap();
                        }
                        if let Some(p) = rt.root {
                            writeln!(text, "Skins: {}", p.display()).unwrap();
                        }
                    }
                    _ => {
                        if let Some(log) = log_path().and_then(|p| std::fs::read_to_string(p).ok())
                        {
                            let mut lines: Vec<_> = log.lines().rev().take(250).collect();
                            lines.reverse();
                            writeln!(text, "{}", lines.join("\n")).unwrap();
                        }
                    }
                }
                controller::diagnostics(&String::from_utf8_lossy(&text).replace('\n', "\r\n"))?;
            }
            "!refreshapp" => {
                reload_profile(rt, states, trace)?;
                if controller::manager_open() {
                    self.manager(rt, states);
                }
            }
            "!loadlayout" => load_layout(
                rt,
                states,
                args.first().ok_or("Missing layout name")?,
                trace,
            )?,
            "!activateconfig" | "!toggleconfig" => activate(
                rt,
                states,
                args.first().ok_or("Missing skin name")?,
                args.get(1).map(String::as_str),
                trace,
            )?,
            "!editskin" => {
                let config = args
                    .first()
                    .ok_or("!EditSkin needs a skin name when called externally")?;
                let (path, window) = if let Some(file) = args.get(1) {
                    (
                        Selection::resolve_file(
                            rt.root.ok_or("Missing skin directory")?,
                            config,
                            Some(file),
                            None,
                        )?,
                        null_mut(),
                    )
                } else {
                    let i = rt
                        .find_target(states, 0, Some(config))
                        .first()
                        .copied()
                        .ok_or("Skin is not active")?;
                    (states[i].selection.path.clone(), states[i].window)
                };
                let editor = rt
                    .profile
                    .and_then(|p| read_ini(p, "Rainmeter", "ConfigEditor").ok())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "notepad.exe".to_owned());
                let editor = if Path::new(&editor).is_file() {
                    format!(r#""{}""#, editor)
                } else {
                    editor
                };
                crate::external_open::open(
                    &format!(r#"{} "{}""#, editor, path.display()),
                    path.parent().ok_or("Skin has no folder")?,
                    window,
                )?;
            }
            "!log" => {
                let msg = args.first().ok_or("Missing message")?;
                let level = args
                    .get(1)
                    .map(|s| s.to_ascii_uppercase())
                    .unwrap_or_else(|| "NOTICE".into());
                if !matches!(level.as_str(), "ERROR" | "WARNING" | "NOTICE" | "DEBUG") {
                    return Err("!Log: Invalid type".into());
                }
                if level != "DEBUG"
                    || rt
                        .profile
                        .and_then(|p| read_ini(p, "Rainmeter", "Debug").ok())
                        .is_some_and(|v| v.parse::<i32>().unwrap_or(0) != 0)
                {
                    if let Some(p) = rt.profile {
                        log_message(p, &level, msg);
                    } else {
                        eprintln!("{level}: {msg}");
                    }
                }
            }
            "!setwallpaper" => wallpaper(
                Path::new(args.first().ok_or("Missing wallpaper filename")?),
                args.get(1).map(String::as_str),
            )?,
            _ => return Err(format!("Unsupported application command {verb}")),
        }
        Ok(())
    }
}
// Select a file without needing another skin to be active.
fn activate(
    rt: &Runtime<'_>,
    states: &mut Vec<Box<WindowState>>,
    config: &str,
    file: Option<&str>,
    trace: &mut Option<File>,
) -> Result<(), String> {
    let root = rt.root.ok_or("Missing skin directory")?;
    let profile = rt.profile.ok_or("Missing profile")?;
    let seed = Selection::from_options(
        root.join("unused.ini"),
        profile.parent().map(Path::to_path_buf),
        &Default::default(),
        (0, 0),
    )?;
    let mut selection = seed.configured(root, config, file)?;
    selection.restore_settings(profile, config, (0, 0))?;
    let active = selection.active_index()?;
    let (skin, _) = Skin::load_selected(&selection, Some(root))?;
    let old = rt.find_target(states, 0, Some(config));
    for i in old {
        rt.deactivate(&states[i], false)?;
    }
    rt.add(states, selection, skin, None, trace)?;
    write_ini(profile, config, "Active", &active.to_string())
}
fn reload_profile(
    rt: &Runtime<'_>,
    states: &mut Vec<Box<WindowState>>,
    trace: &mut Option<File>,
) -> Result<(), String> {
    let profile = rt
        .profile
        .ok_or("Refreshing all skins requires a profile")?;
    let config = Profile::read(profile)?;
    let mut prepared = Vec::new();
    for e in config.errors {
        log_skin_error(profile, &e);
    }
    for s in config.selections {
        match Skin::load_selected(&s, Some(&config.root)) {
            Ok((skin, _)) => prepared.push((s, skin)),
            Err(e) => log_skin_error(&s.path, &e),
        }
    }
    for s in states.iter().filter(|s| !s.window.is_null()) {
        rt.deactivate(s, false)?;
    }
    for (selection, skin) in prepared {
        let path = selection.path.clone();
        if let Err(e) = rt.add(states, selection, skin, None, trace) {
            log_skin_error(&path, &e);
        }
    }
    Ok(())
}
fn layout_path(profile: &Path, name: &str) -> Result<PathBuf, String> {
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(std::path::Component::Normal(_)))
        || parts.next().is_some()
        || name.contains([':', '/', '\\'])
        || name.ends_with(['.', ' '])
    {
        return Err("Invalid layout name".into());
    }
    Ok(profile
        .parent()
        .ok_or("Missing settings directory")?
        .join("Layouts")
        .join(name)
        .join("Rainmeter.ini"))
}
fn load_layout(
    rt: &Runtime<'_>,
    states: &mut Vec<Box<WindowState>>,
    name: &str,
    trace: &mut Option<File>,
) -> Result<(), String> {
    let profile = rt.profile.ok_or("Loading a layout requires a profile")?;
    let source = layout_path(profile, name)?;
    if !source.is_file() {
        return Err(format!("Missing layout {name}"));
    }
    if !name.eq_ignore_ascii_case("@Backup") {
        let backup = layout_path(profile, "@Backup")?;
        std::fs::create_dir_all(backup.parent().unwrap()).map_err(|e| e.to_string())?;
        replace_copy(profile, &backup, None)?;
    }
    replace_copy(&source, profile, Some(profile))?;
    reload_profile(rt, states, trace)?;
    let bg = source.with_file_name("Wallpaper.bmp");
    if bg.is_file() {
        wallpaper(&bg, None)?;
    }
    Ok(())
}
fn replace_copy(src: &Path, dst: &Path, preserve: Option<&Path>) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let tmp = dst.with_extension(format!("{}.tmp", std::process::id()));
    let result = (|| {
        std::fs::copy(src, &tmp).map_err(|e| e.to_string())?;
        if let Some(old) = preserve {
            for key in [
                "SkinPath",
                "ConfigEditor",
                "Logging",
                "DisableVersionCheck",
                "DisableAutoUpdate",
                "Language",
                "NormalStayDesktop",
                "SelectedColor",
                "HardwareAcceleration",
                "TrayExecuteM",
                "TrayExecuteR",
                "TrayExecuteDM",
                "TrayExecuteDR",
            ] {
                let v = read_ini(old, "Rainmeter", key)?;
                if !v.is_empty()
                    && (!key.starts_with("Tray") || read_ini(&tmp, "Rainmeter", key)?.is_empty())
                {
                    write_ini(&tmp, "Rainmeter", key, &v)?;
                }
            }
            Profile::read(&tmp)?;
        }
        if unsafe {
            MoveFileExW(
                wide(&tmp).as_ptr(),
                wide(dst).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
fn fullscreen() -> bool {
    use windows_sys::Win32::UI::Shell::{
        QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    let mut state = 0;
    unsafe {
        SHQueryUserNotificationState(&mut state) == 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN
    }
}
fn running(names: &[String]) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::*,
    };
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut next = Process32FirstW(handle, &mut entry);
        let mut found = false;
        while next != 0 {
            let n = entry
                .szExeFile
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(entry.szExeFile.len());
            if names.contains(&String::from_utf16_lossy(&entry.szExeFile[..n]).to_lowercase()) {
                found = true;
                break;
            }
            next = Process32NextW(handle, &mut entry);
        }
        CloseHandle(handle);
        found
    }
}
fn wallpaper(path: &Path, style: Option<&str>) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::*;
    if !path.is_file() {
        return Err(format!("Missing wallpaper {}", path.display()));
    }
    if let Some(style) = style {
        let (mode, tile) = match style.to_ascii_lowercase().as_str() {
            "center" => ("0", "0"),
            "tile" => ("0", "1"),
            "stretch" => ("2", "0"),
            "fit" => ("6", "0"),
            "fill" => ("10", "0"),
            "span" => ("22", "0"),
            _ => return Err("Unknown wallpaper position".into()),
        };
        unsafe {
            for (k, v) in [("WallpaperStyle", mode), ("TileWallpaper", tile)] {
                let data = wide(v);
                let rc = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    wide(r"Control Panel\Desktop").as_ptr(),
                    wide(k).as_ptr(),
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                );
                if rc != 0 {
                    return Err(io::Error::from_raw_os_error(rc as i32).to_string());
                }
            }
        }
    }
    if unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            wide(path).as_mut_ptr().cast(),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    } == 0
    {
        Err(io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}
