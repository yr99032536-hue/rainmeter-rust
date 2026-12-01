use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock, Weak, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use windows::{
    Foundation::{AsyncStatus, IAsyncOperation},
    Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as SessionManager,
        GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProperties,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as WindowsPlayback,
    },
    Storage::Streams::DataReader,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{Interface, RuntimeType},
};

const POLL_INTERVAL: Duration = Duration::from_millis(750);
const ASYNC_TIMEOUT: Duration = Duration::from_secs(1);
const COVER_RETRY: Duration = Duration::from_secs(5);
const MAX_COVER_BYTES: u64 = 4 * 1024 * 1024;
const TICKS_PER_SECOND: f64 = 10_000_000.0;
const UNIX_EPOCH_AS_WINDOWS_SECONDS: f64 = 11_644_473_600.0;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub(crate) active: bool,
    pub(crate) player: String,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) cover: Option<PathBuf>,
    pub(crate) state: PlaybackState,
    pub(crate) duration_seconds: f64,
    pub(crate) position_seconds: f64,
}

pub(crate) struct MediaSession {
    worker: Option<Arc<Worker>>,
}

struct Worker {
    commands: mpsc::SyncSender<Command>,
    snapshot: Arc<RwLock<Arc<Snapshot>>>,
}

static WORKER: Mutex<Weak<Worker>> = Mutex::new(Weak::new());

impl MediaSession {
    pub(crate) fn new() -> Self {
        let mut shared = WORKER.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(worker) = shared.upgrade() {
            return Self {
                worker: Some(worker),
            };
        }
        let (commands, receiver) = mpsc::sync_channel(8);
        let snapshot = Arc::new(RwLock::new(Arc::new(Snapshot::default())));
        let output = Arc::clone(&snapshot);
        let worker = thread::Builder::new()
            .name("windows-media-session".into())
            .spawn(move || run(receiver, &output))
            .ok()
            .map(|_| {
                let worker = Arc::new(Worker { commands, snapshot });
                *shared = Arc::downgrade(&worker);
                worker
            });
        Self { worker }
    }

    pub(crate) fn snapshot(&self) -> Arc<Snapshot> {
        self.worker.as_ref().map_or_else(
            || Arc::new(Snapshot::default()),
            |worker| {
                Arc::clone(
                    &worker
                        .snapshot
                        .read()
                        .unwrap_or_else(|error| error.into_inner()),
                )
            },
        )
    }

    pub(crate) fn execute(&self, command: &str) {
        if let Some(worker) = &self.worker
            && let Some(command) = Command::parse(command)
        {
            let _ = worker.commands.try_send(command);
        }
    }
}

enum Command {
    Toggle,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Seek { percent: f64, relative: bool },
}

impl Command {
    fn parse(input: &str) -> Option<Self> {
        let command = input.trim().to_ascii_lowercase();
        Some(match command.as_str() {
            "playpause" | "toggleplaypause" => Self::Toggle,
            "play" => Self::Play,
            "pause" => Self::Pause,
            "stop" => Self::Stop,
            "next" | "nexttrack" => Self::Next,
            "previous" | "previoustrack" | "prev" | "prevtrack" => Self::Previous,
            _ => {
                let value = command.strip_prefix("setposition ")?.trim();
                let percent: f64 = value.parse().ok()?;
                if !percent.is_finite() {
                    return None;
                }
                Self::Seek {
                    percent,
                    relative: value.starts_with(['+', '-']),
                }
            }
        })
    }

    fn apply(self, session: &Session) {
        let operation = match self {
            Self::Toggle => session.TryTogglePlayPauseAsync(),
            Self::Play => session.TryPlayAsync(),
            Self::Pause => session.TryPauseAsync(),
            Self::Stop => session.TryStopAsync(),
            Self::Next => session.TrySkipNextAsync(),
            Self::Previous => session.TrySkipPreviousAsync(),
            Self::Seek { percent, relative } => {
                let position = (|| {
                    let timeline = session.GetTimelineProperties().ok()?;
                    let start = timeline.StartTime().ok()?.Duration;
                    let end = timeline.EndTime().ok()?.Duration;
                    let current = timeline.Position().ok()?.Duration;
                    let duration = end.checked_sub(start)?.max(0);
                    if duration == 0 {
                        return None;
                    }
                    let base = if relative { current } else { start };
                    let offset = (duration as f64 * (percent / 100.0)) as i64;
                    Some(base.saturating_add(offset).clamp(start, end))
                })();
                let Some(position) = position else { return };
                session.TryChangePlaybackPositionAsync(position)
            }
        };
        if let Ok(operation) = operation {
            let _ = complete(operation);
        }
    }
}

fn run(commands: mpsc::Receiver<Command>, output: &RwLock<Arc<Snapshot>>) {
    // SAFETY: This fresh worker owns its Windows Runtime apartment for its full lifetime.
    if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
        return;
    }
    let mut manager = None;
    let mut cover = CoverCache::default();
    loop {
        if manager.is_none() {
            manager = SessionManager::RequestAsync().ok().and_then(complete);
        }
        let session = manager.as_ref().and_then(select_session);
        let snapshot = session
            .as_ref()
            .and_then(|session| capture(session, &mut cover));
        if snapshot.is_none() {
            cover.clear_track();
        }
        *output.write().unwrap_or_else(|error| error.into_inner()) =
            Arc::new(snapshot.unwrap_or_default());
        match commands.recv_timeout(POLL_INTERVAL) {
            Ok(command) => {
                if let Some(session) = session {
                    command.apply(&session);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(manager);
    // SAFETY: This balances successful RoInitialize after COM objects were dropped.
    unsafe { RoUninitialize() };
}

fn complete<T: RuntimeType>(operation: IAsyncOperation<T>) -> Option<T> {
    let started = Instant::now();
    while operation.Status().ok()? == AsyncStatus::Started {
        if started.elapsed() >= ASYNC_TIMEOUT {
            let _ = operation.Cancel();
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
    operation.GetResults().ok()
}

fn state_from_windows(state: WindowsPlayback) -> PlaybackState {
    match state {
        WindowsPlayback::Playing => PlaybackState::Playing,
        WindowsPlayback::Paused => PlaybackState::Paused,
        _ => PlaybackState::Stopped,
    }
}

fn is_playing(session: &Session) -> bool {
    session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .ok()
        == Some(WindowsPlayback::Playing)
}

fn select_session(manager: &SessionManager) -> Option<Session> {
    let current = manager.GetCurrentSession().ok();
    if current.as_ref().is_some_and(is_playing) {
        return current;
    }
    let playing = manager.GetSessions().ok().and_then(|sessions| {
        (0..sessions.Size().ok()?)
            .filter_map(|index| sessions.GetAt(index).ok())
            .find(is_playing)
    });
    playing.or(current)
}

#[derive(Clone, PartialEq, Eq)]
struct Track {
    source: String,
    title: String,
    artist: String,
    album: String,
}

fn capture(session: &Session, cover: &mut CoverCache) -> Option<Snapshot> {
    let properties = complete(session.TryGetMediaPropertiesAsync().ok()?)?;
    let track = Track {
        source: session.SourceAppUserModelId().ok()?.to_string_lossy(),
        title: properties.Title().ok()?.to_string_lossy(),
        artist: properties
            .Artist()
            .map(|text| text.to_string_lossy())
            .unwrap_or_default(),
        album: properties
            .AlbumTitle()
            .map(|text| text.to_string_lossy())
            .unwrap_or_default(),
    };
    if track.title.trim().is_empty() {
        return None;
    }
    let playback = session.GetPlaybackInfo().ok()?;
    let state = state_from_windows(playback.PlaybackStatus().ok()?);
    let (duration_seconds, position_seconds) = session
        .GetTimelineProperties()
        .ok()
        .and_then(|timeline| {
            let start = timeline.StartTime().ok()?.Duration;
            let end = timeline.EndTime().ok()?.Duration;
            let position = timeline.Position().ok()?.Duration;
            let mut position_seconds = seconds(position.saturating_sub(start)).max(0.0);
            let duration_seconds = seconds(end.saturating_sub(start)).max(0.0);
            if state == PlaybackState::Playing
                && duration_seconds > 0.0
                && let Ok(updated) = timeline.LastUpdatedTime()
                && updated.UniversalTime > 0
                && let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH)
            {
                let rate = playback
                    .PlaybackRate()
                    .and_then(|value| value.Value())
                    .ok()
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .unwrap_or(1.0);
                position_seconds += (now.as_secs_f64() + UNIX_EPOCH_AS_WINDOWS_SECONDS
                    - seconds(updated.UniversalTime))
                .max(0.0)
                    * rate;
            }
            if duration_seconds > 0.0 {
                position_seconds = position_seconds.min(duration_seconds);
            }
            Some((duration_seconds, position_seconds))
        })
        .unwrap_or_default();
    let cover_path = cover.for_track(&track, &properties);
    Some(Snapshot {
        active: true,
        player: display_player(&track.source),
        title: track.title,
        artist: track.artist,
        album: track.album,
        cover: cover_path,
        state,
        duration_seconds,
        position_seconds,
    })
}

fn seconds(ticks: i64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND
}

fn display_player(source: &str) -> String {
    let key = source.to_ascii_lowercase();
    for (prefix, name) in [
        ("naver", "Whale"),
        ("whale", "Whale"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("brave", "Brave"),
        ("firefox", "Firefox"),
        ("spotify", "Spotify"),
    ] {
        if key.starts_with(prefix) {
            return name.into();
        }
    }
    source.into()
}

#[derive(Default)]
struct CoverCache {
    track: Option<Track>,
    directory: Option<PathBuf>,
    current: Option<PathBuf>,
    previous: Option<PathBuf>,
    retry_at: Option<Instant>,
    sequence: u64,
}

impl CoverCache {
    fn for_track(&mut self, track: &Track, properties: &MediaProperties) -> Option<PathBuf> {
        if self.track.as_ref() != Some(track) {
            self.clear_track();
            self.track = Some(track.clone());
        }
        if self.current.is_none() && self.retry_at.is_none_or(|time| Instant::now() >= time) {
            self.current = self.save(properties);
            self.retry_at = Some(Instant::now() + COVER_RETRY);
        }
        self.current.clone()
    }

    fn clear_track(&mut self) {
        self.track = None;
        self.retry_at = None;
        if let Some(current) = self.current.take()
            && let Some(previous) = self.previous.replace(current)
        {
            let _ = fs::remove_file(previous);
        }
    }

    fn save(&mut self, properties: &MediaProperties) -> Option<PathBuf> {
        let thumbnail = properties.Thumbnail().ok()?;
        let stream = complete(thumbnail.OpenReadAsync().ok()?)?;
        let size = stream.Size().ok()?.min(MAX_COVER_BYTES + 1);
        if size == 0 || size > MAX_COVER_BYTES {
            return None;
        }
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        let read = complete(
            reader
                .LoadAsync(size as u32)
                .ok()?
                .cast::<IAsyncOperation<u32>>()
                .ok()?,
        )?;
        if read != size as u32 {
            return None;
        }
        let mut bytes = vec![0; size as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        let extension = if bytes.starts_with(b"\xff\xd8\xff") {
            "jpg"
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "png"
        } else {
            return None;
        };
        let directory = match &self.directory {
            Some(path) => path,
            None => {
                let instant = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_nanos();
                let path = std::env::temp_dir().join(format!(
                    "rainmeter-rust-media-{}-{instant}",
                    std::process::id()
                ));
                fs::create_dir(&path).ok()?;
                self.directory.insert(path)
            }
        };
        self.sequence += 1;
        let path = directory.join(format!("cover-{}.{extension}", self.sequence));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()?;
        if file.write_all(&bytes).is_err() {
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(path)
    }
}

impl Drop for CoverCache {
    fn drop(&mut self) {
        self.clear_track();
        if let Some(path) = self.previous.take() {
            let _ = fs::remove_file(path);
        }
        if let Some(path) = self.directory.take() {
            let _ = fs::remove_dir(path);
        }
    }
}
