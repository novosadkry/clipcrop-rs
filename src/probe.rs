//! Finds FFmpeg's tools and turns `ffprobe` output into a [`ClipInfo`].

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::Deserialize;

use super::{
    clip::{ClipInfo, Colour, Seeking},
    crop::{Crop, MIN_SIDE},
};

/// The highest frame rate to believe when a file does not state one. Without a
/// stated rate ffprobe may report the resolution of the timestamps, such as
/// 1000.
const MAX_GUESSED_FPS: f64 = 240.0;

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
    codec_name: Option<String>,
    #[serde(default)]
    tags: HashMap<String, String>,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    sample_aspect_ratio: Option<String>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    field_order: Option<String>,
    color_transfer: Option<String>,
    color_space: Option<String>,
    color_primaries: Option<String>,
    pix_fmt: Option<String>,
    #[serde(default)]
    has_b_frames: u32,
    channel_layout: Option<String>,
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
    // The file's own crop. FFmpeg 7.1 and newer report and apply it.
    #[serde(default)]
    crop_top: u32,
    #[serde(default)]
    crop_bottom: u32,
    #[serde(default)]
    crop_left: u32,
    #[serde(default)]
    crop_right: u32,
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

/// The formats that FFmpeg and mpv may read. They go by the content of a file and not by
/// its name, and some formats name other files or network addresses that they would open,
/// such as DASH, HLS and lists for `concat`. So these must never be here.
pub const FORMATS: &str = "mov,matroska,avi,mpegts,mpeg,mpegvideo,asf,flv,live_flv,ogg,gif,mxf,nut,\
     ivf,dv,rm,wtv,h264,hevc,obu,yuv4mpegpipe,\
     wav,mp3,aac,flac"; // The sound formats are here for a better message.

/// The decoders that FFmpeg and mpv may use: what cameras, phones, screen recorders,
/// editors and the web use in these formats. FFmpeg has hundreds more for old games and
/// rare devices, and a mistake in any of them is a way in for a prepared file.
pub const DECODERS: &str = "h264,hevc,av1,libdav1d,libaom-av1,vp8,libvpx,vp9,libvpx-vp9,\
     mpeg1video,mpeg2video,mpegvideo,mpeg4,msmpeg4v1,msmpeg4v2,msmpeg4,h263,h263i,h263p,\
     flv,vp6,vp6a,vp6f,theora,wmv1,wmv2,wmv3,vc1,mss2,rv10,rv20,rv30,rv40,\
     prores,dnxhd,cfhd,hap,dvvideo,mjpeg,mjpegb,ffv1,ffvhuff,huffyuv,utvideo,lagarith,\
     magicyuv,fraps,camtasia,tscc2,zmbv,flashsv,flashsv2,qtrle,rawvideo,v210,r210,r10k,\
     gif,png,bmp,\
     aac,aac_latm,mp1,mp1float,mp2,mp2float,mp3,mp3float,opus,libopus,vorbis,libvorbis,\
     flac,alac,wavpack,ac3,eac3,dca,truehd,mlp,s302m,amrnb,amrwb,speex,libspeex,\
     nellymoser,wmav1,wmav2,wmapro,wmalossless,cook,sipr,real_144,real_288,atrac3,\
     gsm,gsm_ms,adpcm_ms,adpcm_ima_wav,adpcm_ima_qt,adpcm_swf,pcm_alaw,pcm_mulaw,\
     pcm_u8,pcm_s8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,\
     pcm_f32le,pcm_f32be,pcm_f64le,pcm_f64be,pcm_bluray,pcm_dvd,\
     ass,ssa,subrip,srt,mov_text,webvtt,text,pgssub,dvdsub,dvbsub,xsub,cc_dec,\
     libzvbi_teletextdec"; // ffprobe refuses a clip with any track that is not here.

/// Input options for a file from the user.
pub const INPUT_OPTIONS: [&str; 4] = ["-format_whitelist", FORMATS, "-codec_whitelist", DECODERS];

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

/// The decoder that a line from FFmpeg names as not in [`DECODERS`].
fn refused_decoder(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once("Codec (")?;
    let (name, rest) = rest.split_once(')')?;
    rest.starts_with(" not on whitelist").then_some(name)
}

/// How many packets to read at most for the last two frames.
const MAX_END_PACKETS: usize = 3000;

/// Reads a clip's properties. Blocks, so call it from its own thread.
pub fn probe(path: &Path) -> Result<ClipInfo, String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let name = path.file_name().unwrap_or_default().display().to_string();
    let tool = tool_path("ffprobe");
    let output = tool_command(&tool)
        .args(["-v", "error", "-show_streams", "-show_format"])
        .args(["-of", "json"])
        .args(INPUT_OPTIONS)
        .arg("-i")
        .arg(&path)
        .output()
        .map_err(|error| start_error(&tool, &error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let refused = stderr.lines().find_map(refused_decoder);
        let reason = if stderr.contains("Format not on whitelist") {
            "ClipCrop does not support this format.".to_owned()
        } else if let Some(decoder) = refused {
            format!("ClipCrop does not support the codec {decoder}.")
        } else {
            stderr.lines().last().unwrap_or("unknown error").to_owned()
        };
        return Err(format!("Could not read {name}: {reason}"));
    }

    let Parsed {
        mut clip,
        zero,
        fps_known,
        duration_known,
    } = parse(&path, &output.stdout).map_err(|error| format!("Could not open {name}: {error}"))?;
    if !(fps_known && duration_known) {
        // Recordings that were never finalised, such as a browser's WebM, lack
        // both. The end of the file is enough for the duration.
        let end = fps_known.then(|| scan(&tool, &clip, &["-read_intervals", "99999%"]));
        let frames = end.flatten().or_else(|| scan(&tool, &clip, &[]));
        if let Some(fps) = frames.as_ref().and_then(Frames::rate)
            && !fps_known
        {
            clip.fps = fps;
        }
        if !duration_known {
            clip.duration = frames
                .map(|frames| frames.last() - zero + 1.0 / clip.fps)
                .filter(|duration| *duration > 0.0)
                .ok_or_else(|| format!("Could not find out how long {name} is."))?;
            clip.last_frame = clip.duration - 1.0 / clip.fps;
        }
    }
    // The average frame rate does not tell when a frame is shown: pictures of a screen
    // recording may stay for long. 20 frames are enough for files that store them in
    // another order.
    if let Some(start) = scan(&tool, &clip, &["-read_intervals", "%+#20"]) {
        // ffprobe can also be wrong about the start of a stream in Matroska.
        clip.first_frame = (start.times[0] - zero).max(0.0);
        let second = start.times.get(1).map(|time| time - zero);
        clip.second_frame = second.unwrap_or(clip.first_frame + 1.0 / clip.fps);
    }
    let shortest = 0.4 / clip.fps;
    // Reads on from the keyframe before `from`. A file with hardly any keyframes is not
    // worth the wait.
    let end = |from: &str| {
        let interval = format!("{from}%+#{MAX_END_PACKETS}");
        let frames = scan(&tool, &clip, &["-read_intervals", &interval])?;
        (frames.packets < MAX_END_PACKETS).then_some(frames)
    };
    let before = |frames: &Frames, last: f64| {
        let mut others = frames.times.iter().rev().copied();
        others.find(|time| *time < last - shortest)
    };
    let (last, next_to_last) = match end("99999") {
        Some(frames) => {
            let last = frames.last();
            // The last frame may be a keyframe.
            let next_to_last = before(&frames, last)
                .or_else(|| before(&end(&format!("{:.6}", last - shortest))?, last));
            (last - zero, next_to_last.map(|time| time - zero))
        }
        None => {
            let time = clip.last_frame - 1.0 / clip.fps;
            let is_there = time > clip.first_frame - shortest;
            (clip.last_frame, is_there.then_some(time))
        }
    };
    (clip.last_frame, clip.next_to_last_frame) = (last, next_to_last);
    Ok(clip)
}

/// A clip as far as ffprobe describes it.
#[derive(Debug)]
struct Parsed {
    clip: ClipInfo,
    /// The timestamp at which the preview's clock reads 0.
    zero: f64,
    /// Whether the clip's `fps` is more than a stand-in.
    fps_known: bool,
    /// Whether the clip's `duration` can be trusted.
    duration_known: bool,
}

/// Parses `ffprobe -of json`.
fn parse(path: &Path, json: &[u8]) -> Result<Parsed, String> {
    let output: Output = serde_json::from_slice(json).map_err(|error| error.to_string())?;
    let is = |stream: &Stream, kind| stream.codec_type.as_deref() == Some(kind);
    let (video_index, video) = output
        .streams
        .iter()
        .filter(|stream| is(stream, "video"))
        .enumerate()
        .find(|(_, stream)| stream.disposition.attached_pic == 0)
        .ok_or("it has no video.")?;

    let crops = |side: fn(&SideData) -> u32| video.side_data_list.iter().map(side).sum::<u32>();
    let (left, top) = (crops(|data| data.crop_left), crops(|data| data.crop_top));
    let (right, bottom) = (
        crops(|data| data.crop_right),
        crops(|data| data.crop_bottom),
    );
    let stored_crop = (left + top + right + bottom > 0).then(|| Crop {
        x: left,
        y: top,
        w: video.width.saturating_sub(left + right),
        h: video.height.saturating_sub(top + bottom),
    });
    let (stored_width, stored_height) =
        stored_crop.map_or((video.width, video.height), |crop| (crop.w, crop.h));

    let sar = video
        .sample_aspect_ratio
        .as_deref()
        .and_then(|text| parse_ratio(text, ':'))
        .unwrap_or(1.0);
    let square_pixels = (sar - 1.0).abs() < 1e-6;
    let (mut width, mut height) = if square_pixels {
        (stored_width, stored_height)
    } else if sar > 1.0 {
        // Stretch the short side, as mpv does, so that no detail is lost.
        (nearest_even(f64::from(stored_width) * sar), stored_height)
    } else {
        (stored_width, nearest_even(f64::from(stored_height) / sar))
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
    let ratio = |text: &Option<String>| parse_ratio(text.as_deref()?, '/');
    let fps = ratio(&video.avg_frame_rate)
        .or_else(|| ratio(&video.r_frame_rate).filter(|fps| *fps <= MAX_GUESSED_FPS));

    let format = output.format.format_name.as_deref().unwrap_or_default();
    let is_matroska = format.starts_with("matroska");
    let start_time = seconds(&output.format.start_time).unwrap_or(0.0);
    // Older versions of FFmpeg start the clock of a Matroska file early, by the
    // encoder delay of its audio. mpv does not.
    let zero = if is_matroska {
        start_time.max(0.0)
    } else {
        start_time
    };
    let (seeking, time_offset) = match format {
        "mpegts" | "mpeg" | "flv" => (Seeking::Loose, zero),
        "avi" if video.has_b_frames > 0 => (Seeking::FromStart, 0.0),
        _ => (Seeking::Exact, zero - start_time),
    };

    let duration = seconds(&output.format.duration)
        .or_else(|| seconds(&video.duration))
        .unwrap_or(0.0);
    // Where a Matroska file does not start at 0, some programs write the time of
    // the end instead of the duration.
    let duration_known = duration > 0.0 && !(is_matroska && start_time > 0.5);
    let video_start = seconds(&video.start_time);
    let video_end = video_start
        .zip(seconds(&video.duration))
        .map(|(start, length)| start + length - zero)
        .filter(|end| (0.0..duration).contains(end));

    let is_known = |text: &Option<String>| {
        text.as_deref()
            .is_some_and(|text| !matches!(text, "unknown" | "reserved"))
    };
    let mut colour = pixel_format(video.pix_fmt.as_deref().unwrap_or_default());
    colour.wrong_matrix = !colour.is_rgb && video.color_space.as_deref() == Some("gbr");
    colour.has_matrix = is_known(&video.color_space) && !colour.wrong_matrix;
    colour.has_primaries = is_known(&video.color_primaries);
    // WebM stores the transparency beside the picture.
    let has_alpha_mode = (video.tags.iter())
        .any(|(name, value)| name.eq_ignore_ascii_case("alpha_mode") && value == "1");
    let decoder = match video.codec_name.as_deref() {
        Some("vp8") if has_alpha_mode => Some("libvpx"),
        Some("vp9") if has_alpha_mode => Some("libvpx-vp9"),
        _ => None,
    };
    colour.has_alpha |= decoder.is_some();
    let first_frame = video_start.map_or(0.0, |time| (time - zero).max(0.0));
    let frame = 1.0 / fps.unwrap_or(25.0);
    let clip = ClipInfo {
        path: path.to_path_buf(),
        video_index,
        width,
        height,
        stored_size: (video.width, video.height),
        stored_crop,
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
        colour,
        decoder,
        fps: fps.unwrap_or(25.0),
        duration,
        first_frame,
        second_frame: first_frame + frame,
        last_frame: (video_end.unwrap_or(duration) - frame).max(first_frame),
        next_to_last_frame: None,
        has_audio: output.streams.iter().any(|stream| is(stream, "audio")),
        channels: output
            .streams
            .iter()
            .find(|stream| is(stream, "audio"))
            .and_then(|stream| stream.channel_layout.clone()),
        seeking,
        time_offset,
        mpv_offset: if is_matroska { zero } else { 0.0 },
    };
    Ok(Parsed {
        clip,
        zero,
        fps_known: fps.is_some(),
        duration_known,
    })
}

/// What the name of a pixel format, such as `yuva444p10le`, says.
fn pixel_format(name: &str) -> Colour {
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| name.starts_with(prefix));
    Colour {
        is_rgb: starts(&[
            "rgb", "bgr", "gbr", "argb", "abgr", "0rgb", "0bgr", "x2rgb", "x2bgr", "pal8",
        ]),
        has_alpha: starts(&[
            "yuva", "rgba", "bgra", "gbrap", "argb", "abgr", "ya", "pal8",
        ]),
        has_matrix: false,
        wrong_matrix: false,
        has_primaries: false,
    }
}

/// When a clip's frames are shown, in that order. There is at least one.
struct Frames {
    times: Vec<f64>,
    /// How many packets were read for that.
    packets: usize,
}

impl Frames {
    fn last(&self) -> f64 {
        self.times[self.times.len() - 1]
    }

    /// The average frame rate.
    fn rate(&self) -> Option<f64> {
        let rate = (self.times.len() - 1) as f64 / (self.last() - self.times[0]);
        rate.is_finite().then_some(rate).filter(|rate| *rate > 0.0)
    }
}

/// Reads the timestamps of all video packets, or of those that `options` select.
fn scan(tool: &Path, clip: &ClipInfo, options: &[&str]) -> Option<Frames> {
    let mut select = OsString::from("v:");
    select.push(clip.video_index.to_string());
    let mut child = tool_command(tool)
        .args(["-v", "error", "-select_streams"])
        .arg(select)
        .args(options)
        .args(["-show_entries", "packet=pts_time,flags"])
        .args(["-of", "csv=p=0"])
        .args(INPUT_OPTIONS)
        .arg("-i")
        .arg(&clip.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut packets = 0;
    let mut times: Vec<f64> = BufReader::new(child.stdout.take()?)
        .lines()
        .map_while(Result::ok)
        .inspect(|_| packets += 1)
        .filter_map(|line| {
            let mut fields = line.split(',');
            let time = fields.next()?.parse().ok()?;
            // A cut without encoding keeps frames that it only marks as not shown.
            let is_shown = !fields.next()?.contains('D');
            is_shown.then_some(time)
        })
        .collect();
    child.wait().ok()?;
    times.sort_by(f64::total_cmp);
    times.dedup();
    (!times.is_empty()).then_some(Frames { times, packets })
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
    use super::super::testing::{Clip, ffmpeg, run, scratch_dir};
    use super::*;

    fn parse_stream(stream: &str) -> Result<ClipInfo, String> {
        let json = format!(r#"{{"streams":[{stream}],"format":{{"duration":"2.5"}}}}"#);
        parse(Path::new("/clip.mp4"), json.as_bytes()).map(|parsed| parsed.clip)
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
    fn the_file_s_own_crop_comes_first() {
        // As FFmpeg 7.1 and newer report it.
        let clip = parse_stream(
            r#"{"codec_type":"video","width":720,"height":576,"sample_aspect_ratio":"2:1",
                "side_data_list":[{"side_data_type":"Frame Cropping","crop_top":40,
                "crop_bottom":36,"crop_left":8,"crop_right":12},{"rotation":90}]}"#,
        )
        .unwrap();
        let crop = Crop {
            x: 8,
            y: 40,
            w: 700,
            h: 500,
        };
        assert_eq!(clip.stored_crop, Some(crop));
        assert_eq!((clip.width, clip.height), (500, 1400));
    }

    #[test]
    fn colours_are_described() {
        let colour = |fields: &str| {
            let stream = format!(r#"{{"codec_type":"video","width":64,"height":64,{fields}}}"#);
            let colour = parse_stream(&stream).unwrap().colour;
            [
                colour.is_rgb,
                colour.has_alpha,
                colour.has_matrix,
                colour.has_primaries,
            ]
        };
        let tagged = r#""pix_fmt":"yuv420p","color_space":"bt709","color_primaries":"bt709""#;
        assert_eq!(colour(tagged), [false, false, true, true]);
        let unknown = r#""pix_fmt":"yuv420p10le","color_space":"unknown""#;
        assert_eq!(colour(unknown), [false; 4]);
        assert_eq!(colour(r#""pix_fmt":"bgra""#), [true, true, false, false]);
        assert_eq!(colour(r#""pix_fmt":"gbrp""#), [true, false, false, false]);
        assert_eq!(
            colour(r#""pix_fmt":"yuva444p12le""#),
            [false, true, false, false]
        );
        // The picture cannot be RGB, whatever the file says.
        let wrong = r#""pix_fmt":"yuv420p","color_space":"gbr""#;
        assert_eq!(colour(wrong), [false; 4]);
    }

    #[test]
    fn transparency_in_webm_needs_its_own_decoder() {
        let decoder = |codec: &str, tags: &str| {
            let clip = parse_stream(&format!(
                r#"{{"codec_type":"video","codec_name":"{codec}","width":64,"height":64,
                    "pix_fmt":"yuv420p","tags":{{{tags}}}}}"#
            ))
            .unwrap();
            assert_eq!(clip.colour.has_alpha, clip.decoder.is_some());
            clip.decoder
        };
        assert_eq!(decoder("vp9", r#""alpha_mode":"1""#), Some("libvpx-vp9"));
        assert_eq!(decoder("vp8", r#""ALPHA_MODE":"1""#), Some("libvpx"));
        assert_eq!(decoder("vp9", r#""title":"1""#), None);
        assert_eq!(decoder("h264", r#""alpha_mode":"1""#), None);
    }

    /// Parses a file with 25 fps video from `start` to `end`.
    fn parse_times(format: &str, start: f64, end: f64, more: &str) -> Parsed {
        let length = end - start;
        let json = format!(
            r#"{{"streams":[{{"codec_type":"video","width":64,"height":64,"avg_frame_rate":"25/1",
                "start_time":"{start}","duration":"{length}"{more}}}],
                "format":{{"format_name":"{format}","start_time":"-0.02","duration":"9"}}}}"#
        );
        parse(Path::new("/clip"), json.as_bytes()).unwrap()
    }

    #[test]
    fn times_count_from_where_the_preview_starts() {
        let clip = parse_times("mov,mp4,m4a,3gp,3g2,mj2", 0.0, 5.0, "").clip;
        assert_eq!((clip.seeking, clip.time_offset), (Seeking::Exact, 0.0));
        assert!((clip.first_frame - 0.02).abs() < 1e-9);
        assert!((clip.last_frame - 4.98).abs() < 1e-9);
        assert_eq!(clip.mpv_offset, 0.0);
        let clip = parse_times("matroska,webm", 0.0, 5.0, "").clip;
        assert_eq!((clip.seeking, clip.time_offset), (Seeking::Exact, 0.02));
        assert_eq!((clip.first_frame, clip.last_frame), (0.0, 4.96));
        let clip = parse_times("mpegts", 0.0, 20.0, "").clip;
        assert_eq!((clip.seeking, clip.time_offset), (Seeking::Loose, -0.02));
        // It cannot end after the file.
        assert_eq!(clip.last_frame, 8.96);
        let seeking = |more| parse_times("avi", 0.0, 5.0, more).clip.seeking;
        assert_eq!(seeking(r#","has_b_frames":0"#), Seeking::Exact);
        assert_eq!(seeking(r#","has_b_frames":2"#), Seeking::FromStart);
    }

    #[test]
    fn finds_the_last_two_frames() {
        let dir = scratch_dir("probe-last");
        // The sound goes on for longer than the video.
        let clip = |frames: &str| {
            Clip::from_source("testsrc2=size=64x64:rate=25")
                .seconds(3.0)
                .args(&["-g", "25", "-frames:v", frames])
        };
        let both = |last| (last, Some(last - 0.04));
        for (name, clip, (last, next_to_last)) in [
            ("tail.mp4", clip("40"), both(1.56)),
            ("tail.mkv", clip("40"), both(1.56)),
            ("tail.ts", clip("40"), both(1.56)),
            // Here the last frame is a keyframe.
            ("key.mp4", clip("26"), both(1.0)),
            ("intra.mov", clip("40").args(&["-g", "1"]), both(1.56)),
            ("one.mp4", clip("1"), (0.0, None)),
        ] {
            let clip = probe(&clip.create(&dir, name)).unwrap();
            let is_near = |found: f64, time: f64| (found - clip.first_frame - time).abs() < 0.002;
            assert!(is_near(clip.last_frame, last), "{name}: {clip:?}");
            match (clip.next_to_last_frame, next_to_last) {
                (None, None) => {}
                (Some(found), Some(time)) if is_near(found, time) => {}
                _ => panic!("{name}: {clip:?}"),
            }
        }
    }

    #[test]
    fn finds_a_first_frame_that_comes_late() {
        let dir = scratch_dir("probe-late");
        // The sound starts at 0.
        let clip = Clip::from_source("testsrc2=size=64x64:rate=30")
            .args(&["-vf", "settb=1/1000,setpts=PTS+5010"])
            .args(&["-fps_mode", "passthrough", "-enc_time_base", "1:1000"])
            .seconds(7.0);
        for name in ["late.mkv", "late.mp4"] {
            let clip = probe(&clip.create(&dir, name)).unwrap();
            assert!((clip.first_frame - 5.01).abs() < 0.03, "{name}: {clip:?}");
            let second = clip.second_frame - clip.first_frame;
            assert!((second - 1.0 / 30.0).abs() < 0.002, "{name}: {clip:?}");
        }
    }

    #[test]
    fn leaves_out_frames_that_are_not_shown() {
        let dir = scratch_dir("probe-cut");
        let clip = Clip::from_source("testsrc2=size=64x64:rate=30")
            .args(&["-g", "300"])
            .seconds(4.0)
            .create(&dir, "clip.mp4");
        // The cut has to keep the frames from the keyframe at 0 on.
        let cut = dir.join("cut.mp4");
        run(ffmpeg()
            .args(["-ss", "0.2", "-i"])
            .arg(clip)
            .args(["-c", "copy"])
            .arg(&cut));
        let clip = probe(&cut).unwrap();
        assert!(clip.first_frame < 0.034, "{clip:?}");
        let second = clip.second_frame - clip.first_frame;
        assert!((second - 1.0 / 30.0).abs() < 0.002, "{clip:?}");
    }

    #[test]
    fn finds_the_second_frame() {
        let dir = scratch_dir("probe-second");
        let even = Clip::new(64, 64).create(&dir, "even.mp4");
        // The first picture stays for a second, then there are 30 frames in another
        // order than they are shown in.
        let source = "testsrc2=size=64x64:rate=30,select='not(n)+gte(n,30)'";
        let args = ["-fps_mode", "passthrough", "-preset", "medium"];
        let still = Clip::from_source(source).args(&args);
        for (path, second) in [
            (even, 1.0 / 30.0),
            (still.create(&dir, "still.mp4"), 1.0),
            (still.create(&dir, "still.mkv"), 1.0),
        ] {
            let found = probe(&path).unwrap().second_frame;
            assert!((found - second).abs() < 0.001, "{path:?}: {found}");
        }
    }

    #[test]
    fn the_resolution_of_timestamps_is_not_a_frame_rate() {
        let parsed = |rate: &str| {
            let json = format!(
                r#"{{"streams":[{{"codec_type":"video","width":64,"height":64,
                    "avg_frame_rate":"0/0","r_frame_rate":"{rate}"}}]}}"#
            );
            let parsed = parse(Path::new("/clip"), json.as_bytes()).unwrap();
            (parsed.fps_known, parsed.clip.fps)
        };
        assert_eq!(parsed("1000/1"), (false, 25.0));
        assert_eq!(parsed("50/1"), (true, 50.0));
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
    fn refuses_lists_of_other_files() {
        let dir = scratch_dir("probe-lists");
        let private = Clip::new(64, 64).create(&dir, "private.mp4");
        let private = private.to_str().unwrap();
        let dash = format!(
            r#"<?xml version="1.0"?>
            <MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"
                profiles="urn:mpeg:dash:profile:isoff-on-demand:2011"
                mediaPresentationDuration="PT2S" minBufferTime="PT1S">
            <Period start="PT0S"><AdaptationSet contentType="video" mimeType="video/mp4">
            <Representation id="0" mimeType="video/mp4" codecs="avc1.42c01e"
                bandwidth="100000" width="64" height="64"><BaseURL>{private}</BaseURL>
            </Representation></AdaptationSet></Period></MPD>"#
        );
        let concat = "ffconcat version 1.0\nfile private.mp4\n".to_owned();
        let hls =
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n{private}\n#EXT-X-ENDLIST\n");
        for (name, list) in [("dash.mp4", dash), ("concat.mp4", concat), ("hls.mp4", hls)] {
            let path = dir.join(name);
            std::fs::write(&path, list).unwrap();
            assert!(probe(&path).is_err(), "{name}");
        }
        let error = probe(&dir.join("concat.mp4")).unwrap_err();
        assert!(error.contains("does not support this format"), "{error}");
    }

    #[test]
    fn refuses_rare_codecs() {
        let dir = scratch_dir("probe-codecs");
        let video = Clip::new(64, 64).silent().output(&["-c:v", "asv1"]);
        let sound = Clip::new(64, 64).args(&["-c:a", "adpcm_yamaha"]);
        for (name, clip, codec) in [("v.avi", video, "asv1"), ("a.avi", sound, "adpcm_yamaha")] {
            let error = probe(&clip.create(&dir, name)).unwrap_err();
            let expected = format!("does not support the codec {codec}.");
            assert!(error.ends_with(&expected), "{error}");
        }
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

    #[test]
    fn finds_the_frame_rate_of_an_irregular_recording() {
        let dir = scratch_dir("probe-irregular");
        // Without a stated rate and with frames up to 8 ms early or late.
        let clip = Clip::new(64, 64)
            .silent()
            .output(&["-c:v", "libvpx", "-live", "1", "-fps_mode", "passthrough"])
            .args(&["-vf", "settb=1/1000,setpts=PTS+mod(N*7\\,17)-8"])
            .create(&dir, "live.webm");
        let mut bytes = std::fs::read(&clip).unwrap();
        // Renames the element that holds a frame's length, so that it is unknown.
        let name = [0x23, 0xE3, 0x83];
        let at = bytes.windows(3).position(|part| part == name).unwrap();
        bytes[at + 2] = 0x84;
        std::fs::write(&clip, bytes).unwrap();
        let clip = probe(&clip).unwrap();
        assert!((clip.fps - 30.0).abs() < 0.5, "{}", clip.fps);
        assert!((clip.duration - 2.0).abs() < 0.05, "{}", clip.duration);
    }

    #[test]
    fn finds_the_duration_of_a_part_of_a_recording() {
        let dir = scratch_dir("probe-part");
        // Keeps the timestamps of the whole, so that it starts at 6 s.
        let clip = Clip::new(64, 64)
            .args(&["-output_ts_offset", "6"])
            .create(&dir, "part.mkv");
        let clip = probe(&clip).unwrap();
        assert!((clip.duration - 2.0).abs() < 0.05, "{}", clip.duration);
        assert!((clip.last_frame - clip.duration + 1.0 / 30.0).abs() < 0.002);
        assert!(clip.mpv_offset > 5.9, "{}", clip.mpv_offset);
    }
}
