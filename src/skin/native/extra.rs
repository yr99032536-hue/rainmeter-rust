use crate::skin::{Options, integer_option, option, parse_number};
use std::{
    cell::RefCell,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, INVALID_HANDLE_VALUE, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    System::{Diagnostics::ToolHelp::*, SystemInformation::GetTickCount64},
    UI::WindowsAndMessaging::*,
};

pub(super) enum Measure {
    Loop(Loop),
    Uptime {
        seconds: Option<u64>,
        format: String,
        add_days: bool,
    },
    Process(String),
    Screen {
        kind: String,
        monitor: i32,
    },
}

pub(super) struct Loop {
    start: i32,
    end: i32,
    step: i32,
    count: i32,
    completed: u64,
    current: i32,
    first: bool,
    at_end: bool,
}
impl Loop {
    fn reset(&mut self) {
        self.current = self.start;
        self.completed = 0;
        self.first = true;
        self.at_end = false;
    }
    pub(super) fn bounds(&self) -> (f64, f64) {
        (
            self.start.min(self.end) as f64,
            self.start.max(self.end) as f64,
        )
    }
    fn next(&mut self) -> i32 {
        if self.first {
            self.first = false;
        } else if self.count <= 0 || self.completed < self.count as u64 {
            if self.at_end {
                self.current = self.start;
                self.at_end = false;
            } else {
                self.current = self.current.saturating_add(self.step);
                if (self.step > 0 && self.current >= self.end)
                    || (self.step <= 0 && self.current <= self.end)
                {
                    self.current = self.end;
                    self.completed += 1;
                    self.at_end = true;
                }
            }
        }
        self.current
    }
}
impl Measure {
    pub(super) fn parse(kind: &str, o: &Options) -> Result<Self, String> {
        Ok(match kind {
            "loop" => {
                let start = integer_option(o, "startvalue", 1)?;
                Self::Loop(Loop {
                    start,
                    end: integer_option(o, "endvalue", 100)?,
                    step: integer_option(o, "increment", 1)?,
                    count: integer_option(o, "loopcount", 0)?,
                    current: start,
                    completed: 0,
                    first: true,
                    at_end: false,
                })
            }
            "uptime" => {
                let format = option(o, "format", "%4!i!d %3!i!:%2!02i!").to_owned();
                Self::Uptime {
                    seconds: o
                        .get("secondsvalue")
                        .filter(|v| !v.is_empty())
                        .map(|v| parse_number(v).map(|n| n.abs() as u64))
                        .transpose()?,
                    add_days: !format.contains("%4")
                        && integer_option(o, "adddaystohours", 1)? != 0,
                    format,
                }
            }
            "process" => Self::Process(option(o, "processname", "").to_lowercase()),
            "sysinfo" => {
                let kind = option(o, "sysinfotype", "").to_ascii_uppercase();
                if !matches!(
                    kind.as_str(),
                    "SCREEN_WIDTH"
                        | "SCREEN_HEIGHT"
                        | "WORK_AREA_WIDTH"
                        | "WORK_AREA_HEIGHT"
                        | "VIRTUAL_SCREEN_WIDTH"
                        | "VIRTUAL_SCREEN_HEIGHT"
                        | "NUM_MONITORS"
                ) {
                    return Err(format!("unsupported SysInfoType={kind}"));
                }
                Self::Screen {
                    kind,
                    monitor: integer_option(o, "sysinfodata", -1)?,
                }
            }
            _ => return Err(format!("unsupported Measure={kind}")),
        })
    }
    pub(super) fn command(&mut self, command: &str) {
        if let Self::Loop(m) = self
            && command.eq_ignore_ascii_case("Reset")
        {
            m.reset()
        }
    }
    pub(super) fn sample(&mut self) -> (f64, Option<String>, Option<f64>) {
        match self {
            Self::Loop(m) => (m.next() as f64, None, Some(m.bounds().1)),
            Self::Uptime {
                seconds,
                format,
                add_days,
            } => {
                let t = seconds.unwrap_or_else(|| unsafe { GetTickCount64() } / 1000);
                let parts = [
                    t % 60,
                    (t / 60) % 60,
                    if *add_days { t / 3600 } else { (t / 3600) % 24 },
                    t / 86400,
                ];
                (t as f64, Some(format_uptime(format, parts)), None)
            }
            Self::Process(name) => (if process_exists(name) { 1.0 } else { -1.0 }, None, None),
            Self::Screen { kind, monitor } => (screen_dimension(kind, *monitor) as f64, None, None),
        }
    }
}

fn format_uptime(format: &str, parts: [u64; 4]) -> String {
    let mut result = String::new();
    let mut input = format.chars().peekable();
    while let Some(ch) = input.next() {
        if ch != '%' {
            result.push(ch);
            continue;
        }
        let Some(token) = input.next() else {
            result.push('%');
            break;
        };
        match token {
            '1'..='4' => {
                let mut spec = String::new();
                if input.next_if_eq(&'!').is_some() {
                    for ch in input.by_ref() {
                        if ch == '!' {
                            break;
                        }
                        spec.push(ch);
                    }
                }
                let width = spec
                    .trim_end_matches(['d', 'i', 'u'])
                    .parse::<usize>()
                    .unwrap_or(0)
                    .min(255);
                let v = parts[(token as usize) - ('1' as usize)];
                if spec.starts_with('0') {
                    result.push_str(&format!("{v:0width$}"));
                } else {
                    result.push_str(&format!("{v:width$}"));
                }
            }
            '%' => result.push('%'),
            'n' => result.push_str("\r\n"),
            'r' => result.push('\r'),
            't' => result.push('\t'),
            '0' => break,
            _ => {
                result.push('%');
                result.push(token);
            }
        }
    }
    result
}

fn process_exists(name: &str) -> bool {
    thread_local! { static CACHE: RefCell<Option<(Instant, Vec<String>)>> = const{RefCell::new(None)}; }
    CACHE.with_borrow_mut(|cache| {
        if cache
            .as_ref()
            .is_none_or(|(when, _)| when.elapsed() >= Duration::from_millis(250))
        {
            let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snap == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut names = Vec::new();
            let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
            while ok != 0 {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                names.push(String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase());
                ok = unsafe { Process32NextW(snap, &mut entry) };
            }
            unsafe { CloseHandle(snap) };
            *cache = Some((Instant::now(), names));
        }
        cache
            .as_ref()
            .is_some_and(|(_, all)| all.iter().any(|n| n == name))
    })
}

fn screen_dimension(kind: &str, index: i32) -> i32 {
    let metric = match kind {
        "VIRTUAL_SCREEN_WIDTH" => SM_CXVIRTUALSCREEN,
        "VIRTUAL_SCREEN_HEIGHT" => SM_CYVIRTUALSCREEN,
        "NUM_MONITORS" => SM_CMONITORS,
        "SCREEN_WIDTH" => SM_CXSCREEN,
        "SCREEN_HEIGHT" => SM_CYSCREEN,
        "WORK_AREA_WIDTH" => SM_CXFULLSCREEN,
        _ => SM_CYFULLSCREEN,
    };
    if kind.starts_with("VIRTUAL") || kind == "NUM_MONITORS" || index == -1 {
        return unsafe { GetSystemMetrics(metric) };
    }
    if index <= 0 || index > unsafe { GetSystemMetrics(SM_CMONITORS) } {
        return 0;
    }
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, ctx: isize) -> i32 {
        let mut info: MONITORINFO = unsafe { zeroed() };
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(h, &mut info) } != 0 {
            unsafe { &mut *(ctx as *mut Vec<MONITORINFO>) }.push(info);
        }
        1
    }
    let mut monitors = Vec::<MONITORINFO>::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect),
            &mut monitors as *mut _ as isize,
        )
    };
    monitors.sort_by_key(|m| m.dwFlags & 1 == 0);
    monitors.get(index as usize - 1).map_or(0, |m| {
        let rect = if kind.starts_with("WORK") {
            m.rcWork
        } else {
            m.rcMonitor
        };
        if kind.ends_with("WIDTH") {
            rect.right - rect.left
        } else {
            rect.bottom - rect.top
        }
    })
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CoreTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        class: u32,
        buffer: *mut std::ffi::c_void,
        len: u32,
        out: *mut u32,
    ) -> i32;
}
pub(super) fn core_times(index: usize) -> Option<(u64, u64)> {
    let mut needed = 0;
    unsafe { NtQuerySystemInformation(8, null_mut(), 0, &mut needed) };
    if needed == 0 || needed > 4 * 1024 * 1024 {
        return None;
    }
    let mut data = vec![CoreTimes::default(); (needed as usize).div_ceil(size_of::<CoreTimes>())];
    if unsafe { NtQuerySystemInformation(8, data.as_mut_ptr().cast(), needed, &mut needed) } < 0 {
        return None;
    }
    let core = data.get(index.checked_sub(1)?)?;
    Some((core.idle as u64, (core.kernel + core.user) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_uptime_and_clamps_finite_loops() {
        assert_eq!(
            format_uptime("%4!i!d %3!i!:%2!02i!:%1!02i!", [4, 3, 2, 1]),
            "1d 2:03:04"
        );
        let mut m = Measure::parse(
            "loop",
            &Options::from([
                ("endvalue".into(), "4".into()),
                ("increment".into(), "2".into()),
                ("loopcount".into(), "2".into()),
            ]),
        )
        .unwrap();
        assert_eq!(
            (0..8).map(|_| m.sample().0 as i32).collect::<Vec<_>>(),
            [1, 3, 4, 1, 3, 4, 4, 4]
        );
        m.command("Reset");
        assert_eq!(m.sample().0, 1.0);
    }
}
