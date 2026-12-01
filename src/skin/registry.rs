use super::{Options, formula, option};
use std::fmt::Write;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::*;

pub(super) struct Registry {
    hive: HKEY,
    path: Vec<u16>,
    name: Vec<u16>,
    output: Output,
    separator: String,
}

enum Output {
    Value,
    Keys,
    Values,
}

struct OpenKey(HKEY);

impl Drop for OpenKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Registry {
    pub fn parse(options: &Options) -> Result<Self, String> {
        let hive = match option(options, "reghkey", "HKEY_CURRENT_USER")
            .to_ascii_uppercase()
            .as_str()
        {
            "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
            "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
            "HKEY_CURRENT_CONFIG" => HKEY_CURRENT_CONFIG,
            "HKEY_CLASSES_ROOT" => HKEY_CLASSES_ROOT,
            "HKEY_PERFORMANCE_DATA" => HKEY_PERFORMANCE_DATA,
            "HKEY_DYN_DATA" => HKEY_DYN_DATA,
            value => return Err(format!("invalid RegHKey={value}")),
        };
        let output = match option(options, "outputtype", "Value")
            .to_ascii_lowercase()
            .as_str()
        {
            "value" => Output::Value,
            "subkeylist" => Output::Keys,
            "valuelist" => Output::Values,
            value => return Err(format!("invalid Registry OutputType={value}")),
        };
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect();
        Ok(Self {
            hive,
            path: wide(option(options, "regkey", "")),
            name: wide(option(options, "regvalue", "")),
            output,
            separator: option(options, "outputdelimiter", "\n").to_owned(),
        })
    }

    pub fn read(&self) -> Option<(f64, Option<String>)> {
        let mut raw = null_mut();
        if unsafe { RegOpenKeyExW(self.hive, self.path.as_ptr(), 0, KEY_READ, &mut raw) }
            != ERROR_SUCCESS
        {
            return None;
        }
        let key = OpenKey(raw);
        if !matches!(self.output, Output::Value) {
            let mut entries = Vec::new();
            let mut buf = vec![0u16; 16384];
            for index in 0..u32::MAX {
                let mut len = buf.len() as u32;
                let result = unsafe {
                    match self.output {
                        Output::Keys => RegEnumKeyExW(
                            key.0,
                            index,
                            buf.as_mut_ptr(),
                            &mut len,
                            null(),
                            null_mut(),
                            null_mut(),
                            null_mut(),
                        ),
                        _ => RegEnumValueW(
                            key.0,
                            index,
                            buf.as_mut_ptr(),
                            &mut len,
                            null(),
                            null_mut(),
                            null_mut(),
                            null_mut(),
                        ),
                    }
                };
                if result == ERROR_NO_MORE_ITEMS {
                    break;
                }
                if result != ERROR_SUCCESS {
                    return None;
                }
                entries.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
            return Some((0.0, Some(entries.join(&self.separator))));
        }
        let mut bytes = vec![0; 128];
        let mut kind = 0;
        loop {
            let mut len = u32::try_from(bytes.len()).ok()?;
            let status = unsafe {
                RegQueryValueExW(
                    key.0,
                    self.name.as_ptr(),
                    null(),
                    &mut kind,
                    bytes.as_mut_ptr(),
                    &mut len,
                )
            };
            if status == ERROR_MORE_DATA {
                let capacity = (len as usize).max(bytes.len().checked_mul(2)?);
                bytes.try_reserve_exact(capacity - bytes.len()).ok()?;
                bytes.resize(capacity, 0);
                continue;
            }
            if status != ERROR_SUCCESS {
                return None;
            }
            bytes.truncate(len as usize);
            break;
        }
        Some(match kind {
            REG_DWORD => (
                u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as f64,
                None,
            ),
            REG_QWORD => (
                i64::from_le_bytes(bytes.get(..8)?.try_into().ok()?) as f64,
                None,
            ),
            REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ => {
                let data: Vec<_> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect();
                let raw = String::from_utf16_lossy(&data);
                let mut parts = raw.trim_end_matches('\0').split('\0');
                let first = parts.next().unwrap_or_default();
                let mut text = first.to_owned();
                if kind == REG_MULTI_SZ {
                    for part in parts {
                        text.push_str(&self.separator);
                        text.push_str(part);
                    }
                }
                (formula::text_number(first), Some(text))
            }
            REG_BINARY => {
                let mut text = String::with_capacity(bytes.len().saturating_mul(2));
                for byte in bytes {
                    let _ = write!(text, "{byte:02X}");
                }
                (0.0, Some(text))
            }
            _ => return None,
        })
    }
}
