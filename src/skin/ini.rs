use super::{Options, Section, decode_ini, expand_variables};
use crate::settings_watch::FileStamp;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs;
use std::path::{self, Path, PathBuf};

const MAX_INCLUDE_DEPTH: usize = 100;

pub(super) type LoadedIni = (
    Vec<Section>,
    Options,
    Vec<String>,
    HashMap<PathBuf, Option<FileStamp>>,
);

pub(super) fn read(path: &Path, skins_root: Option<&Path>) -> Result<LoadedIni, String> {
    read_with_variables(path, skins_root, Options::new())
}

pub(super) fn read_with_variables(
    path: &Path,
    skins_root: Option<&Path>,
    mut builtins: Options,
) -> Result<LoadedIni, String> {
    let path = path::absolute(path).map_err(|error| error.to_string())?;
    builtins.extend(path_variables(&path, skins_root)?);
    let mut reader = IniReader {
        builtins,
        ..IniReader::default()
    };
    reader.read_file(&path, None)?;
    Ok(reader.finish())
}

#[cfg(test)]
pub(super) fn read_source(source: &str) -> Result<LoadedIni, String> {
    let mut reader = IniReader::default();
    reader.merge(Path::new(""), parse(source)?, None);
    Ok(reader.finish())
}

struct Entries {
    name: String,
    options: Vec<(String, String)>,
}

#[derive(Default)]
struct IniReader {
    order: Vec<String>,
    values: HashMap<String, Options>,
    builtins: Options,
    active: HashSet<PathBuf>,
    warnings: Vec<String>,
    files: HashMap<PathBuf, Option<FileStamp>>,
}

impl IniReader {
    fn read_file(&mut self, path: &Path, before: Option<&str>) -> Result<(), String> {
        if self.active.len() > MAX_INCLUDE_DEPTH {
            return Err(format!(
                "@Include nesting exceeds {MAX_INCLUDE_DEPTH} levels"
            ));
        }
        self.files
            .entry(path.to_path_buf())
            .or_insert_with(|| FileStamp::read(path));
        let identity = fs::canonicalize(path).map_err(|error| error.to_string())?;
        if self.active.contains(&identity) {
            return Err("@Include cycle".into());
        }
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        let sections = parse(&decode_file(&bytes)?)?;
        self.active.insert(identity.clone());
        self.merge(path, sections, before);
        self.active.remove(&identity);
        Ok(())
    }

    fn merge(&mut self, path: &Path, sections: Vec<Entries>, before: Option<&str>) {
        let at = before
            .and_then(|name| self.order.iter().position(|section| section == name))
            .unwrap_or(self.order.len());
        let new_sections = sections.iter().filter_map(|section| {
            if let Entry::Vacant(entry) = self.values.entry(section.name.clone()) {
                entry.insert(Options::new());
                Some(section.name.clone())
            } else {
                None
            }
        });
        self.order.splice(at..at, new_sections);

        let section_count = sections.len();
        for (index, section) in sections.into_iter().enumerate() {
            let mut include_before = None;
            for (key, value) in section.options {
                if key.starts_with("@include") {
                    if value.is_empty() {
                        continue;
                    }
                    let before = include_before.get_or_insert_with(|| {
                        // Later includes from the same section keep the same insertion point.
                        if index + 1 == section_count {
                            return None;
                        }
                        self.order
                            .iter()
                            .skip_while(|name| **name != section.name)
                            .nth(1)
                            .cloned()
                    });
                    let name = expand_variables(&value, &self.variables(), 0);
                    let include = path.parent().unwrap_or_else(|| Path::new(".")).join(
                        crate::external_open::expand_env(&name).unwrap_or_else(|_| name.into()),
                    );
                    let result = path::absolute(&include)
                        .map_err(|error| error.to_string())
                        .and_then(|include| self.read_file(&include, before.as_deref()));
                    if let Err(error) = result {
                        self.warnings.push(format!(
                            "{} [{}/{}]: {}: {error}",
                            path.display(),
                            section.name,
                            key,
                            include.display()
                        ));
                    }
                } else if let Some(options) = self.values.get_mut(&section.name) {
                    options.insert(key, value);
                }
            }
        }
    }

    fn variables(&self) -> Options {
        let mut variables = self.values.get("variables").cloned().unwrap_or_default();
        variables.extend(self.builtins.clone());
        variables
    }

    fn finish(mut self) -> LoadedIni {
        let variables = self.variables();
        let sections = self
            .order
            .into_iter()
            .filter_map(|name| {
                self.values
                    .remove(&name)
                    .map(|options| Section { name, options })
            })
            .collect();
        (sections, variables, self.warnings, self.files)
    }
}

fn parse(source: &str) -> Result<Vec<Entries>, String> {
    let mut sections = Vec::new();
    let mut names = HashSet::new();
    let mut keys = HashSet::new();
    let mut accept_options = false;
    for (index, line) in source.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            let name = name.trim().to_ascii_lowercase();
            if name.is_empty() {
                return Err(format!("empty section name at line {}", index + 1));
            }
            accept_options = names.insert(name.clone());
            keys.clear();
            if accept_options {
                sections.push(Entries {
                    name,
                    options: Vec::new(),
                });
            }
        } else if accept_options
            && let Some(section) = sections.last_mut()
            && let Some((key, value)) = line.split_once('=')
        {
            let key = key.trim().to_ascii_lowercase();
            if !key.is_empty() && keys.insert(key.clone()) {
                section.options.push((key, unquote(value.trim()).into()));
            }
        }
    }
    Ok(sections)
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(value) = value
            .strip_prefix(quote)
            .and_then(|value| value.strip_suffix(quote))
            .filter(|inner| !inner.contains(quote))
        {
            return value;
        }
    }
    value
}

fn path_variables(path: &Path, explicit_root: Option<&Path>) -> Result<Options, String> {
    let folder = path.parent().ok_or("Skin path has no parent folder")?;
    let suite = folder
        .ancestors()
        .find(|ancestor| {
            ancestor
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name.eq_ignore_ascii_case("Skins"))
        })
        .or_else(|| {
            folder
                .ancestors()
                .find(|ancestor| ancestor.join("@Resources").is_dir())
        })
        .unwrap_or(folder);
    let skins_root = match explicit_root {
        Some(root) => path::absolute(root).map_err(|error| error.to_string())?,
        None => suite.parent().unwrap_or(suite).to_path_buf(),
    };
    let relative_folder = folder
        .strip_prefix(&skins_root)
        .map(Path::to_path_buf)
        .or_else(|_| {
            let folder = fs::canonicalize(folder).ok();
            let root = fs::canonicalize(&skins_root).ok();
            folder
                .as_deref()
                .zip(root.as_deref())
                .and_then(|(folder, root)| folder.strip_prefix(root).ok())
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("Skin folder must be under {}", skins_root.display()))
        })?;
    if explicit_root.is_some() && relative_folder.as_os_str().is_empty() {
        return Err("Skin must be in a config folder under the skins root".into());
    }
    let suite = relative_folder.components().next().map_or_else(
        || skins_root.clone(),
        |config| skins_root.join(config.as_os_str()),
    );
    Ok([
        ("@", directory_value(&suite.join("@Resources"))),
        ("currentpath", directory_value(folder)),
        (
            "currentfile",
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "currentconfig",
            relative_folder.to_string_lossy().into_owned(),
        ),
        (
            "rootconfig",
            suite
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        ),
        ("rootconfigpath", directory_value(&suite)),
        ("skinspath", directory_value(&skins_root)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect())
}

fn directory_value(path: &Path) -> String {
    path.join("").to_string_lossy().into_owned()
}

pub(super) fn decode_file(bytes: &[u8]) -> Result<String, String> {
    match decode_ini(bytes) {
        Err(_)
            if !bytes.starts_with(&[0xff, 0xfe])
                && !bytes.starts_with(&[0xfe, 0xff])
                && !bytes.starts_with(&[0xef, 0xbb, 0xbf]) =>
        {
            decode_ansi(bytes)
        }
        result => result,
    }
}

#[cfg(windows)]
fn decode_ansi(bytes: &[u8]) -> Result<String, String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

    let length = i32::try_from(bytes.len()).map_err(|_| "ANSI INI is too large")?;
    // SAFETY: The first call requests the buffer size and the second uses a matching buffer.
    unsafe {
        let units = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, std::ptr::null_mut(), 0);
        if units == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut wide = vec![0; units as usize];
        let count =
            MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, wide.as_mut_ptr(), units);
        if count == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        String::from_utf16(&wide[..count as usize]).map_err(|_| "invalid ANSI INI".into())
    }
}

#[cfg(not(windows))]
fn decode_ansi(_bytes: &[u8]) -> Result<String, String> {
    Err("expected UTF-8 or UTF-16 with a BOM".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn keeps_quotes_in_ini_substitution_lists_and_raw_commands() {
        let (sections, variables, _, _) = read_source(
            r#"
[Variables]
Date2="01":"st","30":"th","31":"st"
[MeasureDate]
Measure=String
String=30
Substitute=#Date2#
[Meter]
Meter=String
Text=" %1%2."
LeftMouseUpAction="C:\Program Files\App.exe" "arg text"
"#,
        )
        .unwrap();
        assert_eq!(variables["date2"], r#""01":"st","30":"th","31":"st""#);
        let measure = sections
            .iter()
            .find(|section| section.name == "measuredate")
            .unwrap();
        let measure = super::super::parse_measure(
            &measure.name,
            &super::super::expand_options(&measure.options, &variables),
            &std::collections::HashMap::new(),
            Path::new("."),
        )
        .unwrap();
        let mut actual = String::new();
        measure.write_text(&mut actual, 1, 0);
        assert_eq!(actual, "th");
        let meter = sections
            .iter()
            .find(|section| section.name == "meter")
            .unwrap();
        assert_eq!(meter.options["text"], " %1%2.");
        assert_eq!(
            meter.options["leftmouseupaction"],
            r#""C:\Program Files\App.exe" "arg text""#
        );
    }

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixtures(PathBuf);

    impl Fixtures {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let root = std::env::temp_dir()
                    .join(format!("rainmeter-rust-test-{}-{id}", std::process::id()));
                match fs::create_dir(&root) {
                    Ok(()) => return Self(root),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("Unable to create test directory: {error}"),
                }
            }
        }

        fn write(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for Fixtures {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn merges_nested_includes_in_order_with_suite_resources() {
        let fixtures = Fixtures::new();
        let main = fixtures.write("Skins/Example/Widget/Main.ini", concat!(
            "[Variables]\nName=layout\nShared=before\n@Include=Files/#Name#.inc\n",
            "After=main\n@IncludeResources=#@#colors.inc\n@includeresources=ignored.inc\n[End]\n",
        ));
        fixtures.write(
            "Skins/Example/Widget/Files/layout.inc",
            concat!(
                "[Variables]\nShared=included\nAfter=included\n@Include='next.inc'\n",
                "[Panel]\nMeter=Shape\n",
            ),
        );
        fixtures.write(
            "Skins/Example/Widget/Files/next.inc",
            "[Counter]\nMeasure=Calc\n",
        );
        fixtures.write(
            "Skins/Example/@Resources/colors.inc",
            "[Colors]\nBlue=5,20,40\n",
        );

        let (sections, variables, warnings, _) = read(&main, None).unwrap();
        let names: Vec<_> = sections
            .iter()
            .map(|section| section.name.as_str())
            .collect();
        assert_eq!(names, ["variables", "counter", "panel", "colors", "end"]);
        assert_eq!(variables["shared"], "included");
        assert_eq!(variables["after"], "main");
        assert_eq!(variables["rootconfig"], "Example");
        assert!(warnings.is_empty());
    }

    #[test]
    fn continues_after_missing_and_circular_includes() {
        let fixtures = Fixtures::new();
        let main = fixtures.write(
            "Suite/Main.ini",
            concat!(
                "[Variables]\n@Include=main.inc\n@IncludeMissing=missing.inc\n",
                "Title=still loaded\n",
            ),
        );
        fixtures.write(
            "Suite/main.inc",
            "[Rainmeter]\n@Include=Main.ini\nUpdate=250\n",
        );

        let (sections, variables, warnings, _) = read(&main, Some(&fixtures.0)).unwrap();
        assert_eq!(variables["title"], "still loaded");
        assert_eq!(sections[1].options["update"], "250");
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("@Include cycle"));
        assert!(warnings[1].contains("missing.inc"));
    }
}
