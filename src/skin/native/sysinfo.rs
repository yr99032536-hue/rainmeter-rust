use crate::skin::{Options, integer_option, option};
use std::{
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, FILETIME, LocalFree},
        NetworkManagement::NetManagement::{NetApiBufferFree, NetWkstaGetInfo, WKSTA_INFO_100},
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        Storage::FileSystem::FileTimeToLocalFileTime,
        System::{
            Power::{CallNtPowerInformation, LastSleepTime, LastWakeTime},
            Registry::*,
            SystemInformation::{GetNativeSystemInfo, GetTickCount64, SYSTEM_INFO},
            Threading::{GetCurrentProcess, OpenProcessToken},
            Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION},
            WindowsProgramming::GetComputerNameW,
        },
        UI::{
            Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
mod network;
type Sample = (f64, Option<String>);
fn text(value: String) -> Sample {
    (0.0, (!value.is_empty()).then_some(value))
}
fn wide(v: &[u16]) -> String {
    String::from_utf16_lossy(&v[..v.iter().position(|&c| c == 0).unwrap_or(v.len())])
}
unsafe fn wide_ptr(value: *const u16) -> String {
    if value.is_null() {
        return String::new();
    }
    let len = unsafe { windows_sys::Win32::Globalization::lstrlenW(value) } as usize;
    unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(value, len)) }
}
pub(super) struct Query {
    kind: Kind,
}
enum Kind {
    Constant(Sample),
    Display(String, i32),
    TimeZone(String),
    Idle,
    Logon(Option<i32>),
    Connectivity(i32),
    Adapter(String, String),
    NetworkParameter(String),
}
impl Query {
    pub(super) fn parse(o: &Options) -> Result<Self, String> {
        use windows::Win32::Networking::NetworkListManager::*;
        let kind = option(o, "sysinfotype", "").to_ascii_uppercase();
        let query = match kind.as_str() {
            "COMPUTER_NAME" => {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                unsafe { GetComputerNameW(name.as_mut_ptr(), &mut len) };
                Kind::Constant(text(wide(&name)))
            }
            "USER_SID" => Kind::Constant(text(user_sid().unwrap_or_default())),
            "DOMAIN_WORKGROUP" => Kind::Constant(text(workgroup())),
            "OS_PRODUCT_NAME" => {
                let mut product =
                    crate::gallery_measures::registry_string(w!("ProductName")).unwrap_or_default();
                if product.starts_with("Windows 10")
                    && crate::gallery_measures::windows_version().is_ok_and(|(_, v)| v >= 11.0)
                {
                    product.replace_range(0..10, "Windows 11");
                }
                Kind::Constant(text(product))
            }
            "PAGESIZE" | "OS_BITS" => {
                let mut info: SYSTEM_INFO = unsafe { zeroed() };
                unsafe { GetNativeSystemInfo(&mut info) };
                let value = if kind == "PAGESIZE" {
                    info.dwPageSize
                } else if matches!(
                    unsafe { info.Anonymous.Anonymous.wProcessorArchitecture },
                    6 | 9 | 12
                ) {
                    64
                } else {
                    32
                };
                Kind::Constant((value as f64, None))
            }
            "SCREEN_WIDTH"
            | "SCREEN_HEIGHT"
            | "WORK_AREA_WIDTH"
            | "WORK_AREA_HEIGHT"
            | "WORK_AREA_TOP"
            | "WORK_AREA_LEFT"
            | "VIRTUAL_SCREEN_WIDTH"
            | "VIRTUAL_SCREEN_HEIGHT"
            | "VIRTUAL_SCREEN_TOP"
            | "VIRTUAL_SCREEN_LEFT"
            | "NUM_MONITORS"
            | "WORK_AREA"
            | "SCREEN_SIZE" => Kind::Display(kind, integer_option(o, "sysinfodata", -1)?),
            "IDLE_TIME" => Kind::Idle,
            "USER_LOGON_TIME" => Kind::Logon(None),
            "LAST_SLEEP_TIME" => Kind::Logon(Some(LastSleepTime)),
            "LAST_WAKE_TIME" => Kind::Logon(Some(LastWakeTime)),
            "TIMEZONE_ISDST"
            | "TIMEZONE_BIAS"
            | "TIMEZONE_STANDARD_BIAS"
            | "TIMEZONE_DAYLIGHT_BIAS"
            | "TIMEZONE_STANDARD_NAME"
            | "TIMEZONE_DAYLIGHT_NAME" => Kind::TimeZone(kind),
            "INTERNET_CONNECTIVITY" => Kind::Connectivity(
                NLM_CONNECTIVITY_IPV4_INTERNET.0 | NLM_CONNECTIVITY_IPV6_INTERNET.0,
            ),
            "INTERNET_CONNECTIVITY_V4" => Kind::Connectivity(NLM_CONNECTIVITY_IPV4_INTERNET.0),
            "INTERNET_CONNECTIVITY_V6" => Kind::Connectivity(NLM_CONNECTIVITY_IPV6_INTERNET.0),
            "LAN_CONNECTIVITY" => Kind::Connectivity(-1),
            "LAN_CONNECTIVITY_V4" => Kind::Connectivity(NLM_CONNECTIVITY_IPV4_LOCALNETWORK.0),
            "LAN_CONNECTIVITY_V6" => Kind::Connectivity(NLM_CONNECTIVITY_IPV6_LOCALNETWORK.0),
            "ADAPTER_DESCRIPTION"
            | "ADAPTER_ALIAS"
            | "ADAPTER_GUID"
            | "ADAPTER_TYPE"
            | "ADAPTER_STATE"
            | "ADAPTER_STATUS"
            | "ADAPTER_TRANSMIT_SPEED"
            | "ADAPTER_RECEIVE_SPEED"
            | "MAC_ADDRESS"
            | "NET_MASK"
            | "IP_ADDRESS"
            | "GATEWAY_ADDRESS"
            | "GATEWAY_ADDRESS_V4"
            | "GATEWAY_ADDRESS_V6" => {
                Kind::Adapter(kind, option(o, "sysinfodata", "BEST").to_owned())
            }
            "HOST_NAME" | "DOMAIN_NAME" | "DNS_SERVER" => Kind::NetworkParameter(kind),
            _ => return Err(format!("unsupported SysInfoType={kind}")),
        };
        Ok(Self { kind: query })
    }
    pub(super) fn sample(&self) -> Sample {
        match &self.kind {
            Kind::Constant(value) => value.clone(),
            Kind::Display(kind, index) => match kind.as_str() {
                "WORK_AREA" | "SCREEN_SIZE" => {
                    let (w, h) = if kind == "WORK_AREA" {
                        (SM_CXFULLSCREEN, SM_CYFULLSCREEN)
                    } else {
                        (SM_CXSCREEN, SM_CYSCREEN)
                    };
                    text(format!("{} x {}", unsafe { GetSystemMetrics(w) }, unsafe {
                        GetSystemMetrics(h)
                    }))
                }
                _ => (super::extra::screen_dimension(kind, *index) as f64, None),
            },
            Kind::TimeZone(kind) => {
                let mut zone: TIME_ZONE_INFORMATION = unsafe { zeroed() };
                let id = unsafe { GetTimeZoneInformation(&mut zone) };
                match kind.as_str() {
                    "TIMEZONE_STANDARD_NAME" => text(wide(&zone.StandardName)),
                    "TIMEZONE_DAYLIGHT_NAME" => text(wide(&zone.DaylightName)),
                    "TIMEZONE_ISDST" => (if id <= 2 { id as f64 - 1.0 } else { -1.0 }, None),
                    "TIMEZONE_STANDARD_BIAS" => (zone.StandardBias as f64, None),
                    "TIMEZONE_DAYLIGHT_BIAS" => (zone.DaylightBias as f64, None),
                    _ => (zone.Bias as f64, None),
                }
            }
            Kind::Idle => {
                let mut info = LASTINPUTINFO {
                    cbSize: size_of::<LASTINPUTINFO>() as u32,
                    dwTime: 0,
                };
                let secs = if unsafe { GetLastInputInfo(&mut info) } != 0 {
                    (unsafe { GetTickCount64() } as u32).wrapping_sub(info.dwTime) / 1000
                } else {
                    0
                };
                (secs as f64, None)
            }
            Kind::Logon(class) => {
                static LOGON: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
                let base = *LOGON.get_or_init(logon_filetime);
                let mut offset = 0u64;
                if let Some(class) = class
                    && unsafe {
                        CallNtPowerInformation(
                            *class,
                            null(),
                            0,
                            (&mut offset as *mut u64).cast(),
                            size_of::<u64>() as u32,
                        )
                    } < 0
                {
                    return (0.0, None);
                }
                ((base.saturating_add(offset) as f64) / 10_000_000.0, None)
            }
            Kind::Connectivity(mask) => (
                if network::connectivity() & mask != 0 {
                    1.0
                } else {
                    -1.0
                },
                None,
            ),
            Kind::Adapter(kind, selector) => network::adapter(kind, selector),
            Kind::NetworkParameter(kind) => text(network::parameter(kind).unwrap_or_default()),
        }
    }
}
fn user_sid() -> Option<String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let mut len = 0;
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
    let mut buf = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
    let ok =
        unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) };
    unsafe { CloseHandle(token) };
    if ok == 0 || (len as usize) < size_of::<TOKEN_USER>() {
        return None;
    }
    let mut string = null_mut();
    if unsafe { ConvertSidToStringSidW((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut string) }
        == 0
    {
        return None;
    }
    let result = unsafe { wide_ptr(string) };
    unsafe { LocalFree(string.cast()) };
    Some(result)
}
fn workgroup() -> String {
    let mut work = null_mut();
    if unsafe { NetWkstaGetInfo(null(), 100, &mut work) } != 0 || work.is_null() {
        return String::new();
    }
    let result = unsafe { wide_ptr((*work.cast::<WKSTA_INFO_100>()).wki100_langroup) };
    unsafe { NetApiBufferFree(work.cast()) };
    result
}
fn logon_filetime() -> u64 {
    let mut key = null_mut();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Volatile Environment"),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    } != 0
    {
        return 0;
    }
    let mut stamp: FILETIME = unsafe { zeroed() };
    let mut local: FILETIME = unsafe { zeroed() };
    let rc = unsafe {
        RegQueryInfoKeyW(
            key,
            null_mut(),
            null_mut(),
            null(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut stamp,
        )
    };
    unsafe { RegCloseKey(key) };
    if rc != 0 || unsafe { FileTimeToLocalFileTime(&stamp, &mut local) } == 0 {
        return 0;
    }
    ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_live_system_and_network_properties_through_the_common_measure() {
        let read = |kind: &str, data: &str| {
            Query::parse(&Options::from([
                ("sysinfotype".into(), kind.into()),
                ("sysinfodata".into(), data.into()),
            ]))
            .unwrap()
            .sample()
        };
        assert!(read("PAGESIZE", "").0 >= 4096.0);
        assert!(matches!(read("OS_BITS", "").0, 32.0 | 64.0));
        assert!(
            read("OS_PRODUCT_NAME", "")
                .1
                .unwrap()
                .starts_with("Windows")
        );
        assert!(read("USER_SID", "").1.unwrap().starts_with("S-1-"));
        assert!(read("USER_LOGON_TIME", "").0 > 1.0e10);
        let size = read("SCREEN_SIZE", "-1").1.unwrap();
        assert_eq!(
            size,
            format!(
                "{} x {}",
                read("SCREEN_WIDTH", "-1").0,
                read("SCREEN_HEIGHT", "-1").0
            )
        );
        assert!(
            read("TIMEZONE_STANDARD_NAME", "")
                .1
                .is_some_and(|s| !s.is_empty())
        );
        // Every supported Windows host has an IPv4 loopback interface, even offline.
        use windows_sys::Win32::NetworkManagement::IpHelper::GetBestInterface;
        let mut index = 0;
        assert_eq!(
            unsafe { GetBestInterface(u32::from_ne_bytes([127, 0, 0, 1]), &mut index) },
            0
        );
        let index = index.to_string();
        assert_eq!(read("IP_ADDRESS", &index).1.as_deref(), Some("127.0.0.1"));
        assert_eq!(
            read("ADAPTER_TYPE", &index),
            (24.0, Some("Loopback".into()))
        );
        assert!(
            read("ADAPTER_GUID", &index)
                .1
                .is_some_and(|s| s.starts_with('{') && s.ends_with('}'))
        );
    }
}
