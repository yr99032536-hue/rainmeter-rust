use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write;
use std::mem::size_of;
use std::path::{Component, Path, PathBuf};
use std::ptr::{NonNull, null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use fancy_regex::Regex;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows_sys::core::w;

pub const WEB_READY: u32 = WM_APP + 31;
#[derive(Default)]
struct RequestSettings {
    headers: String,
    codepage: u32,
    download: Option<Download>,
    error_string: String,
    on_connect_error: String,
    on_regexp_error: String,
    on_download_error: String,
}

struct Download {
    folder: PathBuf,
    file: String,
}

struct Staged {
    temp: PathBuf,
    target: PathBuf,
    cache: bool,
}
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temp);
    }
}

struct Reading {
    captures: Vec<String>,
    value: String,
    download: Option<Staged>,
}
enum Failure {
    Connect(String),
    Pattern(String),
    Download(String),
}

pub struct WebMeasure {
    url: String,
    parent: Option<String>,
    index: usize,
    child_index: usize,
    update_rate: u64,
    next_update: u64,
    version: u64,
    parent_version: u64,
    base_url: String,
    pattern: Option<Arc<Regex>>,
    settings: Arc<RequestSettings>,
    finish_action: String,
    reply: Option<Receiver<Result<Reading, Failure>>>,
    captures: Vec<String>,
    value: String,
    ready: bool,
    cache: Option<PathBuf>,
}

impl Drop for WebMeasure {
    fn drop(&mut self) {
        if let Some(path) = self.cache.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl WebMeasure {
    pub fn parse(
        url: &str,
        pattern: &str,
        index: usize,
        update_rate: u64,
        finish_action: &str,
    ) -> Result<Self, String> {
        let url = url.trim();
        let parent = url
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .map(str::to_ascii_lowercase);
        if parent.is_none() && !is_http_url(url) {
            return Err("WebParser requires an HTTP(S) URL or a parent measure".into());
        }
        let pattern = (!pattern.is_empty())
            .then(|| Regex::new(pattern).map(Arc::new).map_err(|e| e.to_string()))
            .transpose()
            .map_err(|e| format!("WebParser RegExp: {e}"))?;
        Ok(Self {
            url: url.into(),
            parent,
            index,
            child_index: 0,
            update_rate: update_rate.max(1),
            next_update: 0,
            version: 0,
            parent_version: 0,
            base_url: url.into(),
            pattern,
            settings: Arc::default(),
            finish_action: finish_action.into(),
            reply: None,
            captures: Vec::new(),
            value: String::new(),
            ready: false,
            cache: None,
        })
    }

    pub fn configure(
        mut self,
        options: &HashMap<String, String>,
        folder: &Path,
    ) -> Result<Self, String> {
        let value = |k: &str| options.get(k).cloned().unwrap_or_default();
        let number = |k: &str| {
            options
                .get(k)
                .map(|s| crate::skin::parse_number(s))
                .transpose()
                .map(|n| n.unwrap_or(0.).max(0.) as u32)
        };
        let mut headers = String::new();
        for index in 1.. {
            let key = if index == 1 {
                "header".to_owned()
            } else {
                format!("header{index}")
            };
            let Some(header) = options.get(&key).filter(|v| !v.is_empty()) else {
                break;
            };
            headers.push_str(header);
            headers.push_str("\r\n");
        }
        self.child_index = number("stringindex2")? as usize;
        let download = (number("download")? != 0).then(|| Download {
            folder: folder.join("DownloadFile"),
            file: value("downloadfile"),
        });
        self.settings = Arc::new(RequestSettings {
            headers,
            download,
            codepage: number("codepage")?,
            error_string: value("errorstring"),
            on_connect_error: value("onconnecterroraction"),
            on_regexp_error: value("onregexperroraction"),
            on_download_error: value("ondownloaderroraction"),
        });
        Ok(self)
    }

    pub fn start(&mut self, update: u64, window: HWND) {
        if self.parent.is_some()
            || update < self.next_update
            || self.reply.is_some()
            || window.is_null()
        {
            return;
        }
        self.next_update = update.saturating_add(self.update_rate);
        let url = self.url.clone();
        let pattern = self.pattern.clone();
        let index = self.index;
        let settings = self.settings.clone();
        self.spawn(window, move || {
            if pattern.is_none() && settings.download.is_some() {
                return process_input(&url, &url, None, 0, &settings);
            }
            let mut bytes = Vec::new();
            request(&url, &settings.headers, &mut bytes, Some(1024 * 1024))
                .map_err(Failure::Connect)?;
            let body = decode_response(&bytes, settings.codepage).map_err(Failure::Pattern)?;
            process_input(&url, &body, pattern.as_deref(), index, &settings)
        });
    }

    fn spawn(
        &mut self,
        window: HWND,
        work: impl FnOnce() -> Result<Reading, Failure> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let window = window as isize;
        match std::thread::Builder::new()
            .name("rainmeter-web-parser".into())
            .spawn(move || {
                if tx.send(work()).is_ok() {
                    unsafe { PostMessageW(window as HWND, WEB_READY, 0, 0) };
                }
            }) {
            Ok(_) => self.reply = Some(rx),
            Err(err) => eprintln!("WebParser worker: {err}"),
        }
    }

    pub fn poll(&mut self) -> Option<String> {
        let result = match self.reply.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Failure::Connect("worker stopped".into())),
        };
        self.reply = None;
        Some(self.apply(result))
    }

    fn apply(&mut self, result: Result<Reading, Failure>) -> String {
        let result = result.and_then(|mut r| {
            if let Some(staged) = r.download.take() {
                std::fs::rename(&staged.temp, &staged.target)
                    .map_err(|e| Failure::Download(e.to_string()))?;
                if let Some(old) = self.cache.take() {
                    let _ = std::fs::remove_file(old);
                }
                r.value = staged.target.to_string_lossy().into_owned();
                if staged.cache {
                    self.cache = Some(staged.target.clone());
                }
            }
            Ok(r)
        });
        match result {
            Ok(reading) => {
                self.version = self.version.wrapping_add(1);
                self.captures = reading.captures;
                self.value = reading.value;
                self.ready = true;
                self.finish_action.clone()
            }
            Err(error) => {
                let (action, message) = match error {
                    Failure::Connect(e) => {
                        eprintln!("WebParser: {e}");
                        return self.settings.on_connect_error.clone();
                    }
                    Failure::Pattern(e) => {
                        self.value.clone_from(&self.settings.error_string);
                        (&self.settings.on_regexp_error, e)
                    }
                    Failure::Download(e) => {
                        self.value.clear();
                        if let Some(cache) = self.cache.take() {
                            let _ = std::fs::remove_file(cache);
                        }
                        (&self.settings.on_download_error, e)
                    }
                };
                eprintln!("WebParser: {message}");
                self.captures.clear();
                self.ready = !self.value.is_empty();
                self.version = self.version.wrapping_add(1);
                action.clone()
            }
        }
    }
    pub fn reference(&self) -> Option<(&str, usize)> {
        self.parent.as_deref().map(|name| (name, self.index))
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn parent_version(&self) -> u64 {
        self.parent_version
    }
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    pub fn capture(&self, index: usize) -> &str {
        self.captures.get(index).map_or("", String::as_str)
    }
    pub fn has_capture(&self, index: Option<usize>) -> bool {
        index.map_or(self.ready, |i| self.captures.get(i).is_some())
    }
    pub fn set_reference(
        &mut self,
        base: String,
        value: String,
        version: u64,
        window: HWND,
    ) -> Option<String> {
        self.base_url = base.clone();
        self.parent_version = version;
        let pattern = self.pattern.clone();
        let index = self.child_index;
        let settings = self.settings.clone();
        let process = move || process_input(&base, &value, pattern.as_deref(), index, &settings);
        if self.settings.download.is_some() && !window.is_null() {
            self.spawn(window, process);
            None
        } else if self.settings.download.is_none() {
            Some(self.apply(process()))
        } else {
            None
        }
    }
    pub fn value(&self) -> &str {
        &self.value
    }
    pub fn force_update(&mut self) {
        self.next_update = 0;
        self.parent_version = 0;
    }
}

fn process_input(
    base: &str,
    input: &str,
    pattern: Option<&Regex>,
    index: usize,
    settings: &RequestSettings,
) -> Result<Reading, Failure> {
    let captures = if let Some(pattern) = pattern {
        let c = pattern
            .captures(input)
            .map_err(|e| Failure::Pattern(e.to_string()))?
            .ok_or_else(|| Failure::Pattern("WebParser found no match".into()))?;
        c.iter()
            .map(|item| item.map_or("", |s| s.as_str()).to_owned())
            .collect::<Vec<_>>()
    } else {
        vec![input.to_owned()]
    };
    let value = captures
        .get(index)
        .cloned()
        .ok_or_else(|| Failure::Pattern(format!("capture {index} is absent")))?;
    let download = settings
        .download
        .as_ref()
        .map(|d| stage_download(d, base, &value))
        .transpose()
        .map_err(Failure::Download)?;
    Ok(Reading {
        value,
        captures,
        download,
    })
}

fn decode_response(bytes: &[u8], codepage: u32) -> Result<String, String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if matches!(codepage, 1200 | 1201) {
        let units: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| {
                if codepage == 1200 {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            })
            .collect();
        return Ok(String::from_utf16_lossy(
            units.strip_prefix(&[0xfeff]).unwrap_or(&units),
        ));
    }
    if matches!(codepage, 0 | 65001) {
        return Ok(String::from_utf8_lossy(
            bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes),
        )
        .into_owned());
    }
    use windows_sys::Win32::Globalization::MultiByteToWideChar;
    let len = i32::try_from(bytes.len()).map_err(|_| "response too large")?;
    let size = unsafe { MultiByteToWideChar(codepage, 0, bytes.as_ptr(), len, null_mut(), 0) };
    if size <= 0 {
        return Err(last_error());
    }
    let mut wide = vec![0; size as usize];
    if unsafe { MultiByteToWideChar(codepage, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), size) }
        == 0
    {
        return Err(last_error());
    }
    Ok(String::from_utf16_lossy(&wide))
}

fn resolve_url(base: &str, value: &str) -> Result<String, String> {
    if is_http_url(value) {
        return Ok(value.into());
    }
    let (protocol, rest) = base.split_once("://").ok_or("download has no base URL")?;
    if value.is_empty() || value.contains(':') {
        return Err("invalid HTTP(S) download URL".into());
    }
    if value.starts_with("//") {
        return Ok(format!("{protocol}:{value}"));
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if value.starts_with('/') {
        Ok(format!("{protocol}://{host}{value}"))
    } else {
        let dir = path.rsplit_once('/').map_or("", |(p, _)| p);
        Ok(format!(
            "{protocol}://{host}/{}{value}",
            if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            }
        ))
    }
}

fn stage_download(d: &Download, base: &str, value: &str) -> Result<Staged, String> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let url = resolve_url(base, value)?;
    let basename = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .unwrap_or("index")
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
    let id = SERIAL.fetch_add(1, Ordering::Relaxed);
    let cache = d.file.is_empty();
    let target = if cache {
        std::env::temp_dir()
            .join("Rainmeter-Cache")
            .join(format!("{}-{id}-{basename}", std::process::id()))
    } else {
        let relative = Path::new(&d.file);
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err("invalid DownloadFile path".into());
        }
        let path = d.folder.join(relative);
        if d.file.ends_with(['\\', '/']) {
            path.join(&basename)
        } else {
            path
        }
    };
    let dir = target.parent().ok_or("no download directory")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let temp = dir.join(format!(".rainmeter-{}-{id}.part", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let staged = Staged {
        temp,
        target,
        cache,
    };
    let downloaded = request(&url, "", &mut file, None);
    drop(file);
    downloaded?;
    Ok(staged)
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

pub(crate) fn registry_string(value: *const u16) -> Result<String, String> {
    let mut buffer = [0u16; 256];
    let mut size = size_of_val(&buffer) as u32;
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

fn request(
    url: &str,
    headers: &str,
    output: &mut impl Write,
    max_bytes: Option<usize>,
) -> Result<(), String> {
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
        let headers: Vec<u16> = headers.encode_utf16().collect();
        let header_ptr = if headers.is_empty() {
            null()
        } else {
            headers.as_ptr()
        };
        if WinHttpSendRequest(
            request.handle(),
            header_ptr,
            headers.len() as u32,
            null(),
            0,
            0,
            0,
        ) == 0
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

        let mut total = 0usize;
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
            total = total.saturating_add(read as usize);
            if max_bytes.is_some_and(|max| total > max) {
                return Err("WebParser text exceeds 1 MiB".into());
            }
            output
                .write_all(&buffer[..read as usize])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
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
        reference.set_reference(
            source.base_url().into(),
            source.capture(2).to_owned(),
            source.version(),
            window,
        );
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
