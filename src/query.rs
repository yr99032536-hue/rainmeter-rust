//! Win32 queries exposed to external utilities by the original RainmeterTrayClass.
use crate::desktop::{read_ini, wide};
use std::{
    path::{Component, Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{
            BOOL, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
        },
        Globalization::{CSTR_EQUAL, CompareStringOrdinal},
        System::{
            DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW,
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

const QUERY: u32 = WM_APP + 1000;
const REPLY: u32 = WM_APP + 1001;
const CLASS: *const u16 = w!("RainmeterTrayClass");

struct Paths {
    skins: PathBuf,
    profile: PathBuf,
    program: PathBuf,
}

pub(crate) struct QueryWindow {
    window: HWND,
    // The window procedure borrows this allocation until DestroyWindow returns.
    _paths: Box<Paths>,
}

impl QueryWindow {
    pub(crate) fn new(profile: &Path, skins: &Path) -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut paths = Box::new(Paths {
            skins: skins.to_owned(),
            profile: std::path::absolute(profile).map_err(|e| e.to_string())?,
            program: exe.parent().ok_or("Program directory missing")?.to_owned(),
        });
        let title = wide(&paths.profile);
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(query_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                ..std::mem::zeroed()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                (&mut *paths as *mut Paths).cast(),
            );
            if window.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(Self {
                window,
                _paths: paths,
            })
        }
    }
}

impl Drop for QueryWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.window);
        }
    }
}

fn directory(path: &Path) -> Vec<u16> {
    let mut text = wide(path);
    if !text[..text.len() - 1].ends_with(&[b'\\' as u16]) {
        text.pop();
        text.extend([b'\\' as u16, 0]);
    }
    text
}

impl Paths {
    fn setting(&self, key: &str) -> String {
        read_ini(&self.profile, "Rainmeter", key).unwrap_or_default()
    }

    fn text(&self, id: usize) -> Option<Vec<u16>> {
        Some(match id {
            4101 => directory(&self.skins),
            4102 => directory(self.profile.parent()?),
            4103 => directory(&self.program.join("Plugins")),
            4104 => directory(&self.program),
            4105 => wide(crate::desktop::log_path().unwrap_or_default()),
            4106 => {
                let editor = self.setting("ConfigEditor");
                wide(if editor.is_empty() {
                    "notepad.exe"
                } else {
                    &editor
                })
            }
            _ => return None,
        })
    }
}

unsafe extern "system" fn query_proc(
    window: HWND,
    message: u32,
    id: WPARAM,
    param: LPARAM,
) -> LRESULT {
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(param as *const CREATESTRUCTW);
            SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        } else if message == WM_NCDESTROY {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        }
        let paths = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Paths;
        if !paths.is_null() {
            let paths = &*paths;
            match message {
                QUERY => {
                    let recipient = param as HWND;
                    if IsWindow(recipient) == 0 {
                        return 1;
                    }
                    if id == 4116 {
                        let debug = paths
                            .setting("Debug")
                            .trim()
                            .parse::<i32>()
                            .unwrap_or_default()
                            != 0;
                        reply(recipient, REPLY, window, debug as LPARAM);
                    } else if let Some(mut data) = paths.text(id) {
                        let packet = COPYDATASTRUCT {
                            dwData: id,
                            cbData: (data.len() * 2) as u32,
                            lpData: data.as_mut_ptr().cast(),
                        };
                        reply(
                            recipient,
                            WM_COPYDATA,
                            window,
                            &packet as *const _ as LPARAM,
                        );
                    } else {
                        return 1;
                    }
                    return 0;
                }
                WM_COPYDATA if param != 0 => {
                    let packet = &*(param as *const COPYDATASTRUCT);
                    if packet.dwData != 5101 {
                        return 1;
                    }
                    return config_window(&paths.skins, packet) as LRESULT;
                }
                _ => {}
            }
        }
        DefWindowProcW(window, message, id, param)
    }
}

unsafe fn reply(recipient: HWND, message: u32, source: HWND, param: LPARAM) {
    unsafe {
        SendMessageTimeoutW(
            recipient,
            message,
            source as WPARAM,
            param,
            SMTO_ABORTIFHUNG,
            2000,
            null_mut(),
        );
    }
}

struct WindowSearch {
    folder: Vec<u16>,
    found: HWND,
}

unsafe fn config_window(root: &Path, data: &COPYDATASTRUCT) -> HWND {
    let bytes = data.cbData as usize;
    if data.lpData.is_null() || !(2..=131072).contains(&bytes) || !bytes.is_multiple_of(2) {
        return null_mut();
    }
    let raw = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u16>(), bytes / 2) };
    let Some(raw) = raw.strip_suffix(&[0]) else {
        return null_mut();
    };
    if raw.contains(&0) {
        return null_mut();
    }
    let Ok(config) = String::from_utf16(raw) else {
        return null_mut();
    };
    let config = Path::new(config.trim_matches(['\\', '/']));
    if config.as_os_str().is_empty()
        || !config
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return null_mut();
    }
    let mut search = WindowSearch {
        folder: wide(root.join(config)),
        found: null_mut(),
    };
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(find_widget),
            &mut search as *mut _ as LPARAM,
        );
    }
    search.found
}

unsafe extern "system" fn find_widget(window: HWND, param: LPARAM) -> BOOL {
    unsafe {
        let mut class = [0u16; 64];
        let count = GetClassNameW(window, class.as_mut_ptr(), class.len() as i32);
        if count <= 0
            || !class[..count as usize]
                .iter()
                .copied()
                .eq("RainmeterRustWidget".encode_utf16())
        {
            return 1;
        }
        let length = GetWindowTextLengthW(window);
        if length <= 0 {
            return 1;
        }
        let mut title = vec![0u16; length as usize + 1];
        let count = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
        let Some(end) = title[..count as usize]
            .iter()
            .rposition(|c| *c == b'\\' as u16 || *c == b'/' as u16)
        else {
            return 1;
        };
        let search = &mut *(param as *mut WindowSearch);
        if CompareStringOrdinal(
            title.as_ptr(),
            end as i32,
            search.folder.as_ptr(),
            (search.folder.len() - 1) as i32,
            1,
        ) == CSTR_EQUAL
        {
            search.found = window;
            return 0;
        }
        1
    }
}
