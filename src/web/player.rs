//! Plays a clip with the browser's own decoders. The browser's version of
//! `player.rs`.

use eframe::egui;

use super::{clip::ClipInfo, selection::Seek};

/// What the player last reported.
#[derive(Debug, Clone)]
pub struct Playback {
    /// Seconds from the start of the clip.
    pub position: f64,
    pub paused: bool,
    /// Browsers do not tell which decoder they use, so this is always empty.
    pub hwdec: String,
}

/// Sends requests to the player and knows what it last reported.
pub struct Controls;

impl Controls {
    pub fn playback(&self) -> Playback {
        Playback {
            position: 0.0,
            paused: true,
            hwdec: String::new(),
        }
    }

    /// Returns an error once, so that dismissing it is final.
    pub fn take_error(&self) -> Option<String> {
        None
    }

    pub fn set_paused(&self, _paused: bool) {}

    pub fn seek(&self, _seconds: f64, _precision: Seek) {}

    /// Loops between two times. `end` is exclusive.
    pub fn set_loop(&self, _start: f64, _end: f64) {}

    /// Shows the next or previous frame and pauses. `repeat` is for a held key.
    pub fn step(&self, _forward: bool, _repeat: bool) {}
}

/// The one player of the page.
pub struct Player {
    pub controls: Controls,
}

impl Player {
    pub fn new(_context: &eframe::CreationContext<'_>) -> Result<Self, String> {
        Ok(Self { controls: Controls })
    }

    /// The texture that holds the current frame, top row first.
    pub fn texture_id(&mut self, _frame: &mut eframe::Frame) -> egui::TextureId {
        egui::TextureId::default()
    }

    /// Replaces the clip and plays it.
    pub fn load(&mut self, _clip: &ClipInfo) -> Result<(), String> {
        Err("ClipCrop cannot play videos in a browser yet.".to_owned())
    }

    /// Draws a new frame into the texture if there is one. Returns whether it drew.
    pub fn render(&mut self) -> Result<bool, String> {
        Ok(false)
    }

    pub fn shut_down(&mut self) {}
}
