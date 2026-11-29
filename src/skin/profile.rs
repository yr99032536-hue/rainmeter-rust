use super::{ini, option};
use std::fs;
use std::path::{self, Path, PathBuf};

pub struct Profile {
    pub root: PathBuf,
    pub selections: Vec<Selection>,
}

#[derive(Clone)]
pub struct Selection {
    pub path: PathBuf,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub alpha: u8,
    pub click_through: bool,
    pub draggable: bool,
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
        let (sections, _, warnings, _) = ini::read(path, None)?;
        if !warnings.is_empty() {
            return Err(warnings.join("\n"));
        }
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
            let active = option(options, "active", "0")
                .parse::<usize>()
                .map_err(|_| format!("[{}] invalid Active", section.name))?;
            if active == 0 {
                continue;
            }
            let folder = exact_config_folder(&root, Path::new(&section.name))?;
            let mut files = Vec::new();
            for file in
                fs::read_dir(&folder).map_err(|error| format!("{}: {error}", folder.display()))?
            {
                let file = file.map_err(|error| error.to_string())?;
                if file
                    .path()
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("ini"))
                    && file.file_type().is_ok_and(|kind| kind.is_file())
                {
                    files.push(file.path());
                }
            }
            files.sort_by_cached_key(|path| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase()
            });
            let path = files
                .get(active - 1)
                .ok_or_else(|| {
                    format!("[{}] Active={active} selects a missing .ini", section.name)
                })?
                .clone();
            let coordinate = |key| -> Result<i32, String> {
                let value = option(options, key, "0");
                value
                    .parse()
                    .map_err(|_| format!("[{}] unsupported {key}={value}", section.name))
            };
            selections.push(Selection {
                path,
                x: coordinate("windowx")?,
                y: coordinate("windowy")?,
                z: coordinate("alwaysontop")?,
                alpha: coordinate_or(options, "alphavalue", 255)?.clamp(0, 255) as u8,
                click_through: option(options, "clickthrough", "0") == "1",
                draggable: option(options, "draggable", "1") != "0",
                snap_edges: option(options, "snapedges", "1") != "0",
                keep_on_screen: option(options, "keeponscreen", "1") != "0",
                settings_dir: settings_dir.clone(),
                program_dir: std::env::var_os("ProgramFiles")
                    .map(|programs| PathBuf::from(programs).join("Rainmeter")),
            });
        }
        if selections.is_empty() {
            return Err("Profile has no active skins".into());
        }
        Ok(Self { root, selections })
    }
}

impl Selection {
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
        let folder = exact_config_folder(root, Path::new(config))?;
        let files = read_config_files(&folder)?;
        let path = if let Some(file) = file {
            files.iter().find(|path| {
                path.file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(file))
            })
        } else if let Some(index) = files.iter().position(|path| path == &self.path) {
            files.get((index + 1) % files.len())
        } else {
            files.first()
        }
        .ok_or_else(|| format!("No such skin in {config}"))?;
        let mut selection = self.clone();
        selection.path = path.clone();
        Ok(selection)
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
