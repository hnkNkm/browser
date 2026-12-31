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

    /// Whether this backend can play Media Source Extensions streams.
    ///
    /// MSE playback on macOS is built on AVFoundation H.264/AAC playback of
    /// fragmented MP4 served through an internal HLS playlist. Only claim
    /// support when the platform can actually decode those codecs.
    pub fn mse_supported(&self) -> bool {
        self.mp4 && self.h264
    }

    /// Real codec validation for `MediaSource.isTypeSupported()` /
    /// `addSourceBuffer()`.
    ///
    /// Accepts only fragmented MP4 layouts this backend actually plays:
    /// H.264 (`avc1.*` / `avc3.*`) in `video/mp4`, AAC (`mp4a.40.*`) in
    /// `audio/mp4`, and a combined `video/mp4` MIME with one H.264 and one
    /// AAC codec. WebM/VP9/AV1/Opus/unknown codecs and missing `codecs`
    /// parameters are rejected.
    pub fn is_mse_type_supported(&self, media_type: &str) -> bool {
        if !self.mse_supported() {
            return false;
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
        if codecs.is_empty() {
            return false;
        }
        let video_codec = |codec: &str| -> bool {
            if let Some(rest) = codec
                .strip_prefix("avc1.")
                .or_else(|| codec.strip_prefix("avc3."))
            {
                (2..=8).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_hexdigit())
            } else {
                false
            }
        };
        let audio_codec = |codec: &str| -> bool {
            let Some(rest) = codec.strip_prefix("mp4a.40.") else {
                return false;
            };
            (1..=4).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_hexdigit())
        };
        match mime.as_str() {
            "video/mp4" => {
                if !(self.mp4 && self.h264) {
                    return false;
                }
                let mut video_count = 0usize;
                let mut audio_count = 0usize;
                for codec in &codecs {
                    if video_codec(codec) {
                        video_count += 1;
                    } else if audio_codec(codec) && self.aac {
                        audio_count += 1;
                    } else {
                        return false;
                    }
                }
                video_count == 1 && audio_count <= 1
            }
            "audio/mp4" => {
                if !(self.mp4 && self.aac) {
                    return false;
                }
                codecs.len() == 1 && audio_codec(&codecs[0])
            }
            _ => false,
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

/// Role of an MSE SourceBuffer in the internal HLS presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MseStreamKind {
    /// A single fMP4 stream carrying both video and audio tracks.
    Muxed,
    /// Video-only track.
    Video,
    /// Audio-only track.
    Audio,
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
    /// Create/replace the MSE player for a media element. The platform waits
    /// for the first media fragment before creating the AVPlayer item so the
    /// internal HLS playlist is never empty.
    MseLoad {
        kind: MediaKind,
        volume: f32,
        muted: bool,
        looped: bool,
        rate: f32,
    },
    /// Initialize (or replace) the fMP4 init segment for one SourceBuffer
    /// stream role.
    MseInit {
        stream: MseStreamKind,
        data: Vec<u8>,
        has_video: bool,
        has_audio: bool,
        codecs: String,
    },
    /// Append one fragmented MP4 media segment (moof + mdat) to a stream.
    MseAppend {
        stream: MseStreamKind,
        data: Vec<u8>,
        start_ms: u64,
        duration_ms: u64,
    },
    /// End of stream: append `#EXT-X-ENDLIST` to the HLS playlists.
    MseEnd {
        error: Option<String>,
    },
    /// Remove media segments overlapping `[start_ms, end_ms]` from a stream.
    MseRemove {
        stream: MseStreamKind,
        start_ms: u64,
        end_ms: u64,
    },
    Destroy,
}

impl MediaCommand {
    /// Short variant name for diagnostics/logging without payload bytes.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Load { .. } => "Load",
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::Seek { .. } => "Seek",
            Self::SetVolume { .. } => "SetVolume",
            Self::SetMuted { .. } => "SetMuted",
            Self::SetLoop { .. } => "SetLoop",
            Self::SetRate { .. } => "SetRate",
            Self::MseLoad { .. } => "MseLoad",
            Self::MseInit { .. } => "MseInit",
            Self::MseAppend { .. } => "MseAppend",
            Self::MseEnd { .. } => "MseEnd",
            Self::MseRemove { .. } => "MseRemove",
            Self::Destroy => "Destroy",
        }
    }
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
    /// The item duration changed (HLS playlist grew or finalized).
    DurationChanged { duration_ms: u64 },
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
    fn mse_type_support_accepts_only_h264_aac_fmp4() {
        let caps = MediaCapabilities::AVFOUNDATION;
        for supported in [
            "video/mp4; codecs=\"avc1.42E01E\"",
            "video/mp4; codecs=\"avc3.640028\"",
            "video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"",
            "video/mp4; codecs=avc1.64001f,mp4a.40.5",
            "VIDEO/MP4; CODECS=\"AVC1.4D401F, MP4A.40.2\"",
            "audio/mp4; codecs=\"mp4a.40.2\"",
            "audio/mp4; codecs=mp4a.40.29",
        ] {
            assert!(caps.is_mse_type_supported(supported), "type {supported:?}");
        }
        for unsupported in [
            "video/mp4",
            "audio/mp4",
            "video/mp4; codecs=\"\"",
            "video/mp4; codecs=\"avc1\"",
            "video/mp4; codecs=\"avc1.zzzzzz\"",
            "video/mp4; codecs=\"av01.0.04M.08\"",
            "video/mp4; codecs=\"vp09.00.10.08\"",
            "video/mp4; codecs=\"hvc1.1.6.L93.B0\"",
            "video/mp4; codecs=\"avc1.42E01E, av01.0.04M.08\"",
            "video/mp4; codecs=\"avc1.42E01E, opus\"",
            "video/mp4; codecs=\"avc1.42E01E, mp4a.67\"",
            "video/mp4; codecs=\"mp4a.40.2\"",
            "audio/mp4; codecs=\"avc1.42E01E\"",
            "audio/mp4; codecs=\"opus\"",
            "audio/mp4; codecs=\"mp4a.40.2, mp4a.40.5\"",
            "audio/mp4; codecs=\"mp4a.67\"",
            "video/webm; codecs=\"vp9\"",
            "video/webm; codecs=\"vp9, opus\"",
            "audio/webm; codecs=\"opus\"",
            "video/ogg; codecs=\"theora\"",
            "application/dash+xml",
            "",
        ] {
            assert!(
                !caps.is_mse_type_supported(unsupported),
                "type {unsupported:?}"
            );
        }
        assert!(
            !MediaCapabilities::NONE.is_mse_type_supported("video/mp4; codecs=\"avc1.42E01E\"")
        );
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
