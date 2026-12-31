//! Engine/OS-independent media types shared across the crate boundary.
//!
//! `browser-common` never touches AVFoundation or any other OS media API. It
//! only carries plain data: what the platform media service can decode
//! ([`MediaCapabilities`]), the commands the engine sends to it
//! ([`MediaCommand`]) and the events it reports back ([`MediaEventKind`]).
//! See `docs/adr/0009-media-playback.md`.

use serde::{Deserialize, Serialize};

/// Whether a media element is a video or audio element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaKind {
    Video,
    Audio,
}

/// Codec/container capabilities of the platform media backend.
///
/// The engine never guesses support: `canPlayType()` and source selection are
/// driven by the values reported from `browser-platform`. Unsupported
/// containers/codecs (WebM/VP9/AV1, Ogg, DRM) always return `""`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MediaCapabilities {
    /// ISO BMFF (MP4/M4A/MOV) demuxing via the platform backend.
    pub mp4: bool,
    /// H.264/AVC video decoding.
    pub h264: bool,
    /// AAC audio decoding.
    pub aac: bool,
    /// HLS (`.m3u8`) playback.
    pub hls: bool,
    /// MP3 audio decoding.
    pub mp3: bool,
}

impl MediaCapabilities {
    /// No media backend (headless / unsupported platforms).
    pub const NONE: Self = Self {
        mp4: false,
        h264: false,
        aac: false,
        hls: false,
        mp3: false,
    };

    /// AVFoundation on macOS: H.264/AAC in MP4, HLS and MP3 audio.
    pub const AVFOUNDATION: Self = Self {
        mp4: true,
        h264: true,
        aac: true,
        hls: true,
        mp3: true,
    };

    /// Whether any media playback is supported at all.
    pub fn any(&self) -> bool {
        self.mp4 || self.hls || self.mp3
    }

    /// HTML `canPlayType()` result (`""`, `"maybe"`, or `"probably"`).
    pub fn can_play_type(&self, media_type: &str) -> &'static str {
        if !self.any() {
            return "";
        }
        let mut parts = media_type.split(';');
        let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let mut codecs: Vec<String> = Vec::new();
        for part in parts {
            let part = part.trim();
            if part.len() >= 7 && part[..7].eq_ignore_ascii_case("codecs=") {
                let raw = part[7..].trim().trim_matches(|c| c == '"' || c == '\'');
                for codec in raw.split(',') {
                    let codec = codec.trim().to_ascii_lowercase();
                    if !codec.is_empty() {
                        codecs.push(codec);
                    }
                }
            }
        }
        let codec_supported = |codec: &str| -> bool {
            if codec.starts_with("avc1") || codec.starts_with("avc3") {
                self.mp4 && self.h264
            } else if codec.starts_with("mp4a") {
                self.mp4 && self.aac
            } else {
                false
            }
        };
        let codec_result = if codecs.is_empty() {
            "maybe"
        } else if codecs.iter().all(|codec| codec_supported(codec)) {
            "probably"
        } else {
            ""
        };
        match mime.as_str() {
            "video/mp4" | "video/x-m4v" | "video/quicktime" => {
                if !(self.mp4 && self.h264) {
                    ""
                } else {
                    codec_result
                }
            }
            "audio/mp4" | "audio/x-m4a" | "audio/m4a" | "audio/aac" | "audio/x-aac" => {
                if !(self.mp4 && self.aac) {
                    ""
                } else {
                    codec_result
                }
            }
            "audio/mpeg" | "audio/mp3" => {
                if self.mp3 && (codecs.is_empty() || codecs.iter().all(|codec| codec == "mp3")) {
                    "maybe"
                } else {
                    ""
                }
            }
            "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl" => {
                let codecs_ok = codecs.is_empty()
                    || codecs
                        .iter()
                        .all(|codec| codec.starts_with("avc1") || codec.starts_with("mp4a"));
                if self.hls && codecs_ok { "maybe" } else { "" }
            }
            _ => "",
        }
    }

    /// Classify a media URL path by file extension.
    ///
    /// Returns `Some(true)` for clearly supported containers, `Some(false)`
    /// for clearly unsupported ones (WebM/Ogg/MKV/...), and `None` when the
    /// extension is unknown (the platform backend sniffs the resource).
    pub fn supports_path(&self, path: &str) -> Option<bool> {
        let file = path.rsplit('/').next().unwrap_or(path);
        let file = file.split(['?', '#']).next().unwrap_or(file);
        let ext = file
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())?;
        match ext.as_str() {
            "mp4" | "m4v" | "mov" => Some(self.mp4 && self.h264),
            "m4a" | "aac" => Some(self.mp4 && self.aac),
            "mp3" => Some(self.mp3),
            "m3u8" => Some(self.hls),
            "webm" | "weba" | "ogv" | "ogg" | "oga" | "opus" | "mkv" | "avi" | "flv" | "wmv"
            | "3gp" => Some(false),
            _ => None,
        }
    }
}

/// Commands sent from a tab engine worker to the main-thread media service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MediaCommand {
    /// Create/replace the platform player for a media element.
    Load {
        url: String,
        kind: MediaKind,
        volume: f32,
        muted: bool,
        looped: bool,
        rate: f32,
    },
    Play,
    Pause,
    /// Seek to an absolute position in milliseconds.
    Seek {
        time_ms: u64,
    },
    SetVolume {
        volume: f32,
    },
    SetMuted {
        muted: bool,
    },
    SetLoop {
        looped: bool,
    },
    SetRate {
        rate: f32,
    },
    Destroy,
}

/// Events reported by the platform media service to a tab engine worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MediaEventKind {
    /// The item became ready: metadata and intrinsic video size are known.
    Ready {
        duration_ms: u64,
        width: u32,
        height: u32,
    },
    /// Playback actually started (AVPlayer rate became non-zero).
    Playing,
    /// Playback position progressed (throttled to ~4 Hz by the service).
    TimeUpdate { time_ms: u64 },
    /// A seek completed.
    Seeked { time_ms: u64 },
    /// Playback reached the end (looping items never emit this).
    Ended,
    /// The item failed to load/decode (`MediaError.code`).
    Error { code: u16, message: String },
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn none_capabilities_reject_everything() {
        let caps = MediaCapabilities::NONE;
        assert_eq!(caps.can_play_type("video/mp4"), "");
        assert_eq!(caps.can_play_type("audio/mpeg"), "");
        assert_eq!(caps.can_play_type("application/vnd.apple.mpegurl"), "");
        assert_eq!(caps.supports_path("movie.mp4"), Some(false));
        assert!(!caps.any());
    }

    #[test]
    fn avfoundation_capabilities_cover_mp4_h264_aac_hls() {
        let caps = MediaCapabilities::AVFOUNDATION;
        assert_eq!(caps.can_play_type("video/mp4"), "maybe");
        assert_eq!(
            caps.can_play_type("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\""),
            "probably"
        );
        assert_eq!(
            caps.can_play_type("video/mp4; codecs=avc1.64001F"),
            "probably"
        );
        assert_eq!(
            caps.can_play_type("audio/mp4; codecs=\"mp4a.40.2\""),
            "probably"
        );
        assert_eq!(caps.can_play_type("audio/mp4"), "maybe");
        assert_eq!(caps.can_play_type("audio/aac"), "maybe");
        assert_eq!(caps.can_play_type("audio/mpeg"), "maybe");
        assert_eq!(caps.can_play_type("application/vnd.apple.mpegurl"), "maybe");
        assert_eq!(caps.can_play_type("application/x-mpegURL"), "maybe");
        assert_eq!(
            caps.can_play_type("VIDEO/MP4; CODECS=\"AVC1.4D401F\""),
            "probably"
        );
    }

    #[test]
    fn avfoundation_capabilities_reject_webm_vp9_av1_and_unknown_codecs() {
        let caps = MediaCapabilities::AVFOUNDATION;
        for unsupported in [
            "video/webm",
            "video/webm; codecs=\"vp9, opus\"",
            "video/webm; codecs=\"vp8\"",
            "audio/webm",
            "video/ogg",
            "audio/ogg",
            "video/mp4; codecs=\"av01.0.04M.08\"",
            "video/mp4; codecs=\"vp09.00.10.08\"",
            "video/mp4; codecs=\"avc1.42E01E, av01.0.04M.08\"",
            "audio/mp4; codecs=\"opus\"",
            "audio/mp4; codecs=\"vorbis\"",
            "video/mp4; codecs=\"hvc1.1.6.L93.B0\"",
            "audio/flac",
            "application/dash+xml",
            "",
            "not a mime type",
        ] {
            assert_eq!(caps.can_play_type(unsupported), "", "type {unsupported:?}");
        }
    }

    #[test]
    fn supports_path_classifies_known_extensions() {
        let caps = MediaCapabilities::AVFOUNDATION;
        assert_eq!(
            caps.supports_path("https://example.test/a/movie.mp4"),
            Some(true)
        );
        assert_eq!(caps.supports_path("/tmp/clip.MOV?x=1"), Some(true));
        assert_eq!(
            caps.supports_path("https://example.test/a.m3u8"),
            Some(true)
        );
        assert_eq!(
            caps.supports_path("https://example.test/a.webm"),
            Some(false)
        );
        assert_eq!(
            caps.supports_path("https://example.test/a.ogv"),
            Some(false)
        );
        assert_eq!(caps.supports_path("https://example.test/video"), None);
        assert_eq!(
            caps.supports_path("https://example.test/video.mp4?token=abc"),
            Some(true)
        );
        assert_eq!(
            caps.supports_path("https://example.test/video.webm#frag"),
            Some(false)
        );
    }
}
