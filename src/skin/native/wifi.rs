use crate::skin::{Options, integer_option, option};
use std::{
    ptr::{null, null_mut},
    slice,
};
use windows_sys::Win32::{Foundation::HANDLE, NetworkManagement::WiFi::*};

pub(super) struct Wifi {
    field: String,
    interface: usize,
    style: u32,
    limit: usize,
    client: HANDLE,
}
impl Drop for Wifi {
    fn drop(&mut self) {
        if !self.client.is_null() {
            unsafe { WlanCloseHandle(self.client, null()) };
        }
    }
}
struct Allocation(*mut std::ffi::c_void);
impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe { WlanFreeMemory(self.0) };
    }
}
impl Wifi {
    pub(super) fn parse(o: &Options) -> Result<Self, String> {
        let field = option(o, "wifiinfotype", "").to_ascii_uppercase();
        if !matches!(
            field.as_str(),
            "QUALITY" | "TXRATE" | "RXRATE" | "SSID" | "PHY" | "ENCRYPTION" | "AUTH" | "LIST"
        ) {
            return Err(format!("unknown WifiInfoType={field}"));
        }
        let limit = integer_option(o, "wifilistlimit", 5)?;
        Ok(Self {
            field,
            interface: integer_option(o, "wifiintfid", 0)?.max(0) as usize,
            style: integer_option(o, "wifiliststyle", 0)?.clamp(0, 7) as u32,
            limit: if limit <= 0 { 5 } else { limit as usize },
            client: null_mut(),
        })
    }
    pub(super) fn sample(&mut self) -> (f64, Option<String>, Option<f64>) {
        let max = (self.field == "QUALITY").then_some(100.0);
        let (v, t) = self.read().unwrap_or((0.0, None));
        (v, t, max)
    }
    fn read(&mut self) -> Option<(f64, Option<String>)> {
        unsafe {
            if self.client.is_null() {
                let mut v = 0;
                if WlanOpenHandle(2, null(), &mut v, &mut self.client) != 0 {
                    return None;
                }
            }
            let mut ptr = null_mut();
            if WlanEnumInterfaces(self.client, null(), &mut ptr) != 0 {
                return None;
            }
            let _free = Allocation(ptr.cast());
            let list = ptr.as_ref()?;
            let interfaces =
                slice::from_raw_parts(list.InterfaceInfo.as_ptr(), list.dwNumberOfItems as usize);
            let id = &interfaces
                .get(self.interface)
                .or_else(|| interfaces.first())?
                .InterfaceGuid;
            if self.field == "LIST" {
                let mut networks = null_mut();
                if WlanGetAvailableNetworkList(self.client, id, 0, null(), &mut networks) != 0 {
                    return Some((0.0, Some("Error".into())));
                }
                let _free_networks = Allocation(networks.cast());
                let nets = networks.as_ref()?;
                let mut lines = String::new();
                let mut used = std::collections::HashSet::new();
                for n in slice::from_raw_parts(nets.Network.as_ptr(), nets.dwNumberOfItems as usize)
                {
                    let name = ssid(&n.dot11Ssid);
                    if name.is_empty() || !used.insert(name.clone()) {
                        continue;
                    }
                    lines.push_str(&name);
                    if self.style & 1 != 0 {
                        lines.push_str(" @");
                        lines.push_str(phy(n.dot11PhyTypes[0]));
                    }
                    if self.style & 2 != 0 {
                        lines.push_str(&format!(
                            " ({}:{})",
                            cipher(n.dot11DefaultCipherAlgorithm),
                            auth(n.dot11DefaultAuthAlgorithm)
                        ));
                    }
                    if self.style & 4 != 0 {
                        lines.push_str(&format!(" [{}]", n.wlanSignalQuality));
                    }
                    lines.push('\n');
                    if used.len() >= self.limit {
                        break;
                    }
                }
                return Some((0.0, Some(lines)));
            }
            let mut data = null_mut();
            let mut size = 0;
            if WlanQueryInterface(
                self.client,
                id,
                wlan_intf_opcode_current_connection,
                null(),
                &mut size,
                &mut data,
                null_mut(),
            ) != 0
            {
                return Some((
                    0.0,
                    matches!(self.field.as_str(), "SSID" | "PHY" | "ENCRYPTION" | "AUTH")
                        .then(|| "-1".into()),
                ));
            }
            let _free_data = Allocation(data);
            if (size as usize) < size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
                return None;
            }
            let c = data.cast::<WLAN_CONNECTION_ATTRIBUTES>().as_ref()?;
            let a = &c.wlanAssociationAttributes;
            let sec = &c.wlanSecurityAttributes;
            Some(match self.field.as_str() {
                "QUALITY" => (a.wlanSignalQuality as f64, None),
                "TXRATE" => (f64::from(a.ulTxRate) * 1000.0, None),
                "RXRATE" => (f64::from(a.ulRxRate) * 1000.0, None),
                "SSID" => (
                    0.0,
                    Some(
                        ssid(&a.dot11Ssid)
                            + match c.isState {
                                1 => "",
                                7 => "(authorizing...)",
                                _ => "(connecting...)",
                            },
                    ),
                ),
                "PHY" => (0.0, Some(phy(a.dot11PhyType).into())),
                "ENCRYPTION" => (0.0, Some(cipher(sec.dot11CipherAlgorithm).into())),
                "AUTH" => (0.0, Some(auth(sec.dot11AuthAlgorithm).into())),
                _ => unreachable!(),
            })
        }
    }
}
fn ssid(name: &DOT11_SSID) -> String {
    String::from_utf8_lossy(&name.ucSSID[..(name.uSSIDLength as usize).min(name.ucSSID.len())])
        .into_owned()
}
fn phy(v: i32) -> &'static str {
    match v {
        1 => "FHSS",
        2 => "DSSS",
        3 => "IR-Band",
        4 => "802.11a",
        5 => "802.11b",
        6 => "802.11g",
        7 => "802.11n",
        8 => "802.11ac",
        9 => "802.11ad",
        10 => "802.11ax",
        11 => "802.11be",
        _ => "???",
    }
}
fn auth(v: i32) -> &'static str {
    match v {
        1 => "Open",
        2 => "Shared",
        3 => "WPA-Enterprise",
        4 => "WPA-Personal",
        5 => "WPA-NONE",
        6 => "WPA2-Enterprise",
        7 => "WPA2-Personal",
        8 => "WPA3-Enterprise",
        9 => "WPA3-Personal",
        _ => "???",
    }
}
fn cipher(v: i32) -> &'static str {
    match v {
        0 => "NONE",
        1 => "WEP40",
        2 => "TKIP",
        4 => "AES",
        5 => "WEP104",
        6 => "BIP",
        8 => "GCMP",
        256 => "WPA-GROUP",
        257 => "WEP",
        _ => "???",
    }
}
