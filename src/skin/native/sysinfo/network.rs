use super::{Sample, text, wide};
use std::{
    mem::size_of,
    net::{Ipv4Addr, Ipv6Addr},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::*};

pub(super) fn connectivity() -> i32 {
    use windows::Win32::{
        Networking::NetworkListManager::{INetworkListManager, NetworkListManager},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    };
    unsafe {
        CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_INPROC_SERVER)
            .and_then(|m| m.GetConnectivity())
            .map_or(0, |flags| flags.0)
    }
}

// The IP Helper APIs return variable-sized C structures with trailing arrays or pointers
// into the allocation. Keep the aligned backing store alive while reading these members.
fn buffer(mut get: impl FnMut(*mut u8, &mut u32) -> u32) -> Option<Vec<u64>> {
    let mut size = 0;
    get(null_mut(), &mut size);
    for _ in 0..3 {
        if size == 0 {
            return None;
        }
        let mut data = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        match get(data.as_mut_ptr().cast(), &mut size) {
            0 => return Some(data),
            111 | 122 => continue,
            _ => break,
        }
    }
    None
}
pub(super) fn parameter(kind: &str) -> Option<String> {
    let data = buffer(|p, n| unsafe { GetNetworkParams(p.cast(), n) })?;
    let info = unsafe { &*data.as_ptr().cast::<FIXED_INFO_W2KSP1>() };
    let bytes: &[i8] = match kind {
        "HOST_NAME" => &info.HostName,
        "DOMAIN_NAME" => &info.DomainName,
        _ => {
            &unsafe { info.CurrentDnsServer.as_ref() }
                .unwrap_or(&info.DnsServerList)
                .IpAddress
                .String
        }
    };
    let bytes = bytes
        .iter()
        .take_while(|&&v| v != 0)
        .map(|&v| v as u8)
        .collect::<Vec<_>>();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
fn interface(selector: &str) -> Option<MIB_IF_ROW2> {
    if selector.trim().is_empty()
        || selector.eq_ignore_ascii_case("BEST")
        || selector.parse::<i64>().is_ok_and(|n| n <= 0)
    {
        let mut index = 0;
        if unsafe { GetBestInterface(0, &mut index) } != 0 {
            return None;
        }
        return interface_index(index);
    }
    if let Ok(index) = selector.parse() {
        return interface_index(index);
    }
    let mut table = null_mut();
    if unsafe { GetIfTable2(&mut table) } != 0 || table.is_null() {
        return None;
    }
    let rows = unsafe {
        std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
    };
    let wanted = selector.to_lowercase();
    let result = rows
        .iter()
        .filter_map(|r| {
            let alias = wide(&r.Alias).to_lowercase() == wanted;
            if !alias && wide(&r.Description).to_lowercase() != wanted {
                return None;
            }
            let rank = match (r.OperStatus != 6, r.MediaConnectState) {
                (true, 1) => 0,
                (true, _) => 1,
                (false, 1) => 2,
                (false, 2) => 3,
                _ => 4,
            };
            Some(((!alias, rank), r))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, r)| *r);
    unsafe { FreeMibTable(table.cast()) };
    result
}
fn interface_index(index: u32) -> Option<MIB_IF_ROW2> {
    let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
    row.InterfaceIndex = index;
    (unsafe { GetIfEntry2(&mut row) } == 0).then_some(row)
}
pub(super) fn adapter(kind: &str, selector: &str) -> Sample {
    let Some(row) = interface(selector) else {
        return (0.0, (kind == "IP_ADDRESS").then(String::new));
    };
    let (value, label) = match kind {
        "ADAPTER_DESCRIPTION" => return text(wide(&row.Description)),
        "ADAPTER_ALIAS" => return text(wide(&row.Alias)),
        "ADAPTER_GUID" => {
            let mut value = [0u16; 40];
            unsafe {
                windows_sys::Win32::System::Com::StringFromGUID2(
                    &row.InterfaceGuid,
                    value.as_mut_ptr(),
                    value.len() as i32,
                )
            };
            return text(wide(&value));
        }
        "ADAPTER_TYPE" => (
            row.Type as i32,
            match row.Type {
                IF_TYPE_ETHERNET_CSMACD => "Ethernet",
                IF_TYPE_FDDI => "Fiber",
                IF_TYPE_PPP => "PPP",
                IF_TYPE_SOFTWARE_LOOPBACK => "Loopback",
                IF_TYPE_IEEE80211 => "Wireless",
                IF_TYPE_TUNNEL => "Tunnel",
                IF_TYPE_IEEE1394 => "Firewire",
                IF_TYPE_IEEE80216_WMAN => "Mobile WiMax",
                IF_TYPE_WWANPP => "Mobile GSM",
                IF_TYPE_WWANPP2 => "Mobile CDMA",
                _ => "Other",
            },
        ),
        "ADAPTER_STATE" => match row.MediaConnectState {
            1 => (1, "Connected"),
            2 => (-1, "Disconnected"),
            _ => (0, "Unknown"),
        },
        "ADAPTER_STATUS" => match row.OperStatus {
            1 => (1, "Up"),
            2 => (-1, "Down"),
            3 => (3, "Testing"),
            5 => (2, "Dormant"),
            6 => (-3, "Not Present"),
            7 => (-2, "Lower Layer Down"),
            _ => (0, "Unknown"),
        },
        "ADAPTER_TRANSMIT_SPEED" => return (row.TransmitLinkSpeed as f64, None),
        "ADAPTER_RECEIVE_SPEED" => return (row.ReceiveLinkSpeed as f64, None),
        "MAC_ADDRESS" => {
            return text(
                row.PhysicalAddress
                    .iter()
                    .take(row.PhysicalAddressLength as usize)
                    .map(|v| format!("{v:02X}"))
                    .collect::<Vec<_>>()
                    .join("-"),
            );
        }
        "IP_ADDRESS" => {
            return (
                0.0,
                Some(ipv4(row.InterfaceIndex, false).unwrap_or_default()),
            );
        }
        "NET_MASK" => return text(ipv4(row.InterfaceIndex, true).unwrap_or_default()),
        _ => return text(gateway(row.InterfaceIndex, kind.ends_with("_V6")).unwrap_or_default()),
    };
    (value as f64, Some(label.into()))
}
fn ipv4(index: u32, mask: bool) -> Option<String> {
    let data = buffer(|p, n| unsafe { GetIpAddrTable(p.cast(), n, 1) })?;
    let table = unsafe { &*data.as_ptr().cast::<MIB_IPADDRTABLE>() };
    let rows =
        unsafe { std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize) };
    let row = rows.iter().find(|r| r.dwIndex == index)?;
    Some(Ipv4Addr::from(if mask { row.dwMask } else { row.dwAddr }.to_ne_bytes()).to_string())
}
fn gateway(index: u32, v6: bool) -> Option<String> {
    let family = if v6 { AF_INET6 } else { AF_INET };
    let data = buffer(|p, n| unsafe {
        GetAdaptersAddresses(
            family as u32,
            GAA_FLAG_INCLUDE_GATEWAYS,
            null(),
            p.cast(),
            n,
        )
    })?;
    let mut current = data.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while let Some(row) = unsafe { current.as_ref() } {
        current = row.Next;
        if unsafe { row.Anonymous1.Anonymous.IfIndex } != index {
            continue;
        }
        let mut gateway = row.FirstGatewayAddress;
        let mut result = None;
        while let Some(entry) = unsafe { gateway.as_ref() } {
            gateway = entry.Next;
            let addr = entry.Address.lpSockaddr;
            if addr.is_null() {
                continue;
            }
            let size = entry.Address.iSockaddrLength.max(0) as usize;
            match unsafe { (*addr).sa_family } {
                AF_INET if size >= size_of::<SOCKADDR_IN>() => {
                    let ip = unsafe { (*addr.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr };
                    result = Some(Ipv4Addr::from(ip.to_ne_bytes()).to_string());
                }
                AF_INET6 if size >= size_of::<SOCKADDR_IN6>() => {
                    let ip = unsafe { (*addr.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte };
                    result = Some(Ipv6Addr::from(ip).to_string());
                }
                _ => {}
            }
        }
        return result;
    }
    None
}
