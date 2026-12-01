use super::{Options, option, parse_number};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::{Dwm::*, Gdi::*},
};

pub struct Blur {
    pub enabled: bool,
    region: HRGN,
}

impl Blur {
    pub(super) fn new(options: &Options) -> Self {
        let enabled = option(options, "blur", "0") != "0";
        let mut blur = Self {
            enabled,
            region: std::ptr::null_mut(),
        };
        if enabled {
            for n in 1.. {
                let key = if n == 1 {
                    "blurregion".into()
                } else {
                    format!("blurregion{n}")
                };
                let Some(raw) = options.get(&key) else {
                    break;
                };
                blur.modify(raw, true);
            }
        }
        blur
    }

    pub fn apply(&self, window: HWND) {
        if window.is_null() {
            return;
        }
        let mut settings = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE,
            fEnable: self.enabled.into(),
            hRgnBlur: self.region,
            fTransitionOnMaximized: 0,
        };
        if self.enabled {
            settings.dwFlags |= DWM_BB_BLURREGION;
        }
        unsafe {
            DwmEnableBlurBehindWindow(window, &settings);
        }
    }

    pub(super) fn set(&mut self, window: HWND, enabled: bool) {
        self.enabled = enabled;
        self.apply(window);
    }

    pub(super) fn modify(&mut self, value: &str, add: bool) {
        let Ok(fields) = value
            .split(',')
            .map(|s| parse_number(s.trim()).map(|n| n as i32))
            .collect::<Result<Vec<_>, _>>()
        else {
            return;
        };
        unsafe {
            let part = match fields.as_slice() {
                [1, x, y, w, h] => CreateRectRgn(*x, *y, *w, *h),
                [2, x, y, w, h, r] => CreateRoundRectRgn(*x, *y, *w, *h, *r, *r),
                [3, x, y, w, h] => CreateEllipticRgn(*x, *y, *w, *h),
                _ => return,
            };
            if part.is_null() {
                return;
            }
            if self.region.is_null() {
                self.region = CreateRectRgn(0, 0, 0, 0);
            }
            if !self.region.is_null() {
                CombineRgn(
                    self.region,
                    self.region,
                    part,
                    if add { RGN_OR } else { RGN_DIFF },
                );
            }
            DeleteObject(part);
        }
    }
}

impl Drop for Blur {
    fn drop(&mut self) {
        if !self.region.is_null() {
            unsafe {
                DeleteObject(self.region);
            }
        }
    }
}
