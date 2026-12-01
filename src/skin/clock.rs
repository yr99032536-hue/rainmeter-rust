use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::ptr::{NonNull, null_mut};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

pub(super) fn seconds_since_1601(local: &SYSTEMTIME) -> f64 {
    let mut time = windows_sys::Win32::Foundation::FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // Rainmeter measures local wall time in whole seconds from the FILETIME epoch.
    if unsafe { windows_sys::Win32::System::Time::SystemTimeToFileTime(local, &mut time) } == 0 {
        return 0.0;
    }
    let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    (ticks / 10_000_000) as f64
}

pub(super) fn from_seconds(seconds: f64) -> Option<SYSTEMTIME> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let ticks = (seconds * 10_000_000.) as u64;
    let file = windows_sys::Win32::Foundation::FILETIME {
        dwHighDateTime: (ticks >> 32) as u32,
        dwLowDateTime: ticks as u32,
    };
    let mut time = unsafe { std::mem::zeroed() };
    (unsafe { windows_sys::Win32::System::Time::FileTimeToSystemTime(&file, &mut time) } != 0)
        .then_some(time)
}

pub(super) fn timestamp_formula(
    raw: Option<&String>,
    names: &super::HashMap<String, usize>,
) -> Result<Option<Box<super::formula::Expression>>, String> {
    let Some(raw) = raw else { return Ok(None) };
    if !raw.starts_with('(') && raw.parse::<f64>().is_err() {
        return Ok(None);
    }
    let mut all = names.clone();
    let mut expression = String::new();
    let mut rest = raw.as_str();
    while let Some((prefix, after)) = rest.split_once('[') {
        expression.push_str(prefix);
        let (key, suffix) = after
            .split_once(']')
            .ok_or("unclosed section reference in TimeStamp")?;
        let key = key.to_ascii_lowercase();
        if let Some(name) = key.strip_suffix(":timestamp") {
            let index = names
                .get(name)
                .ok_or_else(|| format!("unknown TimeStamp source {name}"))?;
            let symbol = format!("rrtimestamp{index}");
            all.insert(symbol.clone(), names.len() + index);
            expression.push_str(&symbol);
        } else {
            expression.push('[');
            expression.push_str(&key);
            expression.push(']');
        }
        rest = suffix;
    }
    expression.push_str(rest);
    super::formula::Expression::parse(&expression, &all).map(|f| Some(Box::new(f)))
}

const LC_TIME: i32 = 5;
const FORMAT_BUFFER_LEN: usize = 4096;

struct Locale(NonNull<c_void>);

impl Drop for Locale {
    fn drop(&mut self) {
        // SAFETY: The pointer comes from _wcreate_locale and is freed exactly once.
        unsafe { _free_locale(self.0.as_ptr()) };
    }
}

pub(super) struct Format {
    pattern: Vec<u16>,
    locale: Option<Locale>,
    pub(super) explicit: bool,
}

impl Format {
    pub(super) fn new(pattern: &str, locale: &str) -> Self {
        let explicit = !pattern.is_empty();
        let pattern = if explicit { pattern } else { "%H:%M:%S" };
        let locale = if locale.eq_ignore_ascii_case("local") {
            ""
        } else if locale.is_empty() {
            "C"
        } else {
            locale
        };
        let name: Vec<u16> = locale.encode_utf16().chain([0]).collect();
        // SAFETY: The locale name is NUL-terminated and the result is owned by Locale.
        let raw = unsafe { _wcreate_locale(LC_TIME, name.as_ptr()) };
        Self {
            pattern: pattern.encode_utf16().chain([0]).collect(),
            locale: NonNull::new(raw).map(Locale),
            explicit,
        }
    }

    pub(super) fn render(&self, time: &SYSTEMTIME) -> Result<String, String> {
        let time = CTime::from(time);
        let locale = self
            .locale
            .as_ref()
            .map_or(null_mut(), |locale| locale.0.as_ptr());
        let mut output = MaybeUninit::<[u16; FORMAT_BUFFER_LEN]>::uninit();
        let buffer = output.as_mut_ptr().cast();
        // SAFETY: Buffers and the C time structure have the UCRT layout. Restore the
        // thread's error state and handler after formatting user-controlled directives.
        unsafe {
            let handler = _set_thread_local_invalid_parameter_handler(Some(ignore_invalid_format));
            let errno = _get_errno_pointer();
            let previous_errno = *errno;
            *errno = 0;
            let written = _wcsftime_l(
                buffer,
                FORMAT_BUFFER_LEN,
                self.pattern.as_ptr(),
                &time,
                locale,
            );
            let error = *errno;
            *errno = previous_errno;
            _set_thread_local_invalid_parameter_handler(handler);
            if written == 0 && error != 0 {
                return Err(format!(
                    "invalid Time format {:?}",
                    String::from_utf16_lossy(&self.pattern[..self.pattern.len() - 1])
                ));
            }
            Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
                buffer, written,
            )))
        }
    }
}

#[repr(C)]
struct CTime {
    second: i32,
    minute: i32,
    hour: i32,
    month_day: i32,
    month: i32,
    year: i32,
    week_day: i32,
    year_day: i32,
    daylight_saving: i32,
}

impl From<&SYSTEMTIME> for CTime {
    fn from(time: &SYSTEMTIME) -> Self {
        const DAYS_BEFORE_MONTH: [i32; 12] =
            [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        let year = i32::from(time.wYear);
        let month = time.wMonth.saturating_sub(1) as usize;
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let year_day =
            DAYS_BEFORE_MONTH.get(month).copied().unwrap_or_default() + i32::from(time.wDay) - 1
                + i32::from(leap && month >= 2);
        Self {
            second: i32::from(time.wSecond),
            minute: i32::from(time.wMinute),
            hour: i32::from(time.wHour),
            month_day: i32::from(time.wDay),
            month: month as i32,
            year: year - 1900,
            week_day: i32::from(time.wDayOfWeek),
            year_day,
            // Rainmeter requests the CRT's standard time-zone label and bias.
            daylight_saving: 0,
        }
    }
}

type InvalidParameterHandler = unsafe extern "C" fn(*const u16, *const u16, *const u16, u32, usize);

unsafe extern "C" fn ignore_invalid_format(
    _: *const u16,
    _: *const u16,
    _: *const u16,
    _: u32,
    _: usize,
) {
}

#[link(name = "ucrtbase", kind = "raw-dylib")]
unsafe extern "C" {
    fn _wcreate_locale(category: i32, name: *const u16) -> *mut c_void;
    fn _free_locale(locale: *mut c_void);
    fn _wcsftime_l(
        buffer: *mut u16,
        count: usize,
        format: *const u16,
        time: *const CTime,
        locale: *mut c_void,
    ) -> usize;
    fn _set_thread_local_invalid_parameter_handler(
        handler: Option<InvalidParameterHandler>,
    ) -> Option<InvalidParameterHandler>;
    #[link_name = "_errno"]
    fn _get_errno_pointer() -> *mut i32;
}

pub(super) fn local() -> SYSTEMTIME {
    // SAFETY: GetLocalTime writes a SYSTEMTIME to the supplied address.
    unsafe {
        let mut time = std::mem::zeroed();
        GetLocalTime(&mut time);
        time
    }
}

#[cfg(test)]
mod tests {
    use super::{Format, SYSTEMTIME};

    const TUESDAY: SYSTEMTIME = SYSTEMTIME {
        wYear: 2026,
        wMonth: 12,
        wDay: 1,
        wDayOfWeek: 2,
        wHour: 14,
        wMinute: 10,
        wSecond: 42,
        wMilliseconds: 0,
    };

    #[test]
    fn renders_date_presets_and_locale_names() {
        let english = Format::new("%A %B %p %#d %W %c", "C");
        assert_eq!(
            english.render(&TUESDAY).unwrap(),
            "Tuesday December PM 1 48 Tue Dec  1 14:10:42 2026"
        );
        let korean = Format::new("%A %B %p", "ko-KR");
        assert_eq!(korean.render(&TUESDAY).unwrap(), "화요일 12월 오후");
    }

    #[test]
    fn renders_the_local_time_zone_and_handles_invalid_formats() {
        let zone = Format::new("%Z|%z", "").render(&TUESDAY).unwrap();
        let (name, offset) = zone.split_once('|').unwrap();
        assert!(!name.is_empty());
        assert!(matches!(offset.as_bytes(), [b'+' | b'-', a, b, c, d]
            if [a, b, c, d].iter().all(|ch| ch.is_ascii_digit())));
        assert!(Format::new("%Q", "").render(&TUESDAY).is_err());
    }
}
