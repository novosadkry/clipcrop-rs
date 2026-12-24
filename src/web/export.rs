//! Exports with the browser's own encoders. The browser's version of `export.rs`.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use serde::{Deserialize, Serialize};

use super::{
    bridge::{self, Engine},
    crop::Crop,
    files,
    settings::{Codec, Container, Job, lower_bitrate},
};

/// GIF stores a frame's length in 1/100 s, and players slow down a frame that
/// lasts only 1/100 s.
const MAX_GIF_FPS: u32 = 50;

/// What the browser can make, in the order of `Container::ALL`, or why that is not
/// known. Empty until it was tried.
static OFFERED: OnceLock<Result<[Vec<Codec>; Container::ALL.len()], String>> = OnceLock::new();

/// The codecs that the export panel offers for a container, the default one first.
pub fn offered(container: Container) -> &'static [Codec] {
    let index = Container::ALL.iter().position(|&other| other == container);
    match (OFFERED.get(), index) {
        (Some(Ok(offered)), Some(index)) => &offered[index],
        _ => &[],
    }
}

/// Why nothing can be exported.
pub fn unavailable() -> Option<&'static str> {
    match OFFERED.get() {
        None => Some("Trying out what this browser can export…"),
        Some(Err(reason)) => Some(reason),
        Some(Ok(offered)) if offered.iter().all(Vec::is_empty) => {
            Some("This browser cannot export videos.")
        }
        Some(Ok(_)) => None,
    }
}

/// Finds out what `offered` returns. A browser's own answer is not always true, so
/// the page encodes a few pictures with everything.
pub async fn try_encoders() {
    let works: Vec<(String, String)> = match Engine::try_encoders().await {
        Ok(json) => json
            .as_string()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        Err(error) => {
            let _ = OFFERED.set(Err(bridge::describe(&error)));
            return;
        }
    };
    let offered = Container::ALL.map(|container| {
        let codecs = container.codecs().iter().copied();
        codecs
            .filter(|&codec| {
                let pair = (container.extension(), name(codec));
                works.iter().any(|(a, b)| (a.as_str(), b.as_str()) == pair)
            })
            .collect()
    });
    // It is only set here, once.
    let _ = OFFERED.set(Ok(offered));
}

/// How the page calls a codec.
fn name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "avc",
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
        Codec::Vp9 => "vp9",
        Codec::ProRes => "prores",
        Codec::Gif => "gif",
    }
}

/// `Order` in `web/src/messages.ts`, which explains the fields.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Order {
    path: String,
    container: &'static str,
    codec: &'static str,
    crop: Area,
    width: u32,
    height: u32,
    start: f64,
    end: f64,
    fps: Option<u32>,
    quality: u32,
    bitrate: Option<f64>,
    sound: bool,
}

#[derive(Serialize)]
struct Area {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn order(job: &Job, bitrate: Option<f64>) -> Order {
    let settings = &job.settings;
    let (width, height) = job.output_size();
    let Crop { x, y, w, h } = job.crop;
    let fps = settings.fps.map_or(job.clip.fps, f64::from);
    let is_too_fast = settings.codec == Codec::Gif && fps > f64::from(MAX_GIF_FPS);
    Order {
        path: job.clip.path.to_string_lossy().into_owned(),
        container: settings.container.extension(),
        codec: name(settings.codec),
        crop: Area { x, y, w, h },
        width,
        height,
        start: job.start,
        end: job.end,
        fps: if is_too_fast {
            Some(MAX_GIF_FPS)
        } else {
            settings.fps
        },
        quality: settings.quality,
        bitrate,
        sound: job.has_audio(),
    }
}

/// How far an export has come.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Progress {
    /// Browsers do not tell what they encode with, so this is always `None`.
    #[serde(skip)]
    pub route: Option<&'static str>,
    /// Video frames written so far.
    pub frames: u64,
    /// From 0 to 1.
    pub fraction: f32,
    /// Times real time.
    pub speed: Option<f32>,
    /// Something the user may want to cancel for.
    pub warning: Option<String>,
    /// The first result was too big, and this is the second try.
    #[serde(skip)]
    pub second_try: bool,
}

/// A finished export.
#[derive(Debug)]
pub struct Saved {
    /// The name of the download.
    pub path: PathBuf,
    pub bytes: u64,
    /// Something the user should know about the file.
    pub warning: Option<String>,
}

impl Saved {
    /// Its size.
    pub fn summary(&self) -> String {
        format!("{:.2} MB", self.bytes as f64 / 1e6)
    }
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Cancelled,
    Error(String),
}

/// What the page says about a file that it made.
#[derive(Deserialize)]
struct Made {
    bytes: f64,
    /// What the encoder was asked for. It can be less than the order says.
    bitrate: Option<f64>,
    /// By which power of the excess to lower that for a smaller file.
    power: f64,
    warning: Option<String>,
}

/// Exports and hands the file to the browser as a download with this name.
pub async fn run(job: &Job, target: &Path, second_try: &Cell<bool>) -> Result<Saved, Failure> {
    let failed = |error: String| Failure::Error(format!("The export failed. {error}"));
    let mut bitrate = job.video_bitrate();
    let made = loop {
        let order = serde_json::to_string(&order(job, bitrate))
            .map_err(|error| failed(error.to_string()))?;
        let answer = Engine::export(&order)
            .await
            .map_err(|error| failed(bridge::describe(&error)))?;
        // Nothing comes back from a cancelled export.
        let answer = answer.as_string().ok_or(Failure::Cancelled)?;
        let mut made: Made =
            serde_json::from_str(&answer).map_err(|error| failed(error.to_string()))?;
        let excess = made.bytes / job.settings.target_bytes().unwrap_or(f64::INFINITY);
        if excess <= 1.0 {
            break made;
        }
        if second_try.replace(true) {
            let warning = "It is larger than you asked for, even after a second try.";
            made.warning = Some(match made.warning {
                Some(other) => format!("{other} {warning}"),
                None => warning.to_owned(),
            });
            break made;
        }
        bitrate = made
            .bitrate
            .map(|rate| lower_bitrate(rate, excess.powf(made.power)));
    };
    files::download(target).map_err(failed)?;
    Ok(Saved {
        path: target.to_path_buf(),
        bytes: made.bytes as u64,
        warning: made.warning,
    })
}
