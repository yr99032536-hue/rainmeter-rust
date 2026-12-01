use super::{ini, option};
use std::fs;
use std::path::{self, Path, PathBuf};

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
    pub alpha: u8,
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
        if selections.is_empty() && errors.is_empty() {
            return Err("Profile has no active skins".into());
        }
        Ok(Self {
            root,
            selections,
            errors,
        })
    }
}

impl Selection {
    fn from_options(
        path: PathBuf,
        settings_dir: Option<PathBuf>,
        options: &super::Options,
        default_position: (i32, i32),
    ) -> Result<Self, String> {
        Ok(Self {
            path,
            x: coordinate_or(options, "windowx", default_position.0)?,
            y: coordinate_or(options, "windowy", default_position.1)?,
            z: coordinate_or(options, "alwaysontop", 0)?,
            alpha: coordinate_or(options, "alphavalue", 255)?.clamp(0, 255) as u8,
            click_through: option(options, "clickthrough", "0") == "1",
            draggable: option(options, "draggable", "1") != "0",
            save_position: option(options, "saveposition", "1") != "0",
            profile_drag_groups: super::groups(options, "draggroup"),
            snap_edges: option(options, "snapedges", "1") != "0",
            keep_on_screen: option(options, "keeponscreen", "1") != "0",
            settings_dir,
            program_dir: std::env::var_os("ProgramFiles")
                .map(|programs| PathBuf::from(programs).join("Rainmeter")),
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
