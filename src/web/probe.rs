//! Reads what the app needs to know about a clip. The browser's version of
//! `probe.rs`.

use std::path::Path;

use serde::Deserialize;

use super::{
    bridge::{self, Engine},
    clip::{ClipInfo, Colour, Seeking},
    crop::{Crop, MIN_SIDE},
};

/// `Info` in `web/src/messages.ts`, which explains the fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    video_index: usize,
    width: u32,
    height: u32,
    stored_width: u32,
    stored_height: u32,
    crop: Option<Area>,
    square_pixels: bool,
    rotated: bool,
    hdr: bool,
    alpha: bool,
    has_matrix: bool,
    has_primaries: bool,
    fps: f64,
    duration: f64,
    first_frame: f64,
    second_frame: f64,
    last_frame: f64,
    next_to_last_frame: Option<f64>,
    sound: Option<Sound>,
}

#[derive(Deserialize)]
struct Area {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Deserialize)]
struct Sound {
    channels: u32,
}

pub async fn probe(path: &Path) -> Result<ClipInfo, String> {
    let refused = |reason: String| format!("Could not open {}: {reason}", super::file_name(path));
    let json = Engine::probe(&path.to_string_lossy())
        .await
        .map_err(|error| refused(bridge::describe(&error)))?;
    let info: Info = serde_json::from_str(&json.as_string().unwrap_or_default())
        .map_err(|error| refused(error.to_string()))?;
    let (width, height) = (info.width, info.height);
    if width < MIN_SIDE || height < MIN_SIDE {
        return Err(refused(format!(
            "{width}x{height} is smaller than {MIN_SIDE}x{MIN_SIDE}."
        )));
    }
    Ok(ClipInfo {
        path: path.to_path_buf(),
        video_index: info.video_index,
        width,
        height,
        stored_size: (info.stored_width, info.stored_height),
        stored_crop: info.crop.map(|Area { x, y, w, h }| Crop { x, y, w, h }),
        square_pixels: info.square_pixels,
        rotated: info.rotated,
        // Browsers do not tell.
        interlaced: false,
        hdr: info.hdr,
        colour: Colour {
            is_rgb: false,
            has_alpha: info.alpha,
            has_matrix: info.has_matrix,
            wrong_matrix: false,
            has_primaries: info.has_primaries,
        },
        decoder: None,
        fps: info.fps,
        duration: info.duration,
        first_frame: info.first_frame,
        second_frame: info.second_frame,
        last_frame: info.last_frame,
        next_to_last_frame: info.next_to_last_frame,
        has_audio: info.sound.is_some(),
        channels: info
            .sound
            .map(|sound| format!("{} channels", sound.channels)),
        // The page finds every picture by its time and counts from the start of the
        // clip.
        seeking: Seeking::Exact,
        time_offset: 0.0,
        mpv_offset: 0.0,
    })
}
