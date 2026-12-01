use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr::null;

use windows_sys::Win32::Foundation::{CO_E_APPNOTFOUND, ERROR_NO_ASSOCIATION, HWND};
use windows_sys::Win32::Media::Audio::{
    PlaySoundW, SND_ASYNC, SND_FILENAME, SND_LOOP, SND_NODEFAULT, SND_PURGE,
};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::UI::Shell::{
    SE_ERR_NOASSOC, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW, SW_SHOWNORMAL,
};
use windows_sys::core::w;

const LEGACY_WINDOWS_CALENDAR: &str = r"shell:AppsFolder\microsoft.windowscommunicationsapps_8wekyb3d8bbwe!microsoft.windowslive.calendar";
const OUTLOOK_CALENDAR: &str = "ms-outlook:launch:calendar";

#[derive(Debug, PartialEq, Eq)]
enum Request<'a> {
    Open { target: &'a str, args: &'a str },
    Play { path: &'a str, repeated: bool },
    StopSound,
}

fn parse(raw: &str) -> Result<Request<'_>, String> {
    let raw = raw.trim();
    let (first, suffix) = raw
        .split_once(char::is_whitespace)
        .map_or((raw, ""), |(part, rest)| (part, rest.trim_start()));
    if first.eq_ignore_ascii_case("playstop") && suffix.is_empty() {
        return Ok(Request::StopSound);
    }
    let repeated = first.eq_ignore_ascii_case("playloop");
    if repeated || first.eq_ignore_ascii_case("play") {
        let path = suffix
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(suffix);
        if path.is_empty() {
            return Err("The action is missing a sound file".into());
        }
        return Ok(Request::Play { path, repeated });
    }
    let (target, args) = if let Some(quoted) = raw.strip_prefix('"') {
        quoted
            .split_once('"')
            .ok_or("Missing closing quote around the launch target")?
    } else {
        (first, suffix)
    };
    if target.is_empty() || target.starts_with('!') {
        return Err("The action is missing an external target".into());
    }
    Ok(Request::Open {
        target,
        args: args.trim_start(),
    })
}

pub(crate) fn open(raw: &str, skin_directory: &Path, window: HWND) -> Result<(), String> {
    let raw = raw.trim();
    // Bare absolute file actions are produced by variables such as #@#Variables.inc.
    if !raw.starts_with('"') && raw.contains(char::is_whitespace) {
        let expanded = expand_env(raw)?;
        let full = Path::new(&expanded);
        if full.is_absolute() && full.exists() {
            return shell_open(raw, "", skin_directory, window);
        }
    }
    match parse(raw)? {
        Request::Open { target, args } => {
            if args.is_empty()
                && target.eq_ignore_ascii_case(LEGACY_WINDOWS_CALENDAR)
                && shell_open(OUTLOOK_CALENDAR, "", skin_directory, window).is_ok()
            {
                return Ok(());
            }
            shell_open(target, args, skin_directory, window)
        }
        Request::StopSound => {
            // SAFETY: No inputs are borrowed when stopping playback.
            unsafe { PlaySoundW(null(), std::ptr::null_mut(), SND_PURGE) };
            Ok(())
        }
        Request::Play { path, repeated } => {
            let expanded = expand_env(path)?;
            let path = wide(skin_directory.join(expanded).as_os_str())?;
            let flags = if repeated {
                SND_LOOP | SND_NODEFAULT
            } else {
                0
            };
            // SAFETY: The NUL-terminated file name is borrowed only during the call.
            let played = unsafe {
                PlaySoundW(
                    path.as_ptr(),
                    std::ptr::null_mut(),
                    SND_FILENAME | SND_ASYNC | flags,
                )
            };
            if played == 0 {
                return Err("Windows could not play the sound file".into());
            }
            Ok(())
        }
    }
}

fn shell_open(target: &str, args: &str, skin_directory: &Path, window: HWND) -> Result<(), String> {
    let mut expanded = expand_env(target)?;
    if target.eq_ignore_ascii_case(r"%APPDATA%\Spotify\Spotify.exe")
        && !Path::new(&expanded).is_file()
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        let alias = Path::new(&local).join(r"Microsoft\WindowsApps\Spotify.exe");
        if alias.exists() {
            expanded = alias.into_os_string();
        }
    }
    let args = expand_env(args)?;
    let path = Path::new(&expanded);
    let uri = expanded.to_str().is_some_and(has_uri_scheme);
    let relative_to_skin = skin_directory.join(path);
    let target_path = if !uri && !path.is_absolute() && relative_to_skin.exists() {
        relative_to_skin.as_path()
    } else {
        path
    };
    if let Some(operation) = power_operation(target_path, &args.to_string_lossy()) {
        // SAFETY: Both strings are static and window is the current skin or NULL.
        if unsafe {
            MessageBoxW(
                window,
                operation,
                w!("Rainmeter Rust"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        } != IDYES
        {
            return Ok(());
        }
    }

    let parameters = wide(&args)?;
    let directory = target_path
        .is_absolute()
        .then(|| target_path.parent())
        .flatten()
        .map(|path| wide(path.as_os_str()))
        .transpose()?;
    let directory_target = !uri && target_path.is_dir();
    let target = wide(target_path.as_os_str())?;
    // SAFETY: All pointers address retained, NUL-terminated buffers until ShellExecuteExW returns.
    // The unused SHELLEXECUTEINFOW fields must be zero and remain within the caller's struct.
    unsafe {
        let mut shell: SHELLEXECUTEINFOW = std::mem::zeroed();
        shell.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        shell.fMask = SEE_MASK_FLAG_NO_UI;
        shell.hwnd = window;
        shell.lpVerb = w!("open");
        shell.lpFile = target.as_ptr();
        shell.nShow = SW_SHOWNORMAL;
        if !directory_target && !uri {
            shell.lpParameters = parameters.as_ptr();
            shell.lpDirectory = directory.as_ref().map_or(null(), |path| path.as_ptr());
        }
        if ShellExecuteExW(&mut shell) == 0 {
            let error = std::io::Error::last_os_error();
            if (shell.hInstApp as usize == SE_ERR_NOASSOC as usize
                || matches!(error.raw_os_error(), Some(code) if code == ERROR_NO_ASSOCIATION as i32 || code == CO_E_APPNOTFOUND))
                && args.is_empty()
                && target_path.is_file()
                && target_path.extension().is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("ini") || extension.eq_ignore_ascii_case("inc")
                })
            {
                let notepad = std::env::var_os("SystemRoot")
                    .map(|root| Path::new(&root).join(r"System32\notepad.exe"))
                    .ok_or("Windows system directory is unavailable")?;
                std::process::Command::new(notepad)
                    .arg(target_path)
                    .spawn()
                    .map_err(|err| format!("Could not open the skin file in Notepad: {err}"))?;
                return Ok(());
            }
            return Err(format!(
                "Windows could not open the configured target: {error}"
            ));
        }
    }
    Ok(())
}

fn has_uri_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    // A drive letter is not a URI. Windows owns the association for recognised schemes.
    scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
}

fn power_operation(target: &Path, args: &str) -> Option<*const u16> {
    let executable = target.file_stem()?.to_str()?;
    if executable.eq_ignore_ascii_case("shutdown")
        && args.split_whitespace().any(|arg| {
            matches!(
                arg.to_ascii_lowercase().trim_start_matches(['/', '-']),
                "s" | "p" | "r" | "g" | "h" | "l"
            )
        })
    {
        return Some(w!("Run the power action configured for this skin?"));
    }
    if executable.eq_ignore_ascii_case("rundll32")
        && args
            .split_whitespace()
            .next()
            .is_some_and(|first| first.eq_ignore_ascii_case("powrprof.dll,SetSuspendState"))
    {
        return Some(w!(
            "Put this PC to sleep using the action configured for this skin?"
        ));
    }
    None
}

pub(crate) fn expand_env(value: &str) -> Result<std::ffi::OsString, String> {
    if !value.contains('%') {
        return Ok(value.into());
    }
    let input = wide(OsStr::new(value))?;
    let mut output = Vec::new();
    loop {
        // SAFETY: Input is terminated and the output points to output.len() allocated u16s.
        let length = unsafe {
            ExpandEnvironmentStringsW(input.as_ptr(), output.as_mut_ptr(), output.len() as u32)
        };
        match length as usize {
            0 => return Err(std::io::Error::last_os_error().to_string()),
            count if count <= output.len() => {
                return Ok(std::ffi::OsString::from_wide(&output[..count - 1]));
            }
            count => output.resize(count, 0),
        }
    }
}

fn wide(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err("The action contains an embedded NUL".into());
    }
    units.push(0);
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_windows_quoting_and_parameters() {
        assert_eq!(
            parse(r#""%APPDATA%\My App\App.exe"   /open "C:\My Files\한글.txt""#),
            Ok(Request::Open {
                target: r"%APPDATA%\My App\App.exe",
                args: r#"/open "C:\My Files\한글.txt""#,
            })
        );
        assert_eq!(
            parse("Explorer Shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            Ok(Request::Open {
                target: "Explorer",
                args: "Shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            })
        );
        assert!(parse("\"unfinished.exe").is_err());
    }

    #[test]
    fn distinguishes_links_from_paths_and_sound_builtins() {
        assert!(has_uri_scheme("shell:RecycleBinFolder"));
        assert!(has_uri_scheme("https://example.com/a%20b"));
        assert!(!has_uri_scheme(r"C:\Program Files\Chrome.exe"));
        assert!(!has_uri_scheme(r"\\server\share"));
        assert_eq!(
            parse(r#"Play "%WINDIR%\Media\tada.wav""#),
            Ok(Request::Play {
                path: r"%WINDIR%\Media\tada.wav",
                repeated: false
            })
        );
        assert_eq!(parse("PlayStop"), Ok(Request::StopSound));
    }

    #[test]
    fn confirmation_is_limited_to_power_commands() {
        assert!(power_operation(Path::new("shutdown.exe"), "/s /t 0").is_some());
        assert!(
            power_operation(
                Path::new("rundll32.exe"),
                "powrprof.dll,SetSuspendState 0,1,0"
            )
            .is_some()
        );
        assert!(power_operation(Path::new("shutdown.exe"), "/a").is_none());
        assert!(power_operation(Path::new("chrome.exe"), "https://example.com").is_none());
    }
}
