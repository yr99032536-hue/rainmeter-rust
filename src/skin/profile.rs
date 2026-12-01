use super::{ini, option};
use std::fs;
use std::path::{self, Path, PathBuf};
use windows_sys::Win32::{
    Foundation::{BOOL, LPARAM, POINT, RECT},
    Graphics::Gdi::*,
    UI::WindowsAndMessaging::*,
};

pub struct Profile {
    pub root: PathBuf,
    pub selections: Vec<Selection>,
    pub errors: Vec<String>,
}

#[derive(Clone)]
pub struct Selection {
    pub path: PathBuf,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub placement: Placement,
    pub auto_select_screen: bool,
    pub alpha: u8,
    pub on_hover: u8,
    pub fade_duration: u32,
    pub click_through: bool,
    pub draggable: bool,
    pub save_position: bool,
    pub profile_drag_groups: Vec<String>,
    pub snap_edges: bool,
    pub keep_on_screen: bool,
    pub settings_dir: Option<PathBuf>,
    pub program_dir: Option<PathBuf>,
}

impl Profile {
    pub fn read(path: &Path) -> Result<Self, String> {
        let settings_dir = path::absolute(path)
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let (sections, _, mut errors, _) = ini::read(path, None)?;
        let settings = sections
            .iter()
            .find(|section| section.name == "rainmeter")
            .ok_or("Profile needs a [Rainmeter] section")?;
        let root = settings
            .options
            .get("skinpath")
            .filter(|value| !value.is_empty())
            .ok_or("Profile needs a SkinPath")?;
        let root = path::absolute(root).map_err(|error| error.to_string())?;
        let mut selections = Vec::new();
        for section in sections
            .iter()
            .filter(|section| section.name != "rainmeter")
        {
            let options = &section.options;
            let result = (|| {
                let active = option(options, "active", "0")
                    .parse::<usize>()
                    .map_err(|_| "invalid Active".to_owned())?;
                if active == 0 {
                    return Ok(None);
                }
                let folder = exact_config_folder(&root, Path::new(&section.name))?;
                let path = read_config_files(&folder)?
                    .get(active - 1)
                    .ok_or_else(|| format!("Active={active} selects a missing .ini"))?
                    .clone();
                Selection::from_options(path, settings_dir.clone(), options, (0, 0)).map(Some)
            })();
            match result {
                Ok(Some(selection)) => selections.push(selection),
                Ok(None) => {}
                Err(error) => errors.push(format!("[{}] {error}", section.name)),
            }
        }
        selections.sort_by_key(|selection| {
            let name = selection
                .path
                .parent()
                .and_then(|dir| dir.strip_prefix(&root).ok())
                .map(|name| name.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            sections
                .iter()
                .find(|section| section.name == name)
                .and_then(|s| s.options.get("loadorder"))
                .and_then(|order| order.parse::<i32>().ok())
                .unwrap_or(0)
        });
        Ok(Self {
            root,
            selections,
            errors,
        })
    }
}

impl Selection {
    pub(crate) fn from_options(
        path: PathBuf,
        settings_dir: Option<PathBuf>,
        options: &super::Options,
        default_position: (i32, i32),
    ) -> Result<Self, String> {
        let placement = Placement::read(options, default_position)?;
        let (x, y) = placement.resolve((0, 0));
        Ok(Self {
            path,
            x,
            y,
            placement,
            auto_select_screen: option(options, "autoselectscreen", "0") != "0",
            z: coordinate_or(options, "alwaysontop", 0)?,
            alpha: coordinate_or(options, "alphavalue", 255)?.clamp(0, 255) as u8,
            on_hover: coordinate_or(
                options,
                "onhover",
                coordinate_or(options, "hideonmouseover", 0)?,
            )?
            .clamp(0, 3) as u8,
            fade_duration: coordinate_or(options, "fadeduration", 250)?.max(0) as u32,
            click_through: option(options, "clickthrough", "0") == "1",
            draggable: option(options, "draggable", "1") != "0",
            save_position: option(options, "saveposition", "1") != "0",
            profile_drag_groups: super::groups(options, "draggroup"),
            snap_edges: option(options, "snapedges", "1") != "0",
            keep_on_screen: option(options, "keeponscreen", "1") != "0",
            settings_dir,
            program_dir: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf)),
        })
    }

    pub fn restore_settings(
        &mut self,
        profile: &Path,
        config: &str,
        default_position: (i32, i32),
    ) -> Result<(), String> {
        let (sections, _, _, _) = ini::read(profile, None)?;
        let options = sections
            .into_iter()
            .find(|section| section.name.eq_ignore_ascii_case(config))
            .map(|section| section.options)
            .unwrap_or_default();
        *self = Self::from_options(
            self.path.clone(),
            self.settings_dir.clone(),
            &options,
            default_position,
        )?;
        Ok(())
    }

    pub fn active_index(&self) -> Result<usize, String> {
        let folder = self.path.parent().ok_or("Skin has no folder")?;
        read_config_files(folder)?
            .iter()
            .position(|path| path == &self.path)
            .map(|index| index + 1)
            .ok_or_else(|| "Active skin is missing".into())
    }

    pub fn configured(
        &self,
        root: &Path,
        config: &str,
        file: Option<&str>,
    ) -> Result<Self, String> {
        let mut selection = self.clone();
        selection.path = Self::resolve_file(root, config, file, Some(&self.path))?;
        Ok(selection)
    }

    pub fn resolve_file(
        root: &Path,
        config: &str,
        file: Option<&str>,
        current: Option<&Path>,
    ) -> Result<PathBuf, String> {
        let folder = exact_config_folder(root, Path::new(config))?;
        let files = read_config_files(&folder)?;
        let path = if let Some(file) = file {
            files.iter().find(|path| {
                path.file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(file))
            })
        } else if let Some(index) = files
            .iter()
            .position(|path| Some(path.as_path()) == current)
        {
            files.get((index + 1) % files.len())
        } else {
            files.first()
        }
        .ok_or_else(|| format!("No such skin in {config}"))?;
        Ok(path.clone())
    }
}

fn read_config_files(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = fs::read_dir(folder)
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ini"))
        })
        .collect::<Vec<_>>();
    files.sort_by_cached_key(|path| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
    Ok(files)
}

fn exact_config_folder(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    let mut folder = root.to_path_buf();
    for component in relative.components() {
        let path::Component::Normal(name) = component else {
            return Err(format!("Invalid config path {}", relative.display()));
        };
        let entries =
            fs::read_dir(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
        folder = entries
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().eq_ignore_ascii_case(name))
            .map(|entry| entry.path())
            .ok_or_else(|| format!("Missing config folder {}", relative.display()))?;
    }
    Ok(folder)
}

fn coordinate_or(options: &super::Options, key: &str, default: i32) -> Result<i32, String> {
    options.get(key).map_or(Ok(default), |value| {
        value.parse().map_err(|_| format!("invalid {key}={value}"))
    })
}

#[derive(Clone, Copy, Default)]
struct Coordinate {
    value: f64,
    percent: bool,
    from_end: bool,
    monitor: Option<usize>,
}

impl Coordinate {
    fn parse(value: &str, horizontal: bool) -> Result<Self, String> {
        let (raw, monitor) = if let Some((left, index)) = value.trim().rsplit_once('@') {
            (
                left,
                Some(
                    index
                        .parse()
                        .map_err(|_| format!("invalid monitor in {value}"))?,
                ),
            )
        } else {
            (value.trim(), None)
        };
        let end = if horizontal { 'r' } else { 'b' };
        let numeric = raw.trim_end_matches(|ch: char| ch == '%' || ch.to_ascii_lowercase() == end);
        let suffix = &raw[numeric.len()..];
        let amount =
            super::parse_number(numeric).map_err(|_| format!("invalid coordinate {value}"))?;
        Ok(Self {
            value: amount,
            percent: suffix.contains('%'),
            from_end: suffix.to_ascii_lowercase().contains(end),
            monitor,
        })
    }

    fn pixels(self, extent: i32) -> i32 {
        let value = if self.percent {
            self.value * f64::from(extent) / 100.0
        } else {
            self.value
        } as i32;
        if self.from_end {
            extent.saturating_sub(value)
        } else {
            value
        }
    }
}

#[derive(Clone, Default)]
pub struct Placement {
    window: [Coordinate; 2],
    anchor: [Coordinate; 2],
}

impl Placement {
    pub fn pixels(x: i32, y: i32) -> Self {
        Self {
            window: [x, y].map(|v| Coordinate {
                value: f64::from(v),
                ..Coordinate::default()
            }),
            ..Self::default()
        }
    }

    fn read(options: &super::Options, default: (i32, i32)) -> Result<Self, String> {
        let mut placement = Self::pixels(default.0, default.1);
        for (i, (pos, anchor)) in [("windowx", "anchorx"), ("windowy", "anchory")]
            .into_iter()
            .enumerate()
        {
            if let Some(s) = options.get(pos) {
                placement.window[i] = Coordinate::parse(s, i == 0)?;
            }
            if let Some(s) = options.get(anchor) {
                placement.anchor[i] = Coordinate::parse(s, i == 0)?;
            }
        }
        Ok(placement)
    }
    pub fn set(
        &mut self,
        pos: Option<(&str, &str)>,
        anchor: Option<(&str, &str)>,
    ) -> Result<(), String> {
        let mut next = self.clone();
        if let Some((x, y)) = pos {
            next.window = [Coordinate::parse(x, true)?, Coordinate::parse(y, false)?];
        }
        if let Some((x, y)) = anchor {
            next.anchor = [Coordinate::parse(x, true)?, Coordinate::parse(y, false)?];
        }
        *self = next;
        Ok(())
    }
    fn screens(&self, force: bool) -> Vec<(usize, RECT)> {
        if !force && !self.window.iter().any(|c| c.monitor.is_some_and(|n| n > 0)) {
            return Vec::new();
        }
        unsafe extern "system" fn enumerate(
            h: HMONITOR,
            _: HDC,
            _: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let entries = unsafe { &mut *(data as *mut Vec<(usize, RECT)>) };
            let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(h, &mut info.monitorInfo) } != 0 {
                let end = info
                    .szDevice
                    .iter()
                    .position(|&v| v == 0)
                    .unwrap_or(info.szDevice.len());
                let name = String::from_utf16_lossy(&info.szDevice[..end]);
                let index = name
                    .trim_start_matches(r"\\.\DISPLAY")
                    .parse()
                    .unwrap_or(entries.len() + 1);
                entries.push((index, info.monitorInfo.rcMonitor));
            }
            1
        }
        let mut monitors = Vec::<(usize, RECT)>::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(enumerate),
                &mut monitors as *mut _ as isize,
            );
        }
        monitors
    }

    fn axis(&self, i: usize, monitors: &[(usize, RECT)]) -> (i32, i32) {
        let selected = self.window[i].monitor.or(self.window[1 - i].monitor);
        if selected == Some(0) {
            return unsafe {
                if i == 0 {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    )
                } else {
                    (
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )
                }
            };
        }
        if let Some((_, rect)) = monitors.iter().find(|(id, _)| Some(*id) == selected) {
            if i == 0 {
                (rect.left, rect.right - rect.left)
            } else {
                (rect.top, rect.bottom - rect.top)
            }
        } else {
            (0, unsafe {
                GetSystemMetrics(if i == 0 { SM_CXSCREEN } else { SM_CYSCREEN })
            })
        }
    }

    pub fn resolve(&self, size: (i32, i32)) -> (i32, i32) {
        let monitors = self.screens(false);
        let pixel = |i: usize, skin_extent| {
            let (origin, extent) = self.axis(i, &monitors);
            origin
                .saturating_add(self.window[i].pixels(extent))
                .saturating_sub(self.anchor[i].pixels(skin_extent))
        };
        (pixel(0, size.0), pixel(1, size.1))
    }

    pub fn moved(&mut self, position: (i32, i32), size: (i32, i32), auto: bool) -> [String; 2] {
        let monitors = self.screens(auto);
        if auto {
            let center = POINT {
                x: position.0.saturating_add(size.0 / 2),
                y: position.1.saturating_add(size.1 / 2),
            };
            if let Some((index, _)) = monitors.iter().find(|(_, r)| {
                center.x >= r.left && center.x < r.right && center.y >= r.top && center.y < r.bottom
            }) {
                for axis in &mut self.window {
                    axis.monitor = Some(*index);
                }
            }
        }
        std::array::from_fn(|i| {
            let (origin, extent) = self.axis(i, &monitors);
            let (value, width) = if i == 0 {
                (position.0, size.0)
            } else {
                (position.1, size.1)
            };
            let start = value
                .saturating_sub(origin)
                .saturating_add(self.anchor[i].pixels(width));
            let axis = &mut self.window[i];
            let px = if axis.from_end {
                extent.saturating_sub(start)
            } else {
                start
            };
            axis.value = if axis.percent && extent != 0 {
                100. * f64::from(px) / f64::from(extent)
            } else {
                f64::from(px)
            };
            let mut raw = if axis.percent {
                format!("{:.5}%", axis.value)
            } else {
                px.to_string()
            };
            if axis.from_end {
                raw.push(if i == 0 { 'R' } else { 'B' });
            }
            if let Some(n) = axis.monitor {
                raw.push_str(&format!("@{n}"));
            }
            raw
        })
    }
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    #[test]
    fn percentage_and_far_edge_anchors_survive_move_and_restore() {
        let mut settings = super::super::Options::from([
            ("windowx".into(), "25%R".into()),
            ("windowy".into(), "60B".into()),
            ("anchorx".into(), "50%".into()),
        ]);
        let size = (92, 36);
        let mut placement = Placement::read(&settings, (0, 0)).unwrap();
        let moved = (301, -57);
        let [x, y] = placement.moved(moved, size, false);
        assert!(x.ends_with("%R"));
        assert!(y.ends_with('B'));
        settings.insert("windowx".into(), x);
        settings.insert("windowy".into(), y);
        let actual = Placement::read(&settings, (0, 0)).unwrap().resolve(size);
        assert!((actual.0 - moved.0).abs() <= 1);
        assert_eq!(actual.1, moved.1);
    }
}
