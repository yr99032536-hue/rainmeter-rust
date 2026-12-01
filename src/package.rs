use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::System::WindowsProgramming::{
    GetPrivateProfileSectionW, GetPrivateProfileStringW, WritePrivateProfileSectionW,
    WritePrivateProfileStringW,
};
use zip::ZipArchive;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Meta = BTreeMap<String, String>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Area {
    Skins,
    Settings,
}

struct Entry {
    index: usize,
    area: Area,
    path: PathBuf,
    clean_layout: bool,
}
pub struct Package {
    zip: ZipArchive<File>,
    meta: Meta,
    modern: bool,
    entries: Vec<Entry>,
    suites: BTreeSet<PathBuf>,
    components: BTreeSet<String>,
}

fn safe_parts(name: &str) -> Result<Vec<String>> {
    let name = name.replace('\\', "/");
    let name = name.strip_suffix('/').unwrap_or(&name);
    let mut parts = Vec::new();
    for part in name.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_uppercase();
        let numbered = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"));
        if part.is_empty()
            || part.ends_with([' ', '.'])
            || part.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c))
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || numbered.is_some_and(|n| {
                n.len() == 1 && n.as_bytes()[0].is_ascii_digit() || matches!(n, "¹" | "²" | "³")
            })
        {
            return Err(format!("Invalid path in package: {name}").into());
        }
        parts.push(part.to_owned());
    }
    Ok(parts)
}
fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}
fn field<'a>(m: &'a Meta, new: bool, a: &str, b: &str) -> &'a str {
    m.get(if new { a } else { b }).map_or("", String::as_str)
}
fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn decode(bytes: &[u8]) -> Result<String> {
    if let Some(rest) = bytes.strip_prefix(&[255, 254]) {
        if rest.len() % 2 != 0 {
            return Err("Incomplete UTF-16 metadata".into());
        }
        return Ok(String::from_utf16(
            &rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>(),
        )?);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(s.trim_start_matches('\u{feff}').into());
    }
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    let count = i32::try_from(bytes.len())?;
    let size =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), count, std::ptr::null_mut(), 0) };
    if size <= 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut text = vec![0; size as usize];
    if unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), count, text.as_mut_ptr(), size) }
        == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(String::from_utf16(&text)?)
}

fn metadata(bytes: &[u8], section: &str) -> Result<Meta> {
    let mut result = Meta::new();
    let mut active = false;
    for line in decode(bytes)?.lines().map(str::trim) {
        if let Some(s) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            active = same(s, section);
        } else if active
            && !line.starts_with(';')
            && let Some((k, v)) = line.split_once('=')
        {
            result.insert(
                k.trim().to_ascii_lowercase(),
                v.trim().trim_matches('"').to_owned(),
            );
        }
    }
    if result.get("name").is_none_or(|s| s.trim().is_empty()) {
        return Err("The package metadata is missing Name".into());
    }
    Ok(result)
}

fn version(s: &str) -> Result<[u32; 4]> {
    let mut values = [0; 4];
    for (i, p) in s.split('.').enumerate() {
        if i >= 4 {
            return Err("Invalid version".into());
        }
        values[i] = p.parse()?;
    }
    Ok(values)
}

#[repr(C)]
struct WinVersion {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut WinVersion) -> i32;
}
fn windows_version() -> Result<[u32; 4]> {
    let mut info: WinVersion = unsafe { std::mem::zeroed() };
    info.size = std::mem::size_of::<WinVersion>() as u32;
    if unsafe { RtlGetVersion(&mut info) } != 0 {
        return Err("Windows version lookup failed".into());
    }
    Ok([info.major, info.minor, info.build, 0])
}

const BUNDLED_PLUGINS: &[&str] = &[
    "ActionTimer",
    "AdvancedCPU",
    "AudioLevel",
    "CoreTemp",
    "FileView",
    "FolderInfo",
    "InputText",
    "iTunesPlugin",
    "MediaKey",
    "NowPlaying",
    "PerfMon",
    "PingPlugin",
    "PowerPlugin",
    "Process",
    "QuotePlugin",
    "RecycleManager",
    "ResMon",
    "RunCommand",
    "SpeedFanPlugin",
    "SysInfo",
    "UsageMonitor",
    "WebParser",
    "WifiStatus",
    "Win7AudioPlugin",
    "WindowMessagePlugin",
];

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let size = f.metadata()?.len();
        if size < 16 {
            return Err("Incomplete package".into());
        }
        f.seek(SeekFrom::End(-16))?;
        let mut footer = [0u8; 16];
        f.read_exact(&mut footer)?;
        let modern = &footer[9..] == b"RMSKIN\0";
        if modern && u64::from_le_bytes(footer[..8].try_into()?) != size - 16 {
            return Err("Package size does not match its footer".into());
        }
        f.rewind()?;
        let mut zip = ZipArchive::new(f)?;
        let mut names = Vec::new();
        let mut manifest = None;
        let mut seen = HashSet::new();
        for index in 0..zip.len() {
            let entry = zip.by_index(index)?;
            let parts = safe_parts(entry.name())?;
            if entry.is_dir() {
                continue;
            }
            if entry.is_symlink() {
                return Err("Symbolic links cannot be installed".into());
            }
            if !seen.insert(parts.join("/").to_lowercase()) {
                return Err("Duplicate package path".into());
            }
            let is_manifest = if modern {
                parts.len() == 1 && same(&parts[0], "RMSKIN.ini")
            } else {
                parts.last().is_some_and(|s| same(s, "Rainstaller.cfg"))
            };
            if is_manifest
                && manifest
                    .replace((index, parts[..parts.len() - 1].to_vec()))
                    .is_some()
            {
                return Err("Multiple package manifests".into());
            }
            names.push((index, parts));
        }
        let (index, base) = manifest.ok_or("Package manifest not found")?;
        let mut bytes = Vec::new();
        let file = zip.by_index(index)?;
        file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("Package manifest too large".into());
        }
        let meta = metadata(&bytes, if modern { "rmskin" } else { "rainstaller" })?;
        let required = field(&meta, modern, "minimumrainmeter", "minrainmeterver");
        if !required.is_empty() && version(required)? > [4, 5, 28, 3936] {
            return Err(format!("Package requires Rainmeter {required}").into());
        }
        if let Some(w) = meta.get("minimumwindows").filter(|s| !s.is_empty())
            && version(w)? > windows_version()?
        {
            return Err(format!("Package requires Windows {w}").into());
        }
        let mut entries = Vec::new();
        let mut suites = BTreeSet::new();
        let mut components = BTreeSet::new();
        let mut fonts = Vec::new();
        for (index, parts) in names {
            let Some(p) = parts.strip_prefix(base.as_slice()) else {
                continue;
            };
            let [component, item, rest @ ..] = p else {
                continue;
            };
            let relative: PathBuf = p[1..].iter().collect();
            let dest = if same(component, "Skins")
                && !rest.is_empty()
                && !["Backup", "@Backup", "@Vault"]
                    .iter()
                    .any(|s| same(s, item))
            {
                suites.insert(PathBuf::from(item));
                Some((Area::Skins, relative, false))
            } else if same(component, if modern { "Layouts" } else { "Themes" })
                && !rest.is_empty()
                && !["Backup", "@Backup"].iter().any(|s| same(s, item))
                && relative
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case(if modern { "ini" } else { "thm" }))
            {
                Some((
                    Area::Settings,
                    PathBuf::from("Layouts").join(relative.with_extension("ini")),
                    true,
                ))
            } else if !modern
                && same(component, "Addons")
                && !rest.is_empty()
                && !["Backup", "Rainstaller", "RainBackup"]
                    .iter()
                    .any(|s| same(s, item))
            {
                Some((
                    Area::Settings,
                    PathBuf::from("Addons").join(relative),
                    false,
                ))
            } else if same(component, "Plugins")
                && same(
                    item,
                    if cfg!(target_pointer_width = "64") {
                        "64bit"
                    } else {
                        "32bit"
                    },
                )
                && rest.len() == 1
                && relative
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("dll"))
                && !BUNDLED_PLUGINS.iter().any(|s| {
                    relative
                        .file_stem()
                        .is_some_and(|p| p.eq_ignore_ascii_case(s))
                })
            {
                Some((
                    Area::Settings,
                    PathBuf::from("Plugins").join(&rest[0]),
                    false,
                ))
            } else if !modern
                && same(component, "Fonts")
                && rest.is_empty()
                && relative
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("ttf"))
            {
                fonts.push((index, item.clone()));
                None
            } else {
                None
            };
            if let Some((area, path, clean_layout)) = dest {
                components.insert(format!(
                    "{component}/{}",
                    if same(component, "Plugins") {
                        &rest[0]
                    } else {
                        item
                    }
                ));
                entries.push(Entry {
                    index,
                    area,
                    path,
                    clean_layout,
                });
            }
        }
        for (index, font) in fonts {
            for suite in &suites {
                entries.push(Entry {
                    index,
                    area: Area::Skins,
                    path: suite.join("@Resources/Fonts").join(&font),
                    clean_layout: false,
                });
            }
        }
        if entries.is_empty() {
            return Err("Package has no installable components".into());
        }
        let mut targets = HashSet::new();
        for e in &entries {
            if !targets.insert((e.area, e.path.to_string_lossy().to_lowercase())) {
                return Err("Conflicting package components".into());
            }
        }
        Ok(Self {
            zip,
            meta,
            modern,
            entries,
            suites,
            components,
        })
    }

    pub fn summary(&self) -> String {
        let mut out = self.meta["name"].clone();
        for key in ["version", "author"] {
            if let Some(v) = self.meta.get(key).filter(|v| !v.is_empty()) {
                out.push_str("  ");
                out.push_str(v)
            }
        }
        out.push_str("\n\n");
        out.push_str(
            &self
                .components
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
        );
        out
    }

    pub fn load_commands(&self) -> Vec<Vec<OsString>> {
        let mode = field(&self.meta, self.modern, "loadtype", "launchtype");
        let target = field(&self.meta, self.modern, "load", "launchcommand");
        if target.is_empty() || mode.is_empty() {
            return Vec::new();
        }
        if same(mode, if self.modern { "Skin" } else { "Load" }) {
            target
                .split('|')
                .filter_map(|s| {
                    let parts = safe_parts(s).ok()?;
                    if parts.len() < 2
                        || !self
                            .suites
                            .iter()
                            .any(|p| p.as_os_str().eq_ignore_ascii_case(&parts[0]))
                    {
                        return None;
                    }
                    let (ini, config) = parts.split_last()?;
                    Some(vec![
                        "!ActivateConfig".into(),
                        config.join("\\").into(),
                        ini.into(),
                    ])
                })
                .collect()
        } else if safe_parts(target).is_ok_and(|s| s.len() == 1)
            && self
                .entries
                .iter()
                .any(|e| e.clean_layout && e.path.starts_with(Path::new("Layouts").join(target)))
        {
            vec![vec!["!LoadLayout".into(), target.into()]]
        } else {
            Vec::new()
        }
    }
}

static SERIAL: AtomicU32 = AtomicU32::new(0);
const REPARSE: u32 = 0x400;
fn check_target(root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut current = root.to_owned();
    for part in rel.components() {
        let std::path::Component::Normal(name) = part else {
            return Err("Invalid installation path".into());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(m) if m.file_attributes() & REPARSE != 0 => {
                return Err(format!(
                    "Refusing a redirected component path: {}",
                    current.display()
                )
                .into());
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(current)
}
struct Stage {
    root: PathBuf,
    dir: PathBuf,
    retain: bool,
}
impl Stage {
    fn new(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        loop {
            let id = SERIAL.fetch_add(1, Ordering::Relaxed);
            let dir = root.join(format!(".rainmeter-install-{}-{id}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    return Ok(Self {
                        root,
                        dir,
                        retain: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    fn payload(&self, path: &Path) -> PathBuf {
        self.dir.join("payload").join(path)
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.retain
            && self.dir.parent() == Some(self.root.as_path())
            && self
                .dir
                .file_name()
                .is_some_and(|s| s.to_string_lossy().starts_with(".rainmeter-install-"))
            && fs::symlink_metadata(&self.dir).is_ok_and(|m| m.file_attributes() & REPARSE == 0)
        {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

struct Moves {
    moved: Vec<(PathBuf, PathBuf)>,
    created: Vec<PathBuf>,
}
impl Moves {
    fn mkdir(&mut self, dir: &Path) -> io::Result<()> {
        if dir.is_dir() {
            return Ok(());
        }
        if let Some(parent) = dir.parent() {
            self.mkdir(parent)?;
        }
        fs::create_dir(dir)?;
        self.created.push(dir.to_owned());
        Ok(())
    }
    fn relocate(&mut self, from: &Path, to: &Path) -> Result<()> {
        self.mkdir(to.parent().ok_or("invalid rename target")?)?;
        fs::rename(from, to)
            .map_err(|e| format!("Could not move {} to {}: {e}", from.display(), to.display()))?;
        self.moved.push((from.into(), to.into()));
        Ok(())
    }
    fn undo(&mut self) -> Result<()> {
        for (from, to) in self.moved.iter().rev() {
            fs::rename(to, from)?;
        }
        for dir in self.created.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }
}

fn retained_variables(old: &Path, new: &Path) -> Result<()> {
    fn variables(path: &Path) -> Result<BTreeMap<String, (String, String)>> {
        let path = wide(path);
        let mut size = 4096;
        loop {
            let mut buffer = vec![0; size];
            let count = unsafe {
                GetPrivateProfileSectionW(
                    wide("Variables").as_ptr(),
                    buffer.as_mut_ptr(),
                    size as u32,
                    path.as_ptr(),
                )
            } as usize;
            if count + 2 < size {
                return Ok(buffer[..count]
                    .split(|&c| c == 0)
                    .filter_map(|line| {
                        let line = String::from_utf16_lossy(line);
                        let (k, v) = line.split_once('=')?;
                        Some((k.to_ascii_lowercase(), (k.into(), v.into())))
                    })
                    .collect());
            }
            size = size
                .checked_mul(2)
                .filter(|n| *n <= 4 * 1024 * 1024)
                .ok_or("Variables section too large")?;
        }
    }
    if !old.is_file() || !new.is_file() {
        return Ok(());
    }
    let source = variables(old)?;
    let destination = variables(new)?;
    let path = wide(new);
    for (key, (spelling, _)) in destination {
        if let Some((_, value)) = source.get(&key)
            && unsafe {
                WritePrivateProfileStringW(
                    wide("Variables").as_ptr(),
                    wide(spelling).as_ptr(),
                    wide(value).as_ptr(),
                    path.as_ptr(),
                )
            } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn skins_root(profile: &Path) -> Result<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let read = unsafe {
        GetPrivateProfileStringW(
            wide("Rainmeter").as_ptr(),
            wide("SkinPath").as_ptr(),
            std::ptr::null(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            wide(profile).as_ptr(),
        )
    };
    if read == 0 {
        return Err(format!("SkinPath is missing in {}", profile.display()).into());
    }
    let path = PathBuf::from(String::from_utf16(&buf[..read as usize])?);
    Ok(profile.parent().ok_or("Invalid profile path")?.join(path))
}

impl Package {
    pub fn install(&mut self, skins: &Path, settings: &Path) -> Result<()> {
        let mut stages = [Stage::new(skins)?, Stage::new(settings)?];
        let roots: BTreeSet<_> = stages.iter().map(|s| s.root.clone()).collect();
        let mut locks = Vec::new();
        for root in roots {
            let lock = check_target(&root, Path::new(".rainmeter-install.lock"))?;
            // Share mode zero serializes installers; Windows removes the lock on process exit.
            locks.push(
                OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .share_mode(0)
                    .custom_flags(0x04000000)
                    .open(lock)
                    .map_err(|e| {
                        format!("Could not lock install directory {}: {e}", root.display())
                    })?,
            );
        }
        for e in &self.entries {
            let stage = &stages[e.area as usize];
            if e.path.components().next().is_some_and(|p| {
                p.as_os_str()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with(".rainmeter-install")
            }) {
                return Err("Reserved installation directory".into());
            }
            check_target(&stage.root, &e.path)?;
            let file = stage.payload(&e.path);
            fs::create_dir_all(file.parent().ok_or("Missing destination directory")?)?;
            let mut output = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&file)?;
            io::copy(&mut self.zip.by_index(e.index)?, &mut output)?;
            drop(output);
            if e.clean_layout
                && unsafe {
                    WritePrivateProfileSectionW(
                        wide("Rainmeter").as_ptr(),
                        std::ptr::null(),
                        wide(&file).as_ptr(),
                    )
                } == 0
            {
                return Err(format!("Could not prepare layout {}", e.path.display()).into());
            }
        }
        let merge = field(&self.meta, self.modern, "mergeskins", "merge")
            .parse::<i32>()
            .unwrap_or(0)
            != 0;
        let mut moves = Moves {
            moved: vec![],
            created: vec![],
        };
        let commit = (|| -> Result<()> {
            if !merge {
                let skin = &stages[Area::Skins as usize];
                for filename in field(&self.meta, self.modern, "variablefiles", "keepvar")
                    .split('|')
                    .filter(|s| !s.trim().is_empty())
                {
                    let parts = safe_parts(filename.trim())?;
                    if !self
                        .suites
                        .iter()
                        .any(|p| p.as_os_str().eq_ignore_ascii_case(&parts[0]))
                    {
                        continue;
                    }
                    let rel: PathBuf = parts.iter().collect();
                    retained_variables(&check_target(&skin.root, &rel)?, &skin.payload(&rel))?;
                }
                for suite in &self.suites {
                    let installed = check_target(&skin.root, suite)?;
                    if installed.exists() {
                        if !installed.is_dir() {
                            return Err(
                                format!("{} is not a skin directory", installed.display()).into()
                            );
                        }
                        let backup = check_target(&skin.root, &Path::new("@Backup").join(suite))?;
                        if backup.exists() {
                            // Keep prior user backups. The standard @Backup/Suite path always has the latest copy.
                            let mut index = 1;
                            loop {
                                let alt = Path::new("@Backup").join(format!(
                                    "{}.{}",
                                    suite.display(),
                                    index
                                ));
                                let alt = check_target(&skin.root, &alt)?;
                                if !alt.exists() {
                                    moves.relocate(&backup, &alt)?;
                                    break;
                                }
                                index += 1;
                            }
                        }
                        moves.relocate(&installed, &backup)?;
                    }
                    moves.relocate(&skin.payload(suite), &installed)?;
                }
            }
            for (index, e) in self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| merge || e.area != Area::Skins)
            {
                let stage = &stages[e.area as usize];
                let installed = check_target(&stage.root, &e.path)?;
                if installed.exists() {
                    if !installed.is_file() {
                        return Err(
                            format!("Cannot replace directory {}", installed.display()).into()
                        );
                    }
                    let undo = if e.area == Area::Settings
                        && e.path.starts_with("Plugins")
                        && OpenOptions::new().write(true).open(&installed).is_err()
                    {
                        // A mapped image can be renamed but cannot be deleted until its last user exits.
                        // Keep it as a recoverable plugin backup instead of stranding installer staging.
                        let mut revision = 0u64;
                        loop {
                            let suffix = if revision == 0 {
                                "@Backup".to_owned()
                            } else {
                                format!("@Backup/{revision}")
                            };
                            let path =
                                check_target(&stage.root, &Path::new(&suffix).join(&e.path))?;
                            if !path.exists() {
                                break path;
                            }
                            revision += 1;
                        }
                    } else {
                        stage.dir.join("undo").join(index.to_string())
                    };
                    moves.relocate(&installed, &undo)?;
                }
                moves.relocate(&stage.payload(&e.path), &installed)?;
            }
            Ok(())
        })();
        if let Err(cause) = commit {
            if let Err(undo) = moves.undo() {
                for stage in &mut stages {
                    stage.retain = true;
                }
                return Err(format!("{cause}. Recovery folders {} and {} were retained after a rollback error: {undo}",stages[0].dir.display(),stages[1].dir.display()).into());
            }
            return Err(cause);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn rejects_unsafe_windows_package_paths() {
        for name in [
            "../file",
            "Skins/../../file",
            "C:\\file",
            "//server/share",
            "Skins/test/file:stream",
            "Skins/AUX.log",
            "Skins/.. /file",
        ] {
            assert!(safe_parts(name).is_err(), "{name}");
        }
        assert_eq!(
            safe_parts("Skins\\Demo\\@Resources\\Fonts\\Text.ttf")
                .unwrap()
                .len(),
            5
        );
    }

    #[test]
    fn installs_skin_and_restores_replaced_files_if_a_later_component_fails() {
        let test = std::env::temp_dir().join(format!(
            "rm-package-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&test).unwrap();
        let path = test.join("fixture.rmskin");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, bytes) in [
            ("RMSKIN.ini", b"[rmskin]\nName=Fixture\n".as_slice()),
            ("Skins/Fixture/New.ini", b"new"),
            ("Plugins/64bit/Demo.dll", b"plugin"),
        ] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        let mut out = writer.finish().unwrap();
        let len = out.stream_position().unwrap();
        out.write_all(&len.to_le_bytes()).unwrap();
        out.write_all(b"\0RMSKIN\0").unwrap();
        drop(out);
        let skins = test.join("Skins");
        let settings = test.join("Settings");
        fs::create_dir_all(skins.join("Fixture")).unwrap();
        fs::write(skins.join("Fixture/old.ini"), "old").unwrap();
        fs::create_dir_all(settings.join("Plugins/Demo.dll")).unwrap();
        let mut pkg = Package::open(&path).unwrap();
        assert!(pkg.install(&skins, &settings).is_err());
        assert_eq!(fs::read(skins.join("Fixture/old.ini")).unwrap(), b"old");
        assert!(!skins.join("Fixture/New.ini").exists());
        fs::remove_dir(settings.join("Plugins/Demo.dll")).unwrap();
        pkg.install(&skins, &settings).unwrap();
        assert_eq!(
            fs::read(skins.join("@Backup/Fixture/old.ini")).unwrap(),
            b"old"
        );
        assert_eq!(fs::read(skins.join("Fixture/New.ini")).unwrap(), b"new");
        assert_eq!(
            fs::read(settings.join("Plugins/Demo.dll")).unwrap(),
            b"plugin"
        );
        drop(pkg);
        fs::remove_dir_all(test).unwrap();
    }
}
