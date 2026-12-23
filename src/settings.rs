//! What the user chose for an export, and what follows from it. Pure, no UI types.

use std::ops::RangeInclusive;

use super::{
    clip::ClipInfo,
    crop::{Crop, auto_size},
};

/// Below this the picture falls apart, so such an export is blocked.
const MIN_VIDEO_BITRATE: f64 = 100_000.0;
/// More than this is never needed, and encoders refuse much higher ones.
const MAX_VIDEO_BITRATE: f64 = 100_000_000.0;
/// Leaves room for the container and for encoders that overshoot.
const SIZE_MARGIN: f64 = 0.97;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mkv,
    Mov,
    WebM,
    Gif,
}

impl Container {
    pub const ALL: [Self; 5] = [Self::Mp4, Self::Mkv, Self::Mov, Self::WebM, Self::Gif];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mkv => "MKV",
            Self::Mov => "MOV",
            Self::WebM => "WebM",
            Self::Gif => "GIF",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Mov => "mov",
            Self::WebM => "webm",
            Self::Gif => "gif",
        }
    }

    /// The codecs it can hold, the default one first.
    pub fn codecs(self) -> &'static [Codec] {
        match self {
            Self::Mp4 => &[Codec::H264, Codec::Hevc, Codec::Av1],
            Self::Mkv => &[Codec::H264, Codec::Hevc, Codec::Av1, Codec::Vp9],
            Self::Mov => &[Codec::H264, Codec::Hevc, Codec::ProRes],
            Self::WebM => &[Codec::Av1, Codec::Vp9],
            Self::Gif => &[Codec::Gif],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp9,
    ProRes,
    Gif,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
            Self::ProRes => "ProRes",
            Self::Gif => "GIF",
        }
    }

    /// The values of `-cq` and `-crf`, lower is better. `None` if the codec has
    /// no such setting.
    pub fn quality_range(self) -> Option<RangeInclusive<u32>> {
        match self {
            Self::H264 | Self::Hevc => Some(1..=51),
            Self::Av1 | Self::Vp9 => Some(1..=63),
            Self::ProRes | Self::Gif => None,
        }
    }

    fn default_quality(self) -> u32 {
        match self {
            Self::H264 => 21,
            Self::Hevc => 24,
            Self::Av1 => 30,
            Self::Vp9 => 31,
            Self::ProRes | Self::Gif => 0,
        }
    }

    /// Whether an export can aim at a file size.
    pub fn has_target_size(self) -> bool {
        matches!(self, Self::H264 | Self::Hevc | Self::Av1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// The source's size for a zoom, otherwise the crop's.
    Auto,
    /// The other side follows the shape of the crop.
    Height(u32),
    Width(u32),
}

/// What the user chose in the export panel.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub container: Container,
    pub codec: Codec,
    pub quality: u32,
    /// Aim at `megabytes` instead of a quality.
    pub limit_size: bool,
    pub megabytes: f64,
    pub resolution: Resolution,
    /// `None` keeps the source's.
    pub fps: Option<u32>,
    pub mute: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            container: Container::Mp4,
            codec: Codec::H264,
            quality: Codec::H264.default_quality(),
            limit_size: false,
            megabytes: 10.0,
            resolution: Resolution::Auto,
            fps: None,
            mute: false,
        }
    }
}

impl Settings {
    /// Changes the container, and what does not fit into it.
    pub fn set_container(&mut self, container: Container) {
        if container == self.container {
            return;
        }
        if container == Container::Gif {
            self.resolution = Resolution::Width(480);
            self.fps = Some(15);
        } else if self.container == Container::Gif {
            self.resolution = Resolution::Auto;
            self.fps = None;
        }
        self.container = container;
        if !container.codecs().contains(&self.codec) {
            self.set_codec(container.codecs()[0]);
        }
    }

    pub fn set_codec(&mut self, codec: Codec) {
        if codec != self.codec {
            self.codec = codec;
            self.quality = codec.default_quality();
        }
    }

    /// The size limit in bytes, if there is one.
    pub fn target_bytes(&self) -> Option<f64> {
        (self.limit_size && self.codec.has_target_size()).then_some(self.megabytes * 1e6)
    }
}

/// Everything one export needs to know.
#[derive(Debug, Clone)]
pub struct Job {
    pub clip: ClipInfo,
    pub crop: Crop,
    /// Seconds. The end is exclusive.
    pub start: f64,
    pub end: f64,
    pub settings: Settings,
}

impl Job {
    /// The size of the exported picture.
    pub fn output_size(&self) -> (u32, u32) {
        let (width, height) = auto_size(self.crop, self.clip.width, self.clip.height);
        let follow = |side: u32, from: u32, to: u32| {
            let other = f64::from(side) * f64::from(to) / f64::from(from);
            ((other / 2.0).round() as u32 * 2).max(2)
        };
        match self.settings.resolution {
            Resolution::Auto => (width, height),
            Resolution::Height(side) => (follow(side, height, width), side),
            Resolution::Width(side) => (side, follow(side, width, height)),
        }
    }

    pub fn has_audio(&self) -> bool {
        self.clip.has_audio && !self.settings.mute && self.settings.container != Container::Gif
    }

    /// The video bitrate that meets the target size, or `None` without one.
    pub fn video_bitrate(&self) -> Option<f64> {
        let audio = if self.has_audio() { 128_000.0 } else { 0.0 };
        let bytes = self.settings.target_bytes()?;
        let bitrate = bytes * 8.0 * SIZE_MARGIN / (self.end - self.start) - audio;
        Some(bitrate.min(MAX_VIDEO_BITRATE))
    }

    /// Why this cannot be exported.
    pub fn problem(&self) -> Option<&'static str> {
        self.video_bitrate()
            .is_some_and(|bitrate| bitrate < MIN_VIDEO_BITRATE)
            .then_some(
                "That is too small for this much video. \
                 Select a shorter part or allow a larger file.",
            )
    }
}

/// The bitrate for a second try after a file came out `excess` times too big.
pub fn lower_bitrate(bitrate: f64, excess: f64) -> f64 {
    bitrate / excess * SIZE_MARGIN
}

#[cfg(test)]
mod tests {
    use super::super::testing::{FULL_HD, crop, job};
    use super::*;

    #[test]
    fn a_large_target_size_does_not_ask_for_too_much() {
        let mut job = job(FULL_HD, Settings::default());
        job.settings.limit_size = true;
        job.settings.megabytes = 10_000.0;
        assert_eq!(job.video_bitrate(), Some(MAX_VIDEO_BITRATE));
    }

    #[test]
    fn a_target_size_that_is_too_small_is_blocked() {
        let mut job = job(FULL_HD, Settings::default());
        assert_eq!(job.problem(), None);
        job.settings.limit_size = true;
        job.settings.megabytes = 0.08;
        assert!(job.problem().is_some());
        job.settings.mute = true;
        assert_eq!(job.problem(), None);
    }

    #[test]
    fn output_sizes() {
        let size = |crop, resolution| {
            let settings = Settings {
                resolution,
                ..Settings::default()
            };
            job(crop, settings).output_size()
        };
        let zoom = crop(100, 100, 390, 218);
        assert_eq!(size(zoom, Resolution::Auto), (1920, 1080));
        // The shape of a zoom is the source's, not the slightly off crop's.
        assert_eq!(size(zoom, Resolution::Height(720)), (1280, 720));
        let tall = crop(0, 0, 608, 1080);
        assert_eq!(size(tall, Resolution::Auto), (608, 1080));
        assert_eq!(size(tall, Resolution::Height(2160)), (1216, 2160));
        assert_eq!(size(tall, Resolution::Height(480)), (270, 480));
        assert_eq!(size(tall, Resolution::Width(480)), (480, 852));
        assert_eq!(
            size(crop(0, 0, 16, 1080), Resolution::Height(480)),
            (8, 480)
        );
    }

    #[test]
    fn changing_the_container_keeps_the_settings_valid() {
        let mut settings = Settings::default();
        settings.set_codec(Codec::Hevc);
        assert_eq!(settings.quality, 24);
        settings.quality = 18;
        settings.set_container(Container::Mov);
        assert_eq!((settings.codec, settings.quality), (Codec::Hevc, 18));
        settings.set_container(Container::Gif);
        assert_eq!(settings.codec, Codec::Gif);
        assert_eq!(settings.resolution, Resolution::Width(480));
        assert_eq!(settings.fps, Some(15));
        settings.set_container(Container::WebM);
        assert_eq!((settings.codec, settings.quality), (Codec::Av1, 30));
        assert_eq!(settings.resolution, Resolution::Auto);
        assert_eq!(settings.fps, None);
    }
}
