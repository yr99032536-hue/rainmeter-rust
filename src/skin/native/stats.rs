use super::Direction;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    NetworkManagement::IpHelper::MIB_IF_ROW2,
    System::{SystemInformation::GetSystemTime, WindowsProgramming::WritePrivateProfileSectionW},
};
use windows_sys::core::w;

#[derive(Default)]
struct Entry {
    luid: Option<u64>,
    total: [u64; 2],
    last: Option<[u64; 2]>,
}
#[derive(Default)]
struct Counters {
    path: Option<PathBuf>,
    loaded: bool,
    dirty: bool,
    last_write: Option<Instant>,
    since: String,
    entries: Vec<Entry>,
}
thread_local! { static STATE:RefCell<Counters>=RefCell::new(Counters::default()); }

pub(crate) struct Session;
pub(crate) fn network_stats_profile(profile: Option<&Path>) -> Session {
    STATE.with_borrow_mut(|state| {
        state.flush();
        *state = Counters {
            path: profile
                .and_then(|p| std::path::absolute(p).ok())
                .map(|p| p.with_extension("stats")),
            ..Default::default()
        };
    });
    Session
}
impl Drop for Session {
    fn drop(&mut self) {
        STATE.with_borrow_mut(Counters::flush);
    }
}
pub(crate) fn reset_network_stats() {
    STATE.with_borrow_mut(|s| {
        s.load();
        s.since = now();
        s.dirty = true;
        for e in &mut s.entries {
            e.total = [0; 2];
        }
        s.flush();
    });
}
pub(super) fn update(rows: &[MIB_IF_ROW2], selected: &[u64], direction: &Direction) -> u64 {
    STATE.with_borrow_mut(|s| {
        s.load();
        let mut total = 0u64;
        for (ordinal, r) in rows.iter().enumerate() {
            let luid = unsafe { r.InterfaceLuid.Value };
            let bytes = [r.InOctets, r.OutOctets];
            let observed = s.observe(ordinal, luid, bytes);
            if selected.contains(&luid) {
                total = total.saturating_add(match direction {
                    Direction::In => observed[0],
                    Direction::Out => observed[1],
                    Direction::Both => observed[0].saturating_add(observed[1]),
                });
            }
        }
        if s.last_write
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(120))
        {
            s.flush();
        }
        total
    })
}
fn now() -> String {
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { GetSystemTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

impl Counters {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.last_write = Some(Instant::now());
        self.since = now();
        let Some(path) = &self.path else { return };
        let fallback = path.with_extension("ini");
        let file = std::fs::read(path).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                std::fs::read(fallback)
            } else {
                Err(e)
            }
        });
        let Some(text) = file
            .ok()
            .and_then(|b| crate::skin::ini::decode_file(&b).ok())
        else {
            return;
        };
        let mut stats = HashMap::new();
        let mut inside = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                inside = line.eq_ignore_ascii_case("[statistics]");
            } else if inside && let Some((k, v)) = line.split_once('=') {
                stats.insert(k.trim().to_ascii_lowercase(), v.trim());
            }
        }
        if let Some(since) = stats.get("since") {
            self.since = since.to_string();
        }
        let get = |k: &str| stats.get(k).and_then(|s| s.parse::<u64>().ok());
        let count = get("count")
            .or_else(|| get("netstatscount"))
            .unwrap_or(0)
            .min(65536);
        for i in 1..=count {
            let counter = |dir: &str| {
                get(&format!("{dir}{i}")).unwrap_or_else(|| {
                    (get(&format!("netstats{dir}high{i}")).unwrap_or(0) << 32)
                        | get(&format!("netstats{dir}low{i}")).unwrap_or(0)
                })
            };
            self.entries.push(Entry {
                luid: get(&format!("luid{i}")),
                total: [counter("in"), counter("out")],
                last: None,
            });
        }
    }
    fn observe(&mut self, ordinal: usize, luid: u64, values: [u64; 2]) -> [u64; 2] {
        let index = if let Some(i) = self.entries.iter().position(|e| e.luid == Some(luid)) {
            i
        } else if self.entries.get(ordinal).is_some_and(|e| e.luid.is_none()) {
            self.entries[ordinal].luid = Some(luid);
            ordinal
        } else {
            self.entries.push(Entry {
                luid: Some(luid),
                ..Default::default()
            });
            self.entries.len() - 1
        };
        let entry = &mut self.entries[index];
        if let Some(last) = entry.last.replace(values) {
            for i in 0..2 {
                let delta = values[i].saturating_sub(last[i]);
                entry.total[i] = entry.total[i].saturating_add(delta);
                self.dirty |= delta != 0;
            }
        }
        entry.total
    }
    fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(path) = &self.path else { return };
        let mut contents = format!("Since={}\0Count={}\0", self.since, self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            let n = i + 1;
            if let Some(id) = e.luid {
                contents.push_str(&format!("Luid{n}={id}\0"));
            }
            for (name, value) in [("In", e.total[0]), ("Out", e.total[1])] {
                if value != 0 {
                    contents.push_str(&format!("{name}{n}={value}\0"));
                }
            }
        }
        let contents: Vec<u16> = contents.encode_utf16().chain(Some(0)).collect();
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe {
            WritePrivateProfileSectionW(w!("Statistics"), contents.as_ptr(), path.as_ptr())
        } != 0
        {
            self.dirty = false;
        }
        self.last_write = Some(Instant::now());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persists_totals_across_restart_without_double_counting_the_first_sample() {
        let p = std::env::temp_dir().join(format!(
            "rainmeter-network-test-{}.stats",
            std::process::id()
        ));
        let mut first = Counters {
            path: Some(p.clone()),
            ..Default::default()
        };
        first.load();
        first.observe(0, 5, [100, 900]);
        assert_eq!(first.observe(0, 5, [140, 975]), [40, 75]);
        first.flush();
        let mut restart = Counters {
            path: Some(p.clone()),
            ..Default::default()
        };
        restart.load();
        assert_eq!(restart.observe(0, 5, [160, 995]), [40, 75]);
        assert_eq!(restart.observe(0, 5, [180, 1000]), [60, 80]);
        std::fs::remove_file(p).unwrap();
    }
}
