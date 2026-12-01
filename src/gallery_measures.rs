use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{NonNull, null, null_mut};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use fancy_regex::Regex;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows_sys::core::w;

pub const WEB_READY: u32 = WM_APP + 31;
const MAX_RESPONSE: usize = 1024 * 1024;

pub struct WebMeasure {
    source: Source,
    index: usize,
    value: String,
}

enum Source {
    Request {
        url: String,
        pattern: Arc<Regex>,
        finish_action: String,
        update_rate: u64,
        next_update: u64,
        reply: Option<Receiver<Result<Vec<String>, String>>>,
        captures: Vec<String>,
    },
    Reference(String),
}

impl WebMeasure {
    pub fn parse(
        url: &str,
        pattern: &str,
        index: usize,
        update_rate: u64,
        finish_action: &str,
    ) -> Result<Self, String> {
        let source = if let Some(parent) = url
            .strip_prefix('[')
            .and_then(|name| name.strip_suffix(']'))
        {
            Source::Reference(parent.to_ascii_lowercase())
        } else {
            let url = url.trim();
            if !is_http_url(url) {
                return Err("WebParser requires an HTTP(S) URL or a parent measure".into());
            }
            Source::Request {
                url: url.to_owned(),
                pattern: Arc::new(
                    Regex::new(pattern).map_err(|error| format!("WebParser RegExp: {error}"))?,
                ),
                finish_action: finish_action.to_owned(),
                update_rate: update_rate.max(1),
                next_update: 0,
                reply: None,
                captures: Vec::new(),
            }
        };
        Ok(Self {
            source,
            index,
            value: String::new(),
        })
    }

    pub fn start(&mut self, update: u64, window: HWND) {
        let Source::Request {
            url,
            pattern,
            reply,
            next_update,
            update_rate,
            ..
        } = &mut self.source
        else {
            return;
        };
        if update < *next_update || reply.is_some() || window.is_null() {
            return;
        }

        *next_update = update.saturating_add(*update_rate);
        let (tx, rx) = mpsc::channel();
        let (url, pattern, window) = (url.clone(), pattern.clone(), window as isize);
        let thread = std::thread::Builder::new()
            .name("rainmeter-web-parser".into())
            .spawn(move || {
                let result = request(&url).and_then(|body| {
                    let captures = pattern
                        .captures(&body)
                        .map_err(|error| error.to_string())?
                        .ok_or("WebParser found no match")?;
                    Ok(captures
                        .iter()
                        .map(|capture| capture.map_or("", |value| value.as_str()).to_owned())
                        .collect())
                });
                if tx.send(result).is_ok() {
                    // SAFETY: The window value is only used to enqueue a wakeup with no borrowed data.
                    unsafe { PostMessageW(window as HWND, WEB_READY, 0, 0) };
                }
            });
        if thread.is_ok() {
            *reply = Some(rx);
        }
    }

    pub fn poll(&mut self) -> Option<String> {
        let Source::Request {
            finish_action,
            reply,
            captures,
            ..
        } = &mut self.source
        else {
            return None;
        };
        let result = match reply.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            result => result,
        };
        *reply = None;
        *captures = match result {
            Ok(Ok(captures)) => captures,
            Ok(Err(error)) => {
                eprintln!("WebParser: {error}");
                return None;
            }
            Err(TryRecvError::Disconnected) => return None,
            Err(TryRecvError::Empty) => unreachable!(),
        };
        self.value = captures.get(self.index).cloned().unwrap_or_default();
        Some(finish_action.clone())
    }

    pub fn reference(&self) -> Option<(&str, usize)> {
        match &self.source {
            Source::Request { .. } => None,
            Source::Reference(name) => Some((name, self.index)),
        }
    }

    pub fn capture(&self, index: usize) -> &str {
        match &self.source {
            Source::Request { captures, .. } => captures.get(index).map_or("", String::as_str),
            Source::Reference(_) => "",
        }
    }

    pub fn has_capture(&self, index: Option<usize>) -> bool {
        matches!(&self.source, Source::Request {captures,..} if captures.get(index.unwrap_or(self.index)).is_some())
    }

    pub fn set_reference_value(&mut self, value: String) {
        self.value = value;
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn force_update(&mut self) {
        if let Source::Request { next_update, .. } = &mut self.source {
            *next_update = 0;
        }
    }
}

pub fn is_http_url(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty()
            && !url.contains(char::is_control)
            && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
    })
}

pub fn windows_version() -> Result<(&'static str, f64), String> {
    let build: u32 = registry_string(w!("CurrentBuildNumber"))?
        .parse()
        .map_err(|_| "Windows CurrentBuildNumber is not numeric")?;
    Ok(match build {
        22000.. => ("Windows 11", 11.0),
        10240.. => ("Windows 10", 10.0),
        9600.. => ("Windows 8.1", 8.1),
        9200.. => ("Windows 8", 8.0),
        7600.. => ("Windows 7", 7.0),
        _ => ("Windows Unknown", 0.0),
    })
}

fn registry_string(value: *const u16) -> Result<String, String> {
    let mut buffer = [0u16; 24];
    let mut size = size_of::<[u16; 24]>() as u32;
    // SAFETY: The caller supplies a static nul-terminated name and the registry output is sized.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            value,
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32).to_string());
    }
    let end = buffer
        .iter()
        .position(|&character| character == 0)
        .unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..end]))
}

struct Internet(NonNull<c_void>);

impl Internet {
    fn open(handle: *mut c_void) -> Result<Self, String> {
        NonNull::new(handle).map(Self).ok_or_else(last_error)
    }

    fn handle(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: Every successful WinHTTP open produces a distinct owned handle.
        unsafe { WinHttpCloseHandle(self.handle()) };
    }
}

fn last_error() -> String {
    std::io::Error::last_os_error().to_string()
}

fn request(url: &str) -> Result<String, String> {
    let url: Vec<_> = url.encode_utf16().chain(Some(0)).collect();
    // SAFETY: WinHTTP accepts zero-initialized component pointers and returns borrowed pointers
    // into the URL for fields with nonzero sizes. The URL stays live through component copying.
    unsafe {
        let mut parsed: URL_COMPONENTS = std::mem::zeroed();
        parsed.dwStructSize = size_of::<URL_COMPONENTS>() as u32;
        parsed.dwHostNameLength = u32::MAX;
        parsed.dwUrlPathLength = u32::MAX;
        parsed.dwExtraInfoLength = u32::MAX;
        if WinHttpCrackUrl(url.as_ptr(), 0, 0, &mut parsed) == 0 {
            return Err(last_error());
        }
        let flags = match parsed.nScheme {
            WINHTTP_INTERNET_SCHEME_HTTP => 0,
            WINHTTP_INTERNET_SCHEME_HTTPS => WINHTTP_FLAG_SECURE,
            _ => return Err("WebParser can only fetch HTTP(S) URLs".into()),
        };
        if parsed.dwHostNameLength == 0 {
            return Err("WebParser URL does not specify a host".into());
        }
        let host =
            std::slice::from_raw_parts(parsed.lpszHostName, parsed.dwHostNameLength as usize)
                .iter()
                .copied()
                .chain(Some(0))
                .collect::<Vec<_>>();
        let mut target = Vec::new();
        if parsed.dwUrlPathLength == 0 {
            target.push(b'/' as u16);
        } else {
            target.extend_from_slice(std::slice::from_raw_parts(
                parsed.lpszUrlPath,
                parsed.dwUrlPathLength as usize,
            ));
        }
        if parsed.dwExtraInfoLength != 0 {
            target.extend(
                std::slice::from_raw_parts(parsed.lpszExtraInfo, parsed.dwExtraInfoLength as usize)
                    .iter()
                    .copied()
                    .take_while(|&unit| unit != b'#' as u16),
            );
        }
        target.push(0);

        let session = Internet::open(WinHttpOpen(
            w!("Rainmeter Rust"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.handle(), 3000, 3000, 3000, 3000) == 0 {
            return Err(last_error());
        }
        let connection = Internet::open(WinHttpConnect(
            session.handle(),
            host.as_ptr(),
            parsed.nPort,
            0,
        ))?;
        let request = Internet::open(WinHttpOpenRequest(
            connection.handle(),
            null(),
            target.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        ))?;
        if WinHttpSendRequest(request.handle(), null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(request.handle(), null_mut()) == 0
        {
            return Err(last_error());
        }
        let mut status = 0_u32;
        let mut size = size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            request.handle(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut size,
            null_mut(),
        ) == 0
        {
            return Err(last_error());
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP status {status}"));
        }
        let mut response = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let mut read = 0;
            if WinHttpReadData(
                request.handle(),
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            ) == 0
            {
                return Err(last_error());
            }
            if read == 0 {
                break;
            }
            if response.len() + read as usize > MAX_RESPONSE {
                return Err("WebParser response is larger than 1 MiB".into());
            }
            response.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(String::from_utf8_lossy(&response).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW,
    };

    #[test]
    fn fetches_http_on_loopback_and_produces_gallery_captures() {
        let test_server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = test_server.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = test_server.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut request = [0; 1024];
            let length = stream.read(&mut request).unwrap();
            assert!(
                std::str::from_utf8(&request[..length])
                    .unwrap()
                    .starts_with("GET /up.dt?fixture=1 ")
            );
            let body = "<update>1</update><link>https://example.com/test</link>";
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut source = WebMeasure::parse(
            &format!("http://{address}/up.dt?fixture=1#unused"),
            "(?siU)<update>(.*)</update>.*<link>(.*)(?=</link>)",
            0,
            600,
            "[!Update]",
        )
        .unwrap();
        let mut reference = WebMeasure::parse("[CheckUpdate]", "", 2, 600, "").unwrap();
        assert_eq!(reference.reference(), Some(("checkupdate", 2)));
        // SAFETY: STATIC is a system window class and HWND_MESSAGE makes this an
        // invisible message-only HWND on the current test thread.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!window.is_null());
        source.start(1, window);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let posted = loop {
            // SAFETY: PeekMessage initializes the supplied message structure.
            let mut message: MSG = unsafe { std::mem::zeroed() };
            if unsafe { PeekMessageW(&mut message, window, WEB_READY, WEB_READY, PM_REMOVE) } != 0 {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        // SAFETY: The test thread owns the message window.
        unsafe { DestroyWindow(window) };
        assert!(posted, "WebParser did not notify the host window");
        server.join().unwrap();
        assert_eq!(source.poll().as_deref(), Some("[!Update]"));
        assert_eq!(source.capture(1), "1");
        reference.set_reference_value(source.capture(2).to_owned());
        assert_eq!(reference.value(), "https://example.com/test");
        assert!(is_http_url(reference.value()));
        assert!(!is_http_url("shell:RecycleBinFolder"));
        source.force_update();
        source.start(1, null_mut());
    }

    #[test]
    fn reads_system_version_for_supported_desktop() {
        let (name, version) = windows_version().unwrap();
        assert!(name.starts_with("Windows ") && version >= 7.0);
        assert_eq!(WEB_READY, WM_APP + 31);
    }
}
