#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Environment::GetCommandLineW;
    let tail = unsafe {
        let ptr = GetCommandLineW();
        let mut n = 0;
        while *ptr.add(n) != 0 {
            n += 1;
        }
        let line = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, n));
        let line = line.trim_start();
        if let Some(quoted) = line.strip_prefix('"') {
            quoted
                .split_once('"')
                .map(|(_, s)| s.trim_start().to_owned())
                .unwrap_or_default()
        } else {
            line.split_once(char::is_whitespace)
                .map(|(_, s)| s.trim_start().to_owned())
                .unwrap_or_default()
        }
    };
    let mut command =
        std::process::Command::new(std::env::current_exe()?.with_file_name("rainmeter-rust.exe"));
    if !tail.is_empty() {
        command.raw_arg(&tail);
    }
    let mut child = command.spawn()?;
    if tail.starts_with(['!', '[']) {
        std::process::exit(child.wait()?.code().unwrap_or(1));
    }
    Ok(())
}
#[cfg(not(windows))]
fn main() {}
