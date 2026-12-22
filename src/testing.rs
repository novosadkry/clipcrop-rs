//! Test clips made with FFmpeg's `testsrc2`, and ways to look at the results.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::probe::{tool_command, tool_path};

/// An empty folder for one test, under Cargo's build folder.
pub fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::current_exe()
        .unwrap()
        .with_file_name("clipcrop-tests")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs a command and returns its stdout. Panics with its stderr on failure.
pub fn run(command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// An `ffmpeg` command that prints only errors.
pub fn ffmpeg() -> Command {
    let mut command = tool_command(&tool_path("ffmpeg"));
    command.args(["-y", "-v", "error"]);
    command
}

/// Describes a clip to generate: H.264 at 30 fps with a tone, unless told
/// otherwise.
pub struct Clip {
    source: String,
    seconds: f64,
    audio: bool,
    output: Vec<String>,
}

impl Clip {
    pub fn new(width: u32, height: u32) -> Self {
        Self::from_source(&format!("testsrc2=size={width}x{height}:rate=30"))
    }

    /// Uses any lavfi source as the picture.
    pub fn from_source(source: &str) -> Self {
        Self {
            source: source.to_owned(),
            seconds: 2.0,
            audio: true,
            output: ["-c:v", "libx264", "-preset", "ultrafast", "-crf", "10"]
                .into_iter()
                .chain(["-pix_fmt", "yuv420p", "-c:a", "aac"])
                .map(str::to_owned)
                .collect(),
        }
    }

    pub fn seconds(mut self, seconds: f64) -> Self {
        self.seconds = seconds;
        self
    }

    /// Replaces the encoder options.
    pub fn output(mut self, args: &[&str]) -> Self {
        self.output = args.iter().map(|arg| (*arg).to_owned()).collect();
        self
    }

    pub fn create(&self, dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let mut command = ffmpeg();
        command.args(["-f", "lavfi", "-i", &self.source]);
        if self.audio {
            command.args(["-f", "lavfi", "-i", "sine=frequency=440"]);
        }
        run(command
            .args(["-t", &self.seconds.to_string()])
            .args(&self.output)
            .arg(&path));
        path
    }

    pub fn audio_only(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        run(ffmpeg()
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .arg(&path));
        path
    }
}
