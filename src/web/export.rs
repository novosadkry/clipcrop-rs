//! Exports with the browser's own encoders. The browser's version of `export.rs`.

use std::path::PathBuf;

use super::settings::{Codec, Container};

/// The codecs that the export panel offers for a container, the default one first.
pub fn offered(_container: Container) -> &'static [Codec] {
    &[]
}

/// How far an export has come.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Progress {
    /// Browsers do not tell what they encode with, so this is always `None`.
    pub route: Option<&'static str>,
    /// Video frames written so far.
    pub frames: u64,
    /// From 0 to 1.
    pub fraction: f32,
    /// Times real time.
    pub speed: Option<f32>,
    /// The first result was too big, and this is the second try.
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
