//! Finds FFmpeg's tools and turns `ffprobe` output into a [`ClipInfo`].

use std::{
    ffi::OsString,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::Deserialize;

use super::crop::MIN_SIDE;

/// What the rest of the app needs to know about a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipInfo {
    /// Absolute path of the file.
    pub path: PathBuf,
    /// Position among the file's video streams, for `-map 0:v:N`. Not 0 only
    /// when cover art comes before the video.
    pub video_index: usize,
    /// Display width: after rotation and pixel aspect ratio.
    pub width: u32,
    /// Display height: after rotation and pixel aspect ratio.
    pub height: u32,
    pub square_pixels: bool,
    /// The file asks players to rotate or mirror the stored picture.
    pub rotated: bool,
    pub interlaced: bool,
    /// PQ or HLG transfer.
    pub hdr: bool,
    pub fps: f64,
    /// Seconds.
    pub duration: f64,
    /// When the first frame is shown. Audio may start a little earlier.
    pub first_frame: f64,
    pub has_audio: bool,
    /// Set for MPEG transport and program streams and for FLV, where a seek may
    /// land after the keyframe it needs. Holds the timestamp the file starts at.
    pub loose_seek: Option<f64>,
}

#[derive(Deserialize)]
struct Output {
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    format: FormatEntry,
}

#[derive(Deserialize, Default)]
struct FormatEntry {
    format_name: Option<String>,
    duration: Option<String>,
    start_time: Option<String>,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: Option<String>,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    sample_aspect_ratio: Option<String>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    field_order: Option<String>,
    color_transfer: Option<String>,
    start_time: Option<String>,
    duration: Option<String>,
    #[serde(default)]
    disposition: Disposition,
    #[serde(default)]
    side_data_list: Vec<SideData>,
}

#[derive(Deserialize, Default)]
struct Disposition {
    #[serde(default)]
    attached_pic: u8,
}

#[derive(Deserialize)]
struct SideData {
    displaymatrix: Option<String>,
    rotation: Option<f64>,
}

/// Finds `ffmpeg` or `ffprobe`: next to the executable, then in
/// `CLIPCROP_FFMPEG_DIR`, then on `PATH`.
pub fn tool_path(name: &str) -> PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&file)));
    let configured = std::env::var_os("CLIPCROP_FFMPEG_DIR").map(|dir| Path::new(&dir).join(&file));
    [beside_exe, configured]
        .into_iter()
        .flatten()
        .find(|path| path.is_file())
        // A bare name makes the system search `PATH`.
        .unwrap_or_else(|| file.into())
}

/// A command for one of FFmpeg's tools that opens no console window.
pub fn tool_command(tool: &Path) -> Command {
    let mut command = Command::new(tool);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Explains why a tool could not be started.
pub fn start_error(tool: &Path, error: &std::io::Error) -> String {
    let name = tool.file_name().unwrap_or(tool.as_os_str()).display();
    if error.kind() == std::io::ErrorKind::NotFound {
        format!(
            "{name} was not found. Put it next to ClipCrop, set CLIPCROP_FFMPEG_DIR, \
             or add it to PATH."
        )
    } else {
        format!("Could not start {name}: {error}")
    }
}

/// Reads a clip's properties. Blocks, so call it from its own thread.
pub fn probe(path: &Path) -> Result<ClipInfo, String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let name = path.file_name().unwrap_or_default().display().to_string();
    let tool = tool_path("ffprobe");
    let output = tool_command(&tool)
        .args(["-v", "error", "-show_streams", "-show_format"])
        .args(["-of", "json", "-i"])
        .arg(&path)
        .output()
        .map_err(|error| start_error(&tool, &error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().last().unwrap_or("unknown error");
        return Err(format!("Could not read {name}: {reason}"));
    }

    let (mut clip, start_time) =
        parse(&path, &output.stdout).map_err(|error| format!("Could not open {name}: {error}"))?;
    if clip.duration <= 0.0 {
        // Recordings that were never finalised, such as a browser's WebM,
        // carry no duration.
        clip.duration = scan_duration(&tool, &clip, start_time)
            .ok_or_else(|| format!("Could not find out how long {name} is."))?;
    }
    Ok(clip)
}

/// Parses `ffprobe -of json`. Returns the clip, with a duration of 0 if the
/// file states none, and the time its timestamps start at.
fn parse(path: &Path, json: &[u8]) -> Result<(ClipInfo, f64), String> {
    let output: Output = serde_json::from_slice(json).map_err(|error| error.to_string())?;
    let is = |stream: &Stream, kind| stream.codec_type.as_deref() == Some(kind);
    let (video_index, video) = output
        .streams
        .iter()
        .filter(|stream| is(stream, "video"))
        .enumerate()
        .find(|(_, stream)| stream.disposition.attached_pic == 0)
        .ok_or("it has no video.")?;

    let sar = video
        .sample_aspect_ratio
        .as_deref()
        .and_then(|text| parse_ratio(text, ':'))
        .unwrap_or(1.0);
    let square_pixels = (sar - 1.0).abs() < 1e-6;
    let (mut width, mut height) = if square_pixels {
        (video.width, video.height)
    } else if sar > 1.0 {
        // Stretch the short side, as mpv does, so that no detail is lost.
        (nearest_even(f64::from(video.width) * sar), video.height)
    } else {
        (video.width, nearest_even(f64::from(video.height) / sar))
    };

    let rotation = video
        .side_data_list
        .iter()
        .find_map(|data| data.rotation)
        .unwrap_or(0.0);
    let rotated = rotation != 0.0
        || video
            .side_data_list
            .iter()
            .filter_map(|data| data.displaymatrix.as_deref())
            .any(|matrix| !is_identity(matrix));
    if (rotation.abs() - 90.0).abs() < 1.0 || (rotation.abs() - 270.0).abs() < 1.0 {
        std::mem::swap(&mut width, &mut height);
    }
    if width < MIN_SIDE || height < MIN_SIDE {
        return Err(format!(
            "{width}x{height} is smaller than {MIN_SIDE}x{MIN_SIDE}."
        ));
    }

    let seconds = |text: &Option<String>| text.as_deref().and_then(|text| text.parse::<f64>().ok());
    let fps = [&video.avg_frame_rate, &video.r_frame_rate]
        .into_iter()
        .filter_map(|text| parse_ratio(text.as_deref()?, '/'))
        .next()
        .unwrap_or(25.0);

    let start_time = seconds(&output.format.start_time).unwrap_or(0.0);
    let clip = ClipInfo {
        path: path.to_path_buf(),
        video_index,
        width,
        height,
        square_pixels,
        rotated,
        interlaced: matches!(
            video.field_order.as_deref(),
            Some("tt" | "bb" | "tb" | "bt")
        ),
        hdr: matches!(
            video.color_transfer.as_deref(),
            Some("smpte2084" | "arib-std-b67")
        ),
        fps,
        duration: seconds(&output.format.duration)
            .or_else(|| seconds(&video.duration))
            .unwrap_or(0.0),
        first_frame: seconds(&video.start_time).map_or(0.0, |time| (time - start_time).max(0.0)),
        has_audio: output.streams.iter().any(|stream| is(stream, "audio")),
        loose_seek: matches!(
            output.format.format_name.as_deref(),
            Some("mpegts" | "mpeg" | "flv")
        )
        .then_some(start_time),
    };
    Ok((clip, start_time))
}

/// Finds the end of the last video packet by reading the whole file.
fn scan_duration(tool: &Path, clip: &ClipInfo, start_time: f64) -> Option<f64> {
    let mut select = OsString::from("v:");
    select.push(clip.video_index.to_string());
    let mut child = tool_command(tool)
        .args(["-v", "error", "-select_streams"])
        .arg(select)
        .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0", "-i"])
        .arg(&clip.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let last = BufReader::new(child.stdout.take()?)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| line.trim_end_matches(',').parse::<f64>().ok())
        .reduce(f64::max);
    child.wait().ok()?;
    Some(last? - start_time + 1.0 / clip.fps).filter(|duration| *duration > 0.0)
}

/// Parses `16:15` or `60000/1001`. `None` when either side is 0 or missing.
fn parse_ratio(text: &str, separator: char) -> Option<f64> {
    let (top, bottom) = text.split_once(separator)?;
    let (top, bottom): (f64, f64) = (top.parse().ok()?, bottom.parse().ok()?);
    (top > 0.0 && bottom > 0.0).then_some(top / bottom)
}

fn nearest_even(value: f64) -> u32 {
    (value / 2.0).round() as u32 * 2
}

/// Whether ffprobe's dump of a display matrix leaves the picture as stored.
fn is_identity(matrix: &str) -> bool {
    let numbers: Vec<i64> = matrix
        .lines()
        .filter_map(|line| line.split_once(':'))
        .flat_map(|(_, row)| row.split_whitespace())
        .filter_map(|number| number.parse().ok())
        .collect();
    // The third column is perspective and the third row is translation, which
    // players ignore.
    match numbers[..] {
        [a, b, _, c, d, ..] => a == d && a > 0 && b == 0 && c == 0,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Clip, scratch_dir};
    use super::*;

    fn parse_stream(stream: &str) -> Result<ClipInfo, String> {
        let json = format!(r#"{{"streams":[{stream}],"format":{{"duration":"2.5"}}}}"#);
        parse(Path::new("/clip.mp4"), json.as_bytes()).map(|(clip, _)| clip)
    }

    #[test]
    fn plain_clip() {
        let clip = parse_stream(
            r#"{"codec_type":"video","width":1920,"height":1080,"sample_aspect_ratio":"1:1",
                "avg_frame_rate":"60000/1001","r_frame_rate":"60/1","field_order":"progressive",
                "color_transfer":"bt709","disposition":{"attached_pic":0}},
               {"codec_type":"audio"}"#,
        )
        .unwrap();
        assert_eq!((clip.width, clip.height), (1920, 1080));
        assert!(clip.square_pixels && clip.has_audio);
        assert!(!clip.rotated && !clip.interlaced && !clip.hdr);
        assert!((clip.fps - 59.94).abs() < 0.01);
        assert_eq!((clip.duration, clip.video_index), (2.5, 0));
    }

    #[test]
    fn rotation_swaps_the_display_size() {
        for rotation in [-90, 90, 270] {
            let clip = parse_stream(&format!(
                r#"{{"codec_type":"video","width":1920,"height":1080,
                    "side_data_list":[{{"rotation":{rotation}}}]}}"#
            ))
            .unwrap();
            assert_eq!((clip.width, clip.height), (1080, 1920));
            assert!(clip.rotated);
        }
        let clip = parse_stream(
            r#"{"codec_type":"video","width":1920,"height":1080,
                "side_data_list":[{"rotation":180}]}"#,
        )
        .unwrap();
        assert_eq!((clip.width, clip.height), (1920, 1080));
        assert!(clip.rotated);
    }

    #[test]
    fn a_mirrored_picture_counts_as_rotated() {
        let stream = |a| {
            format!(
                r#"{{"codec_type":"video","width":64,"height":64,"side_data_list":[{{
                    "displaymatrix":"\n00000000: {a} 0 0\n00000001: 0 65536 0\n00000002: 0 0 1073741824\n",
                    "rotation":0}}]}}"#
            )
        };
        assert!(parse_stream(&stream(-65536)).unwrap().rotated);
        assert!(!parse_stream(&stream(65536)).unwrap().rotated);
    }

    #[test]
    fn pixel_aspect_ratio_stretches_the_short_side() {
        let size = |sar: &str| {
            let clip = parse_stream(&format!(
                r#"{{"codec_type":"video","width":720,"height":480,"sample_aspect_ratio":"{sar}"}}"#
            ))
            .unwrap();
            assert!(!clip.square_pixels);
            (clip.width, clip.height)
        };
        assert_eq!(size("32:27"), (854, 480));
        assert_eq!(size("8:9"), (720, 540));
    }

    #[test]
    fn interlaced_and_hdr_clips_are_recognised() {
        let clip = parse_stream(
            r#"{"codec_type":"video","width":64,"height":64,"field_order":"tt",
                "color_transfer":"smpte2084"}"#,
        )
        .unwrap();
        assert!(clip.interlaced && clip.hdr);
    }

    #[test]
    fn cover_art_is_not_a_video() {
        let cover =
            r#"{"codec_type":"video","width":64,"height":64,"disposition":{"attached_pic":1}}"#;
        assert!(parse_stream(cover).unwrap_err().contains("it has no video"));
        let both = format!(r#"{cover},{{"codec_type":"video","width":128,"height":64}}"#);
        let clip = parse_stream(&both).unwrap();
        assert_eq!((clip.video_index, clip.width), (1, 128));
    }

    #[test]
    fn a_tiny_clip_is_refused() {
        assert!(parse_stream(r#"{"codec_type":"video","width":8,"height":64}"#).is_err());
    }

    #[test]
    fn reads_generated_files() {
        let dir = scratch_dir("probe");
        let clip = probe(&Clip::new(320, 240).seconds(1.0).create(&dir, "a b'ü.mp4")).unwrap();
        assert_eq!((clip.width, clip.height), (320, 240));
        assert!((clip.duration - 1.0).abs() < 0.1, "{}", clip.duration);
        assert!(clip.has_audio && (clip.fps - 30.0).abs() < 1e-6);

        let audio = Clip::audio_only(&dir, "sound.wav");
        assert!(probe(&audio).unwrap_err().contains("it has no video"));
        let text = dir.join("notes.txt");
        std::fs::write(&text, "not a video").unwrap();
        assert!(probe(&text).unwrap_err().contains("Could not read"));
        assert!(probe(&dir.join("missing.mp4")).is_err());
    }

    #[test]
    fn finds_the_duration_of_an_unfinished_recording() {
        let dir = scratch_dir("probe-live");
        let clip = Clip::new(64, 64)
            .seconds(1.0)
            .output(&["-c:v", "libvpx", "-c:a", "libopus", "-live", "1"])
            .create(&dir, "live.webm");
        let clip = probe(&clip).unwrap();
        assert!((clip.duration - 1.0).abs() < 0.05, "{}", clip.duration);
    }
}
