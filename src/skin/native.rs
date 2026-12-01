mod extra;
mod player;
pub(crate) mod stats;
mod sysinfo;
mod wifi;
use super::{Options, integer_option, option, parse_number};
use std::{
    cell::RefCell,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    NetworkManagement::IpHelper::{
        FreeMibTable, GetBestInterface, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK,
    },
    Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW},
    System::{
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::GetSystemTimes,
    },
    UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW},
};

pub(super) struct NativeMeasure {
    pub value: f64,
    pub text: Option<String>,
    source: Source,
}

enum Source {
    Extra(extra::Measure),
    Wifi(wifi::Wifi),
    Player(player::NowPlaying),
    Cpu {
        processor: usize,
        previous: Option<(u64, u64)>,
    },
    Memory {
        kind: MemoryKind,
        total: bool,
    },
    Disk {
        path: Vec<u16>,
        total: bool,
        quota: bool,
        ignore_removable: bool,
        label: bool,
        drive_type: bool,
    },
    Registry(super::registry::Registry),
    Network(Network),
    Recycle {
        size: bool,
    },
}

enum MemoryKind {
    Physical,
    Swap,
    Combined,
}

impl NativeMeasure {
    pub fn parse(kind: &str, options: &Options) -> Result<Self, String> {
        let flag =
            |name: &str, default: i32| integer_option(options, name, default).map(|v| v != 0);
        let source = match kind {
            "cpu" => Source::Cpu {
                processor: integer_option(options, "processor", 0)?.max(0) as usize,
                previous: None,
            },
            "memory" | "physicalmemory" | "swapmemory" => Source::Memory {
                kind: match kind {
                    "physicalmemory" => MemoryKind::Physical,
                    "swapmemory" => MemoryKind::Swap,
                    _ => MemoryKind::Combined,
                },
                total: flag("total", 0)?,
            },
            "loop" | "process" | "uptime" | "sysinfo" => {
                Source::Extra(extra::Measure::parse(kind, options)?)
            }
            "wifistatus" => Source::Wifi(wifi::Wifi::parse(options)?),
            "nowplaying" => Source::Player(player::NowPlaying::parse(options)?),
            "freediskspace" => {
                let drive = option(options, "drive", r"C:\");
                if drive.trim().is_empty() {
                    return Err("FreeDiskSpace requires a drive path".into());
                }
                let mut path: Vec<u16> =
                    drive.trim_end_matches(['\\', '/']).encode_utf16().collect();
                path.extend([b'\\' as u16, 0]);
                Source::Disk {
                    path,
                    total: flag("total", 0)?,
                    quota: flag("diskquota", 1)?,
                    ignore_removable: flag("ignoreremovable", 1)?,
                    label: flag("label", 0)?,
                    drive_type: flag("type", 0)?,
                }
            }
            "registry" => Source::Registry(super::registry::Registry::parse(options)?),
            "netin" | "netout" | "nettotal" => {
                let cumulative = flag("cumulative", 0)?;
                let bits = flag("usebits", 0)?;
                let speed_key = format!("{kind}speed");
                let bits_per_second = parse_number(option(
                    options,
                    "maxvalue",
                    option(options, &speed_key, "0"),
                ))?;
                Source::Network(Network {
                    cumulative,
                    direction: match kind {
                        "netin" => Direction::In,
                        "netout" => Direction::Out,
                        _ => Direction::Both,
                    },
                    interface: option(options, "interface", "Best").to_owned(),
                    bits,
                    max: (bits_per_second > 0.0)
                        .then_some(bits_per_second / if bits { 1.0 } else { 8.0 }),
                    observed_max: 1.0,
                    previous: None,
                })
            }
            "recyclemanager" => {
                let mode = option(options, "recycletype", "Count");
                if !mode.eq_ignore_ascii_case("size") && !mode.eq_ignore_ascii_case("count") {
                    return Err(format!("invalid RecycleType={mode}"));
                }
                Source::Recycle {
                    size: mode.eq_ignore_ascii_case("size"),
                }
            }
            _ => return Err(format!("unsupported Measure={kind}")),
        };
        Ok(Self {
            value: 0.0,
            text: None,
            source,
        })
    }

    pub fn command(&mut self, command: &str) {
        match &mut self.source {
            Source::Extra(m) => m.command(command),
            Source::Player(p) => p.command(command),
            _ => {}
        }
    }

    pub fn limits(&self) -> Option<(f64, f64)> {
        if let Source::Extra(extra::Measure::Loop(state)) = &self.source {
            return Some(state.bounds());
        }
        None
    }

    pub fn is_recycle_bin(&self) -> bool {
        matches!(self.source, Source::Recycle { .. })
    }

    pub fn sample(&mut self) -> Option<f64> {
        let (value, max) = match &mut self.source {
            Source::Extra(extra) => {
                let (v, t, max) = extra.sample();
                self.text = t;
                (v, max)
            }
            Source::Wifi(wifi) => {
                let (v, t, max) = wifi.sample();
                self.text = t;
                (v, max)
            }
            Source::Player(player) => {
                let (v, t, max) = player.sample();
                self.text = t;
                (v, max)
            }
            Source::Cpu {
                processor,
                previous,
            } => {
                let (idle, total) = if *processor == 0 {
                    cpu_times()?
                } else {
                    extra::core_times(*processor)?
                };
                let usage = previous
                    .replace((idle, total))
                    .and_then(|(old_idle, old_total)| {
                        let elapsed = total.checked_sub(old_total)?;
                        (elapsed != 0).then(|| {
                            100.0 * elapsed.saturating_sub(idle.saturating_sub(old_idle)) as f64
                                / elapsed as f64
                        })
                    })
                    .unwrap_or(self.value);
                (usage, Some(100.0))
            }
            Source::Memory { kind, total } => {
                let mut info: MEMORYSTATUSEX = unsafe { zeroed() };
                info.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
                if unsafe { GlobalMemoryStatusEx(&mut info) } == 0 {
                    return None;
                }
                let (capacity, available) = match kind {
                    MemoryKind::Physical => (info.ullTotalPhys, info.ullAvailPhys),
                    MemoryKind::Swap => (info.ullTotalPageFile, info.ullAvailPageFile),
                    MemoryKind::Combined => (
                        info.ullTotalPageFile.saturating_add(info.ullTotalPhys),
                        info.ullAvailPageFile.saturating_add(info.ullAvailPhys),
                    ),
                };
                (
                    (if *total {
                        capacity
                    } else {
                        capacity.saturating_sub(available)
                    }) as f64,
                    Some(capacity as f64),
                )
            }
            Source::Disk {
                path,
                total,
                quota,
                ignore_removable,
                label,
                drive_type: report_type,
            } => {
                let (mut available, mut capacity, mut free) = (0, 0, 0);
                let drive_type = unsafe { GetDriveTypeW(path.as_ptr()) };
                if *report_type {
                    let (value, name) = match drive_type {
                        0 | 1 => (1.0, "Removed"),
                        2 => (3.0, "Removable"),
                        3 => (4.0, "Fixed"),
                        4 => (5.0, "Network"),
                        5 => (6.0, "CDRom"),
                        6 => (7.0, "Ram"),
                        _ => (0.0, "Error"),
                    };
                    self.text = Some(name.into());
                    self.value = value;
                    return Some(7.0);
                }
                if *label {
                    let mut label = [0u16; 261];
                    if drive_type != 1 && !(*ignore_removable && drive_type == 2) {
                        unsafe {
                            GetVolumeInformationW(
                                path.as_ptr(),
                                label.as_mut_ptr(),
                                label.len() as u32,
                                null_mut(),
                                null_mut(),
                                null_mut(),
                                null_mut(),
                                0,
                            )
                        };
                    }
                    self.text = Some(String::from_utf16_lossy(
                        label.split(|&c| c == 0).next().unwrap_or_default(),
                    ));
                }
                if !matches!(drive_type, 1 | 5)
                    && !(*ignore_removable && drive_type == 2)
                    && unsafe {
                        GetDiskFreeSpaceExW(path.as_ptr(), &mut available, &mut capacity, &mut free)
                    } == 0
                {
                    self.value = 0.0;
                    return Some(0.0);
                }
                let bytes = if *total {
                    capacity
                } else if *quota {
                    available
                } else {
                    free
                };
                (bytes as f64, Some(capacity as f64))
            }
            Source::Network(network) => network.sample()?,
            Source::Registry(registry) => {
                let (value, text) = registry.read().unwrap_or_default();
                self.text = text.filter(|s| !s.is_empty());
                (value, None)
            }
            Source::Recycle { size } => {
                let (count, bytes) = recycle_totals();
                ((if *size { bytes } else { count }) as f64, None)
            }
        };
        self.value = value;
        max
    }
}

fn cpu_times() -> Option<(u64, u64)> {
    unsafe {
        let (mut idle, mut kernel, mut user) = (zeroed(), zeroed(), zeroed());
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
            return None;
        }
        let ticks =
            |time: FILETIME| ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
        Some((ticks(idle), ticks(kernel) + ticks(user)))
    }
}

enum Direction {
    In,
    Out,
    Both,
}

struct Network {
    cumulative: bool,
    direction: Direction,
    interface: String,
    bits: bool,
    max: Option<f64>,
    observed_max: f64,
    previous: Option<(u64, u64)>,
}

impl Network {
    fn sample(&mut self) -> Option<(f64, Option<f64>)> {
        let mut selected = self.interface.parse::<u32>().ok();
        if self.interface.eq_ignore_ascii_case("best") {
            let mut index = 0;
            unsafe { GetBestInterface(0, &mut index) };
            selected = Some(index);
        }
        let mut table = null_mut();
        if unsafe { GetIfTable2(&mut table) } != 0 || table.is_null() {
            return None;
        }
        let mut octets = 0u64;
        let mut identity = 0u64;
        // The ABI declares a one-element flexible array; NumEntries is its actual length.
        let rows = unsafe {
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        let mut cumulative = 0u64;
        let mut selected_luids = Vec::new();
        for row in rows {
            let matches = match selected {
                Some(0) => {
                    row.Type != IF_TYPE_SOFTWARE_LOOPBACK
                        && row.InterfaceAndOperStatusFlags._bitfield & 2 == 0
                }
                Some(index) => row.InterfaceIndex == index,
                None => [&row.Alias, &row.Description].iter().any(|name| {
                    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                    String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case(&self.interface)
                }),
            };
            if matches {
                let luid = unsafe { row.InterfaceLuid.Value };
                identity ^= luid;
                if self.cumulative {
                    selected_luids.push(luid);
                }
                let value = match self.direction {
                    Direction::In => row.InOctets,
                    Direction::Out => row.OutOctets,
                    Direction::Both => row.InOctets.saturating_add(row.OutOctets),
                };
                octets = octets.saturating_add(value);
            }
        }
        if self.cumulative {
            cumulative = stats::update(rows, &selected_luids, &self.direction);
        }
        unsafe { FreeMibTable(table.cast()) };
        let previous = self.previous.replace((identity, octets));
        let delta = previous
            .filter(|(old_id, _)| *old_id == identity)
            .map_or(0, |(_, old_octets)| octets.saturating_sub(old_octets));
        let value = (if self.cumulative { cumulative } else { delta }) as f64
            * if self.bits { 8.0 } else { 1.0 };
        self.observed_max = self.observed_max.max(value);
        Some((value, Some(self.max.unwrap_or(self.observed_max))))
    }
}

#[derive(Default)]
struct RecycleCache {
    totals: (i64, i64),
    last: Option<Instant>,
    pending: Option<JoinHandle<Option<(i64, i64)>>>,
}

fn recycle_totals() -> (i64, i64) {
    thread_local! { static CACHE: RefCell<RecycleCache> = RefCell::default(); }
    CACHE.with_borrow_mut(|cache| {
        if cache.pending.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(job) = cache.pending.take()
            && let Ok(Some(totals)) = job.join()
        {
            cache.totals = totals;
        }
        if cache.pending.is_none()
            && cache
                .last
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            cache.last = Some(Instant::now());
            cache.pending = thread::Builder::new()
                .name("Recycle bin query".into())
                .spawn(|| {
                    let mut info = SHQUERYRBINFO {
                        cbSize: size_of::<SHQUERYRBINFO>() as u32,
                        i64Size: 0,
                        i64NumItems: 0,
                    };
                    let hr = unsafe { SHQueryRecycleBinW(null(), &mut info) };
                    (hr >= 0).then_some((info.i64NumItems, info.i64Size))
                })
                .ok();
        }
        cache.totals
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_real_numeric_and_text_registry_values_and_volume_metadata() {
        let mut options = Options::from([
            ("reghkey".into(), "HKEY_LOCAL_MACHINE".into()),
            (
                "regkey".into(),
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion".into(),
            ),
            ("regvalue".into(), "ProductName".into()),
        ]);
        let mut name = NativeMeasure::parse("registry", &options).unwrap();
        name.sample();
        assert!(name.text.as_deref().is_some_and(|v| v.contains("Windows")));
        options.insert("regvalue".into(), "CurrentMajorVersionNumber".into());
        let mut version = NativeMeasure::parse("registry", &options).unwrap();
        version.sample();
        assert!(version.value >= 10.0 && version.text.is_none());
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let mut opts = Options::from([("type".into(), "1".into()), ("drive".into(), drive)]);
        let mut kind = NativeMeasure::parse("freediskspace", &opts).unwrap();
        kind.sample();
        assert_eq!((kind.value, kind.text.as_deref()), (4.0, Some("Fixed")));
        opts.remove("type");
        opts.insert("label".into(), "1".into());
        let mut label = NativeMeasure::parse("freediskspace", &opts).unwrap();
        let max = label.sample().unwrap();
        assert!(label.text.is_some() && max > 0.0 && label.value <= max);
    }

    #[test]
    fn reads_windows_memory_disk_and_cpu_counters() {
        for kind in ["physicalmemory", "swapmemory", "freediskspace"] {
            let mut options = Options::new();
            if let Ok(drive) = std::env::var("SystemDrive") {
                options.insert("drive".into(), drive);
            }
            let mut used_or_free = NativeMeasure::parse(kind, &options).unwrap();
            let capacity = used_or_free.sample().unwrap();
            assert!(
                capacity > 0.0 && (0.0..=capacity).contains(&used_or_free.value),
                "{kind}"
            );
            options.insert("total".into(), "1".into());
            let mut total = NativeMeasure::parse(kind, &options).unwrap();
            assert_eq!(total.sample(), Some(total.value));
            assert!(total.value > 0.0, "{kind}");
        }
        let mut cpu = NativeMeasure::parse("cpu", &Options::new()).unwrap();
        assert_eq!(cpu.sample(), Some(100.0));
        std::thread::sleep(Duration::from_millis(40));
        cpu.sample();
        assert!((0.0..=100.0).contains(&cpu.value));
    }
}
