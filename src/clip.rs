//! What the app knows about a clip.

use std::path::PathBuf;

use super::crop::Crop;

/// What the rest of the app needs to know about a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipInfo {
    /// Absolute path of the file.
    pub path: PathBuf,
    /// Position among the file's video streams, for `-map 0:v:N`. Not 0 only
    /// when cover art comes before the video.
    pub video_index: usize,
    /// Display width: after the file's own crop, rotation and pixel aspect
    /// ratio.
    pub width: u32,
    /// Display height, likewise.
    pub height: u32,
    /// Size of the stored picture, before all of that.
    pub stored_size: (u32, u32),
    /// The part of the stored picture that players show, if the file asks for a
    /// crop. In stored pixels.
    pub stored_crop: Option<Crop>,
    pub square_pixels: bool,
    /// The file asks players to rotate or mirror the stored picture.
    pub rotated: bool,
    pub interlaced: bool,
    /// PQ or HLG transfer.
    pub hdr: bool,
    pub colour: Colour,
    /// The decoder that reads the transparency, when FFmpeg's usual one drops it.
    pub decoder: Option<&'static str>,
    pub fps: f64,
    /// Seconds.
    pub duration: f64,
    /// When the first frame is shown. Audio may start a little earlier.
    pub first_frame: f64,
    /// When the second frame is shown.
    pub second_frame: f64,
    /// When the last frame is shown and the one before it, if there is one. Audio
    /// may go on for longer.
    pub last_frame: f64,
    pub next_to_last_frame: Option<f64>,
    pub has_audio: bool,
    /// The first audio track's channels, such as `stereo`.
    pub channels: Option<String>,
    pub seeking: Seeking,
    /// What to add to a time in the preview to get FFmpeg's time.
    pub time_offset: f64,
    /// What to add to it to get mpv's time.
    pub mpv_offset: f64,
}

/// How to reach a point in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))] // Browsers do not need the others.
pub enum Seeking {
    Exact,
    /// A seek may land after the keyframe it needs, so seek further back. MPEG
    /// transport and program streams and FLV.
    Loose,
    /// The file does not say when a frame is shown, only decoding from the start
    /// tells. AVI with reordered frames.
    FromStart,
}

/// What the file says about its colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour {
    /// Stored as RGB, not as YUV.
    pub is_rgb: bool,
    pub has_alpha: bool,
    /// States how YUV becomes RGB. If not, players guess by the size.
    pub has_matrix: bool,
    /// Stored as YUV, but the file calls it RGB. Players ignore that, and some
    /// encoders refuse it.
    pub wrong_matrix: bool,
    pub has_primaries: bool,
}
