use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::{Controls::*, WindowsAndMessaging::*};

pub struct Tooltip {
    window: HWND,
    info: TTTOOLINFOW,
    text: Vec<u16>,
}

impl Tooltip {
    pub fn new(owner: HWND) -> Option<Self> {
        // SAFETY: The common control and its owner live on the same thread.
        unsafe {
            let controls = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            };
            if InitCommonControlsEx(&controls) == 0 {
                return None;
            }
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
                0,
                0,
                0,
                0,
                owner,
                null_mut(),
                null_mut(),
                null(),
            );
            if window.is_null() {
                return None;
            }
            let mut text = vec![0u16];
            let mut info = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_TRACK | TTF_ABSOLUTE,
                hwnd: owner,
                uId: 1,
                lpszText: text.as_mut_ptr(),
                ..std::mem::zeroed()
            };
            if SendMessageW(
                window,
                TTM_ADDTOOLW,
                0,
                (&mut info as *mut TTTOOLINFOW) as isize,
            ) == 0
            {
                DestroyWindow(window);
                return None;
            }
            SendMessageW(window, TTM_SETMAXTIPWIDTH, 0, 360);
            Some(Self { window, info, text })
        }
    }

    pub fn show(&mut self, x: i32, y: i32, title: &str, text: &str) {
        self.hide();
        self.text = text.encode_utf16().chain([0]).collect();
        self.info.lpszText = self.text.as_mut_ptr();
        let title: Vec<_> = title.encode_utf16().chain([0]).collect();
        let point = (u32::from(x as u16) | (u32::from(y as u16) << 16)) as isize;
        // SAFETY: The control retains its text storage in self and copies the title.
        unsafe {
            SendMessageW(self.window, TTM_SETTITLEW, 0, title.as_ptr() as isize);
            SendMessageW(
                self.window,
                TTM_UPDATETIPTEXTW,
                0,
                (&mut self.info as *mut TTTOOLINFOW) as isize,
            );
            SendMessageW(self.window, TTM_TRACKPOSITION, 0, point);
            SendMessageW(
                self.window,
                TTM_TRACKACTIVATE,
                1,
                (&mut self.info as *mut TTTOOLINFOW) as isize,
            );
        }
    }

    pub fn hide(&mut self) {
        // SAFETY: The identified tool belongs to this control.
        unsafe {
            SendMessageW(
                self.window,
                TTM_TRACKACTIVATE,
                0,
                (&mut self.info as *mut TTTOOLINFOW) as isize,
            )
        };
    }
}

impl Drop for Tooltip {
    fn drop(&mut self) {
        // SAFETY: The control is owned by the window thread.
        unsafe { DestroyWindow(self.window) };
    }
}
