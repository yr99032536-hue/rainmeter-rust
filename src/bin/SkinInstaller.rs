#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../package.rs"]
mod package;

#[cfg(windows)]
mod installer {
    use super::package;
    use std::error::Error;
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode};
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
    };

    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(Some(0)).collect()
    }
    fn message(text: &str, kind: u32) -> i32 {
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                wide(text).as_ptr(),
                wide("Rainmeter Rust — Skin Installer").as_ptr(),
                kind,
            )
        }
    }

    fn choose() -> Option<PathBuf> {
        let mut file = vec![0u16; 32768];
        let filter = wide("Rainmeter packages\0*.rmskin;*.zip\0\0");
        let mut options: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        options.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        options.lpstrFilter = filter.as_ptr();
        options.lpstrFile = file.as_mut_ptr();
        options.nMaxFile = file.len() as u32;
        options.Flags = OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
        if unsafe { GetOpenFileNameW(&mut options) } == 0 {
            return None;
        }
        let end = file.iter().position(|n| *n == 0)?;
        Some(OsString::from_wide(&file[..end]).into())
    }
    fn send(profile: &Path, commands: Vec<Vec<OsString>>) -> Result<(), Box<dyn Error>> {
        let host = std::env::current_exe()?.with_file_name("rainmeter-rust.exe");
        for args in commands {
            let status = Command::new(&host)
                .env("RAINMETER_RUST_PROFILE", profile)
                .args(args)
                .status()?;
            if !status.success() {
                return Err(format!("The host returned {status}").into());
            }
        }
        Ok(())
    }

    fn run(args: Vec<OsString>, yes: bool) -> Result<(), Box<dyn Error>> {
        let mut args = args.into_iter();
        let mut filename = None;
        let mut profile = None;
        let mut root = None;
        let mut load = true;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--yes") => {}
                Some("--no-load") => load = false,
                Some("--profile") => {
                    profile = Some(PathBuf::from(args.next().ok_or("Missing --profile path")?))
                }
                Some("--skins-root") => {
                    root = Some(PathBuf::from(
                        args.next().ok_or("Missing --skins-root path")?,
                    ))
                }
                Some(s) if s.starts_with("--") => return Err(format!("Unknown option {s}").into()),
                _ if filename.is_none() => filename = Some(PathBuf::from(arg)),
                _ => return Err("Specify one package file".into()),
            }
        }
        let filename = match filename {
            Some(p) => p,
            None if yes => return Err("Package file is required".into()),
            None => match choose() {
                Some(p) => p,
                None => return Ok(()),
            },
        };
        if !filename
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("rmskin") || s.eq_ignore_ascii_case("zip"))
        {
            return Err("Choose a .rmskin or legacy .zip package".into());
        }
        let mut package = package::Package::open(&filename)?;
        let profile = std::path::absolute(
            profile
                .or_else(|| std::env::var_os("RAINMETER_RUST_PROFILE").map(PathBuf::from))
                .or_else(|| {
                    std::env::var_os("APPDATA")
                        .map(|d| Path::new(&d).join("Rainmeter/Rainmeter.ini"))
                })
                .ok_or("Rainmeter profile directory is unavailable")?,
        )?;
        let root = match root {
            Some(path) => path,
            None => package::skins_root(&profile)?,
        };
        if !yes
            && message(
                &format!(
                    "Install this package?\n\n{}\n\nSkin directory\n{}",
                    package.summary(),
                    root.display()
                ),
                MB_YESNO | MB_ICONQUESTION,
            ) != IDYES
        {
            return Ok(());
        }
        package.install(&root, profile.parent().ok_or("Invalid profile path")?)?;
        if load {
            let mut commands = vec![vec!["!RefreshApp".into()]];
            commands.extend(package.load_commands());
            if let Err(e) = send(&profile, commands) {
                let detail = format!(
                    "The package was installed. The running host could not apply its startup actions. {e}"
                );
                eprintln!("{detail}");
                if !yes {
                    message(&detail, MB_ICONINFORMATION);
                }
                return Ok(());
            }
        }
        if !yes {
            message("Package installed.", MB_ICONINFORMATION);
        }
        Ok(())
    }
    pub fn main() -> ExitCode {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let yes = args.iter().any(|v| v == "--yes");
        match run(args, yes) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                if !yes {
                    message(&e.to_string(), MB_ICONERROR);
                }
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    installer::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("Skin Installer requires Windows");
    std::process::ExitCode::FAILURE
}
