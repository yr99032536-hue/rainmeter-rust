use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

#[allow(
    clippy::vec_box,
    reason = "Win32 retains each boxed state address in GWLP_USERDATA"
)]
impl Runtime<'_> {
    pub(super) fn activate(
        &self,
        states: &mut Vec<Box<WindowState>>,
        config: &str,
        file: Option<&str>,
        toggle: bool,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let root = self.root.ok_or("ActivateConfig needs a skin root")?;
        let current = self.find_target(states, 0, Some(config)).first().copied();
        if toggle && let Some(index) = current {
            return self.deactivate(&states[index], true);
        }
        let selection = if let Some(index) = current {
            let next = states[index].selection.configured(root, config, file)?;
            if next.path == states[index].selection.path {
                show_fade(&mut states[index], true, false);
                return Ok(());
            }
            next
        } else {
            let path = Selection::resolve_file(root, config, file, None)?;
            let mut next = Selection::from_options(
                path,
                self.profile.and_then(Path::parent).map(Path::to_owned),
                &Default::default(),
                cursor_position(),
            )?;
            if let Some(profile) = self.profile {
                next.restore_settings(profile, config, cursor_position())?;
            }
            next
        };
        let index = selection.active_index()?;
        let (skin, _) = Skin::load_selected(&selection, Some(root))?;
        let widget = self.prepare_widget(selection, skin, None, trace)?;
        widget.record_ready(trace)?;
        if let Some(profile) = self.profile {
            let staged = PendingProfile::copy(profile, profile)?;
            let selection = &widget.0.as_ref().unwrap().selection;
            write_ini(&staged.path, config, "Active", &index.to_string())?;
            if selection.save_position {
                for (key, coordinate) in [("WindowX", selection.x), ("WindowY", selection.y)] {
                    if read_ini(&staged.path, config, key)?.is_empty() {
                        write_ini(&staged.path, config, key, &coordinate.to_string())?;
                    }
                }
            }
            staged.install()?;
        }
        if let Some(index) = current {
            self.deactivate(&states[index], false)?;
        }
        states.push(widget.commit());
        crate::plugins::finish_blur_loads();
        Ok(())
    }

    fn prepare_profile(
        &self,
        path: &Path,
        trace: &mut Option<File>,
    ) -> Result<Vec<PendingWidget>, String> {
        let profile = Profile::read(path)?;
        if let Some(root) = self.root
            && profile.root != root
            && !std::fs::canonicalize(&profile.root)
                .ok()
                .zip(std::fs::canonicalize(root).ok())
                .is_some_and(|(pending, active)| pending == active)
        {
            return Err("The profile skin directory changed while Rainmeter was running".into());
        }
        if !profile.errors.is_empty() {
            return Err(profile.errors.join("\n"));
        }
        // Validate every INI before initializing any native widget or plugin.
        let skins = profile
            .selections
            .into_iter()
            .map(|selection| {
                Skin::load_selected(&selection, Some(&profile.root))
                    .map(|(skin, _)| (selection, skin))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let widgets = skins
            .into_iter()
            .map(|(selection, skin)| self.prepare_widget(selection, skin, None, trace))
            .collect::<Result<Vec<_>, _>>()?;
        for widget in &widgets {
            widget.record_ready(trace)?;
        }
        Ok(widgets)
    }

    fn replace_widgets(&self, states: &mut Vec<Box<WindowState>>, widgets: Vec<PendingWidget>) {
        for state in states.iter().filter(|s| !s.window.is_null()) {
            // SAFETY: Every active widget is owned by the current thread.
            unsafe { DestroyWindow(state.window) };
        }
        for widget in widgets {
            states.push(widget.commit());
        }
        crate::plugins::finish_blur_loads();
    }

    pub(super) fn reload_profile(
        &self,
        states: &mut Vec<Box<WindowState>>,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let profile = self
            .profile
            .ok_or("Refreshing all skins requires a profile")?;
        let widgets = self.prepare_profile(profile, trace)?;
        self.replace_widgets(states, widgets);
        Ok(())
    }

    pub(super) fn load_layout(
        &self,
        states: &mut Vec<Box<WindowState>>,
        name: &str,
        trace: &mut Option<File>,
    ) -> Result<(), String> {
        let profile = self.profile.ok_or("Loading a layout requires a profile")?;
        let source = layout_path(profile, name)?;
        if !source.is_file() {
            return Err(format!("Missing layout {name}"));
        }
        let staged = PendingProfile::copy(&source, profile)?;
        staged.preserve_settings(profile)?;
        let widgets = self.prepare_profile(&staged.path, trace)?;

        if name.eq_ignore_ascii_case("@Backup") {
            staged.install()?;
        } else {
            let backup_path = layout_path(profile, "@Backup")?;
            std::fs::create_dir_all(backup_path.parent().unwrap()).map_err(|e| e.to_string())?;
            let backup = PendingProfile::copy(profile, &backup_path)?;
            let restore = PendingProfile::copy(profile, profile)?;
            staged.install()?;
            if let Err(error) = backup.install() {
                restore.install().map_err(|rollback| {
                    format!("{error}\nCould not restore the profile: {rollback}")
                })?;
                return Err(error);
            }
        }

        self.replace_widgets(states, widgets);
        let background = source.with_file_name("Wallpaper.bmp");
        if background.is_file() {
            administration::wallpaper(&background, None)?;
        }
        Ok(())
    }
}

pub(super) fn layout_path(profile: &Path, name: &str) -> Result<PathBuf, String> {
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

pub(super) struct PendingProfile {
    path: PathBuf,
    destination: PathBuf,
}

impl PendingProfile {
    pub(super) fn copy(src: &Path, dst: &Path) -> Result<Self, String> {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let source = std::path::absolute(src).map_err(|e| e.to_string())?;
        let destination = std::path::absolute(dst).map_err(|e| e.to_string())?;
        let (path, mut output) = loop {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = destination.with_extension(format!("{}-{id}.tmp", std::process::id()));
            match File::create_new(&path) {
                Ok(file) => break (path, file),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        };
        let staged = Self { path, destination };
        let result = File::open(source).and_then(|mut input| io::copy(&mut input, &mut output));
        drop(output);
        result.map_err(|e| e.to_string())?;
        Ok(staged)
    }

    fn preserve_settings(&self, old: &Path) -> Result<(), String> {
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
            let value = read_ini(old, "Rainmeter", key)?;
            if !value.is_empty()
                && (!key.starts_with("Tray") || read_ini(&self.path, "Rainmeter", key)?.is_empty())
            {
                write_ini(&self.path, "Rainmeter", key, &value)?;
            }
        }
        Ok(())
    }

    pub(super) fn install(self) -> Result<(), String> {
        // SAFETY: Both NUL-terminated buffers remain alive throughout the rename.
        if unsafe {
            MoveFileExW(
                wide(&self.path).as_ptr(),
                wide(&self.destination).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(format!(
                "{}: {}",
                self.destination.display(),
                io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

impl Drop for PendingProfile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
