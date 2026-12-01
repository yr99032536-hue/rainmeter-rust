use crate::{
    media_session::{MediaSession, PlaybackState},
    skin::{Options, integer_option, option},
};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    rc::{Rc, Weak},
};
use windows_sys::{
    Win32::{Foundation::*, System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*},
    core::w,
};

pub(super) struct NowPlaying {
    name: String,
    field: String,
    leading_zero: bool,
    cad: Option<Rc<Cad>>,
    session: Option<MediaSession>,
}
impl NowPlaying {
    pub(super) fn parse(o: &Options) -> Result<Self, String> {
        let name = option(o, "playername", "").to_ascii_lowercase();
        let field = option(o, "playertype", "").to_ascii_lowercase();
        if !matches!(
            field.as_str(),
            "state"
                | "status"
                | "progress"
                | "duration"
                | "position"
                | "title"
                | "artist"
                | "album"
                | "cover"
                | "volume"
                | "repeat"
                | "shuffle"
                | "rating"
                | "year"
                | "number"
                | "genre"
                | "file"
                | "lyrics"
        ) {
            return Err(format!("unsupported PlayerType={field}"));
        }
        Ok(Self {
            name,
            field,
            leading_zero: integer_option(o, "disableleadingzero", 0)? == 0,
            cad: None,
            session: None,
        })
    }
    fn using_cad(&self) -> bool {
        matches!(self.name.as_str(), "cad" | "foobar2000")
    }
    pub(super) fn sample(&mut self) -> (f64, Option<String>, Option<f64>) {
        let max = match self.field.as_str() {
            "volume" | "progress" => Some(100.0),
            "rating" => Some(5.0),
            _ => None,
        };
        let (v, t) = if self.using_cad() {
            let cad = self.cad.get_or_insert_with(Cad::shared);
            cad.sample(&self.field)
        } else {
            let snap = self
                .session
                .get_or_insert_with(MediaSession::new)
                .snapshot();
            let player = snap.player.to_ascii_lowercase();
            let matches = if self.name == "wmp" {
                player.contains("zunemusic")
                    || player.contains("wmplayer")
                    || player.contains("mediaplayer")
            } else {
                !self.name.is_empty() && player.contains(&self.name)
            };
            if !matches {
                (0.0, None)
            } else {
                match self.field.as_str() {
                    "state" => (
                        match snap.state {
                            PlaybackState::Stopped => 0.0,
                            PlaybackState::Playing => 1.0,
                            PlaybackState::Paused => 2.0,
                        },
                        None,
                    ),
                    "status" => (f64::from(snap.active), None),
                    "duration" => (snap.duration_seconds, None),
                    "position" => (snap.position_seconds, None),
                    "progress" => (
                        if snap.duration_seconds > 0.0 {
                            100.0 * snap.position_seconds / snap.duration_seconds
                        } else {
                            0.0
                        },
                        None,
                    ),
                    "title" => (0.0, Some(snap.title.clone())),
                    "artist" => (0.0, Some(snap.artist.clone())),
                    "album" => (0.0, Some(snap.album.clone())),
                    "cover" => (
                        0.0,
                        snap.cover
                            .as_ref()
                            .map(|s| s.to_string_lossy().into_owned()),
                    ),
                    _ => (0.0, None),
                }
            }
        };
        let text = match self.field.as_str() {
            "duration" | "position" => {
                let t = v.max(0.0) as u64;
                let h = t / 3600;
                let m = (t / 60) % 60;
                let s = t % 60;
                Some(if h > 0 {
                    if self.leading_zero {
                        format!("{h:02}:{m:02}:{s:02}")
                    } else {
                        format!("{h}:{m:02}:{s:02}")
                    }
                } else if self.leading_zero {
                    format!("{m:02}:{s:02}")
                } else {
                    format!("{m}:{s:02}")
                })
            }
            "title" | "artist" | "album" | "genre" | "file" | "lyrics" | "cover" => {
                Some(t.unwrap_or_default())
            }
            _ => t,
        };
        (v, text, max)
    }
    pub(super) fn command(&mut self, command: &str) {
        if self.using_cad() {
            let cad = self.cad.get_or_insert_with(Cad::shared);
            let mut parts = command.split_whitespace();
            let c = parts.next().unwrap_or_default().to_ascii_lowercase();
            let mut value = parts
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let code = match c.as_str() {
                "play" => 100,
                "playpause" => 101,
                "pause" => 102,
                "stop" => 103,
                "next" => 104,
                "previous" => 105,
                "setvolume" => 108,
                "setposition" => {
                    value *= cad.query(113) as f64 / 100.;
                    114
                }
                "setrepeat" => 128,
                "setshuffle" => 141,
                "setrating" => {
                    value *= 2.;
                    639
                }
                "closeplayer" => 131,
                _ => return,
            };
            if let Some(h) = cad.player() {
                unsafe { PostMessageW(h, WM_USER, value as usize, code) };
            }
        } else if let Some(m) = &self.session
            && m.snapshot()
                .player
                .to_ascii_lowercase()
                .contains(&self.name)
        {
            m.execute(command)
        }
    }
}

#[repr(C)]
struct CopyData {
    kind: usize,
    bytes: u32,
    data: *const u16,
}
struct Cad {
    hwnd: Cell<HWND>,
    remote: Cell<HWND>,
    track: RefCell<Vec<String>>,
    lyrics: RefCell<String>,
}
thread_local! {static CAD:RefCell<Weak<Cad>>=const{RefCell::new(Weak::new())};}
impl Cad {
    fn shared() -> Rc<Self> {
        CAD.with_borrow_mut(|old| {
            if let Some(c) = old.upgrade() {
                return c;
            }
            let c = Rc::new(Self {
                hwnd: Cell::new(null_mut()),
                remote: Cell::new(null_mut()),
                track: RefCell::new(Vec::new()),
                lyrics: RefCell::new(String::new()),
            });
            unsafe {
                let instance = GetModuleHandleW(null());
                let mut wc: WNDCLASSW = std::mem::zeroed();
                wc.lpfnWndProc = Some(cad_proc);
                wc.hInstance = instance;
                wc.lpszClassName = w!("NowPlayingCADClass");
                RegisterClassW(&wc);
                let h = CreateWindowExW(
                    0,
                    wc.lpszClassName,
                    w!("CD Art Display 1.x Class"),
                    WS_DISABLED,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                );
                if !h.is_null() {
                    SetWindowLongPtrW(h, GWLP_USERDATA, Rc::as_ptr(&c) as isize);
                    c.hwnd.set(h);
                }
            }
            *old = Rc::downgrade(&c);
            c
        })
    }
    fn player(&self) -> Option<HWND> {
        let old = self.remote.get();
        if !old.is_null() && unsafe { IsWindow(old) } != 0 {
            return Some(old);
        }
        let h = unsafe { FindWindowW(w!("CD Art Display IPC Class"), null()) };
        self.remote.set(h);
        self.track.borrow_mut().clear();
        if h.is_null() {
            return None;
        }
        unsafe {
            PostMessageW(h, WM_USER, self.hwnd.get() as usize, 120);
            PostMessageW(h, WM_USER, 0, 110);
        }
        Some(h)
    }
    fn query(&self, opcode: isize) -> usize {
        let Some(h) = self.player() else { return 0 };
        let mut result = 0;
        unsafe { SendMessageTimeoutW(h, WM_USER, 0, opcode, SMTO_ABORTIFHUNG, 100, &mut result) };
        result
    }
    fn sample(&self, field: &str) -> (f64, Option<String>) {
        if self.player().is_none() {
            return (0.0, None);
        }
        match field {
            "status" => (1.0, None),
            "state" => (self.query(125) as f64, None),
            "volume" => (self.query(109).min(100) as f64, None),
            "position" => (self.query(122) as f64, None),
            "duration" => (self.query(113) as f64, None),
            "repeat" => (self.query(130) as f64, None),
            "shuffle" => (self.query(140) as f64, None),
            "progress" => {
                let d = self.query(113);
                (
                    if d == 0 {
                        0.0
                    } else {
                        100. * self.query(122) as f64 / d as f64
                    },
                    None,
                )
            }
            "lyrics" => (0.0, Some(self.lyrics.borrow().clone())),
            name => {
                let data = self.track.borrow();
                let index = match name {
                    "title" => 0,
                    "artist" => 1,
                    "album" => 2,
                    "genre" => 3,
                    "year" => 4,
                    "number" => 6,
                    "file" => 8,
                    "rating" => 9,
                    "cover" => 10,
                    _ => return (0.0, None),
                };
                let text = data.get(index).cloned().unwrap_or_default();
                if matches!(name, "year" | "number" | "rating") {
                    let n = text.parse::<u32>().unwrap_or(0);
                    (
                        if name == "rating" { n.div_ceil(2) } else { n } as f64,
                        None,
                    )
                } else {
                    (0.0, Some(text))
                }
            }
        }
    }
}
impl Drop for Cad {
    fn drop(&mut self) {
        let h = self.hwnd.get();
        if !h.is_null() {
            unsafe {
                SetWindowLongPtrW(h, GWLP_USERDATA, 0);
                DestroyWindow(h);
            }
        }
    }
}
unsafe extern "system" fn cad_proc(h: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    let object = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) as *const Cad };
    if let Some(c) = unsafe { object.as_ref() } {
        if msg == WM_USER {
            match lparam {
                123 => {
                    if let Some(player) = c.player() {
                        unsafe { PostMessageW(player, WM_USER, 0, 110) };
                    }
                }
                126 if wparam == 0 => c.track.borrow_mut().clear(),
                129 => {
                    c.remote.set(null_mut());
                    c.track.borrow_mut().clear();
                }
                _ => {}
            }
            return 0;
        }
        if msg == WM_COPYDATA
            && let Some(copy) = unsafe { (lparam as *const CopyData).as_ref() }
            && !copy.data.is_null()
            && copy.bytes % 2 == 0
            && copy.bytes <= 1024 * 1024
        {
            let bytes = unsafe { std::slice::from_raw_parts(copy.data, copy.bytes as usize / 2) };
            let data =
                String::from_utf16_lossy(bytes.split(|&n| n == 0).next().unwrap_or_default());
            match copy.kind {
                701 => *c.track.borrow_mut() = data.split('\t').map(str::to_string).collect(),
                702 | 703 => *c.lyrics.borrow_mut() = data,
                800 => {
                    let mut t = c.track.borrow_mut();
                    t.resize_with(11, String::new);
                    t[10] = data;
                }
                700 => {
                    let mut fields = data.split('\t');
                    if fields.next() == Some("1")
                        && let Some(class) = fields.next().filter(|v| !v.is_empty())
                    {
                        let class: Vec<u16> = class.encode_utf16().chain(Some(0)).collect();
                        let window: Vec<u16> = fields
                            .next()
                            .unwrap_or("")
                            .encode_utf16()
                            .chain(Some(0))
                            .collect();
                        let remote = unsafe {
                            FindWindowW(
                                class.as_ptr(),
                                if window.len() == 1 {
                                    null()
                                } else {
                                    window.as_ptr()
                                },
                            )
                        };
                        if !remote.is_null() {
                            c.remote.set(remote);
                            unsafe {
                                PostMessageW(remote, WM_USER, h as usize, 120);
                                PostMessageW(remote, WM_USER, 0, 110);
                            }
                        }
                    }
                }
                _ => {}
            }
            return 1;
        }
    }
    unsafe { DefWindowProcW(h, msg, wparam, lparam) }
}
