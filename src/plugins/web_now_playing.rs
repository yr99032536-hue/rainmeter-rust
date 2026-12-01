use crate::media_session::{MediaSession, PlaybackState, Snapshot};
use std::path::{Path, PathBuf};

enum PlayerType {
    Status,
    Player,
    Title,
    Artist,
    Album,
    Cover,
    Position,
    Duration,
    Remaining,
    Progress,
    Volume,
    State,
    IsNative,
    Unavailable,
}

pub(super) struct Measure {
    media: MediaSession,
    player_type: PlayerType,
    default_cover: Option<PathBuf>,
}

impl Measure {
    pub(super) fn new(player_type: &str, default_cover: &str, folder: &Path) -> Self {
        let player_type = match player_type.trim().to_ascii_lowercase().as_str() {
            "status" => PlayerType::Status,
            "player" => PlayerType::Player,
            "title" | "" => PlayerType::Title,
            "artist" => PlayerType::Artist,
            "album" => PlayerType::Album,
            "cover" => PlayerType::Cover,
            "position" => PlayerType::Position,
            "duration" => PlayerType::Duration,
            "remaining" => PlayerType::Remaining,
            "progress" => PlayerType::Progress,
            "volume" => PlayerType::Volume,
            "state" => PlayerType::State,
            "isnative" => PlayerType::IsNative,
            _ => PlayerType::Unavailable,
        };
        Self {
            media: MediaSession::new(),
            default_cover: (!default_cover.is_empty()).then(|| folder.join(default_cover)),
            player_type,
        }
    }

    pub(super) fn max(&self) -> f64 {
        match self.player_type {
            PlayerType::Progress | PlayerType::Volume => 100.0,
            _ => 0.0,
        }
    }

    pub(super) fn update(&self) -> (f64, Option<String>) {
        self.player_type
            .read(&self.media.snapshot(), self.default_cover.as_deref())
    }

    pub(super) fn execute(&mut self, command: &str) {
        self.media.execute(command);
    }
}

impl PlayerType {
    fn read(&self, media: &Snapshot, default_cover: Option<&Path>) -> (f64, Option<String>) {
        let position = media.position_seconds;
        let duration = media.duration_seconds;
        match self {
            Self::Status | Self::IsNative => integer(u32::from(media.active)),
            Self::Player => text(media.player.clone()),
            Self::Title => text(media.title.clone()),
            Self::Artist => text(media.artist.clone()),
            Self::Album => text(media.album.clone()),
            Self::Cover => text(
                media
                    .cover
                    .as_deref()
                    .or(default_cover)
                    .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            ),
            Self::Position => timestamp(position, false),
            Self::Duration => timestamp(duration, false),
            Self::Remaining => timestamp((duration - position).max(0.0), true),
            Self::Progress => (
                if duration > 0.0 {
                    (100.0 * position / duration).clamp(0.0, 100.0)
                } else {
                    0.0
                },
                None,
            ),
            Self::Volume => text(String::new()),
            Self::State => integer(match media.state {
                PlaybackState::Stopped => 0,
                PlaybackState::Playing => 1,
                PlaybackState::Paused => 2,
            }),
            Self::Unavailable => text(String::new()),
        }
    }
}

fn integer(value: u32) -> (f64, Option<String>) {
    (value.into(), Some(value.to_string()))
}

fn text(value: String) -> (f64, Option<String>) {
    (0.0, Some(value))
}

fn timestamp(seconds: f64, pad_minutes: bool) -> (f64, Option<String>) {
    let elapsed = seconds as u64;
    let minutes = elapsed / 60;
    let remainder = elapsed % 60;
    let text = if minutes >= 60 {
        format!("{}:{:02}:{remainder:02}", minutes / 60, minutes % 60)
    } else if pad_minutes {
        format!("{minutes:02}:{remainder:02}")
    } else {
        format!("{minutes}:{remainder:02}")
    };
    (seconds, Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_rainmeter_playing_and_time_samples() {
        let media = Snapshot {
            state: PlaybackState::Playing,
            active: true,
            position_seconds: 73.0,
            duration_seconds: 146.0,
            ..Snapshot::default()
        };
        assert_eq!(PlayerType::State.read(&media, None), integer(1));
        assert_eq!(PlayerType::Status.read(&media, None), integer(1));
        assert_eq!(
            PlayerType::Position.read(&media, None),
            (73.0, Some("1:13".into()))
        );
        assert_eq!(
            PlayerType::Remaining.read(&media, None),
            (73.0, Some("01:13".into()))
        );
        assert_eq!(PlayerType::Progress.read(&media, None), (50.0, None));
        assert_eq!(
            PlayerType::Cover.read(&media, Some(Path::new("fallback.png"))),
            text("fallback.png".into())
        );
    }
}
