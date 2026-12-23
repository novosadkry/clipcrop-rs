//! Test clips made with FFmpeg's `testsrc2`, and ways to look at the results.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::{
    clip::{ClipInfo, Colour, Seeking},
    crop::Crop,
    probe::{tool_command, tool_path},
    settings::{Job, Settings},
};

pub const FULL_HD: Crop = crop(0, 0, 1920, 1080);

pub const fn crop(x: u32, y: u32, w: u32, h: u32) -> Crop {
    Crop { x, y, w, h }
}

/// A plain clip of 10 s at 30 fps that does not exist.
pub fn clip_info(width: u32, height: u32) -> ClipInfo {
    ClipInfo {
        path: std::env::temp_dir().join("clip.mp4"),
        video_index: 0,
        width,
        height,
        stored_size: (width, height),
        stored_crop: None,
        square_pixels: true,
        rotated: false,
        interlaced: false,
        hdr: false,
        colour: Colour {
            is_rgb: false,
            has_alpha: false,
            has_matrix: true,
            wrong_matrix: false,
            has_primaries: true,
        },
        decoder: None,
        fps: 30.0,
        duration: 10.0,
        first_frame: 0.0,
        second_frame: 1.0 / 30.0,
        last_frame: 10.0 - 1.0 / 30.0,
        next_to_last_frame: Some(10.0 - 2.0 / 30.0),
        has_audio: true,
        channels: Some("stereo".to_owned()),
        seeking: Seeking::Exact,
        time_offset: 0.0,
        mpv_offset: 0.0,
    }
}

/// A job for a 1080p clip of 10 s that does not exist.
pub fn job(crop: Crop, settings: Settings) -> Job {
    Job {
        clip: clip_info(1920, 1080),
        crop,
        start: 2.0,
        end: 5.0,
        settings,
    }
}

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

    /// Leaves out the tone.
    pub fn silent(mut self) -> Self {
        self.audio = false;
        self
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

    /// Adds encoder options.
    pub fn args(mut self, args: &[&str]) -> Self {
        self.output.extend(args.iter().map(|arg| (*arg).to_owned()));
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

/// What `ffprobe` says about a file.
pub struct StreamInfo {
    pub video: serde_json::Value,
    pub audio_codec: Option<String>,
    /// Number of video frames, by decoding them.
    pub frames: u64,
}

pub fn stream_info(path: &Path) -> StreamInfo {
    let json = run(tool_command(&tool_path("ffprobe"))
        .args(["-v", "error", "-count_frames", "-show_streams"])
        .args(["-of", "json", "-i"])
        .arg(path));
    let mut output: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let mut find = |kind: &str| {
        let streams = output["streams"].as_array_mut().unwrap();
        let index = streams.iter().position(|s| s["codec_type"] == kind)?;
        Some(streams.remove(index))
    };
    let video = find("video").unwrap();
    let audio = find("audio");
    StreamInfo {
        frames: video["nb_read_frames"].as_str().unwrap().parse().unwrap(),
        audio_codec: audio.map(|audio| audio["codec_name"].as_str().unwrap().to_owned()),
        video,
    }
}

/// How similar two videos are, from 0 to 1, comparing frame by frame.
pub fn ssim(a: &Path, b: &Path) -> f64 {
    let filter = "[0:v]settb=1/25,setpts=N,format=yuv420p[a];\
                  [1:v]settb=1/25,setpts=N,format=yuv420p[b];\
                  [a][b]ssim=stats_file=-";
    let output = run(ffmpeg().arg("-i").arg(a).arg("-i").arg(b).args([
        "-filter_complex",
        filter,
        "-f",
        "null",
        "-",
    ]));
    let output = String::from_utf8(output).unwrap();
    let scores: Vec<f64> = output
        .lines()
        .filter_map(|line| line.split("All:").nth(1)?.split(' ').next()?.parse().ok())
        .collect();
    assert!(!scores.is_empty(), "{output}");
    scores.iter().sum::<f64>() / scores.len() as f64
}
