//! Builds FFmpeg's arguments and runs the export.

use std::{
    ffi::OsString,
    fmt,
    io::{self, BufRead as _, BufReader, Read},
    ops::RangeInclusive,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
};

use super::{
    crop::{Crop, auto_size},
    player::LOOSE_SEEK_SECONDS,
    probe::{ClipInfo, Seeking, start_error, tool_command, tool_path},
};

/// Below this the picture falls apart, so such an export is blocked.
const MIN_VIDEO_BITRATE: f64 = 100_000.0;
/// More than this is never needed, and encoders refuse much higher ones.
const MAX_VIDEO_BITRATE: f64 = 100_000_000.0;
/// Leaves room for the container and for encoders that overshoot.
const SIZE_MARGIN: f64 = 0.97;
/// GIF stores a frame's length in 1/100 s, and players slow down a frame that
/// lasts only 1/100 s.
const MAX_GIF_FPS: u32 = 50;

/// The audio layouts that FFmpeg's AAC encoder takes as they are. Some others,
/// such as a single left channel, it refuses.
const AAC_LAYOUTS: [&str; 9] = [
    "mono",
    "stereo",
    "2.1",
    "3.0",
    "4.0",
    "quad",
    "5.1",
    "5.1(side)",
    "7.1(wide)",
];
/// Converts other audio layouts to one that every encoder takes.
const COMMON_LAYOUT: &str = "aformat=channel_layouts=7.1|5.1|stereo|mono";

const TO_SDR: &str = "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                      tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv";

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

    fn keeps_hdr(self) -> bool {
        matches!(self, Self::Hevc | Self::Av1)
    }

    /// NVIDIA's encoder and the smallest picture it accepts.
    fn nvenc(self) -> Option<(&'static str, (u32, u32))> {
        match self {
            Self::H264 => Some(("h264_nvenc", (146, 50))),
            Self::Hevc => Some(("hevc_nvenc", (130, 34))),
            Self::Av1 => Some(("av1_nvenc", (130, 66))),
            Self::Vp9 | Self::ProRes | Self::Gif => None,
        }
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
    fn target_bytes(&self) -> Option<f64> {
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

/// How the work is split between the graphics card and the CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    FullGpu,
    /// Decodes and encodes on the GPU, crops and scales on the CPU.
    Mixed,
    Cpu,
}

impl Route {
    fn next(self) -> Option<Self> {
        match self {
            Self::FullGpu => Some(Self::Mixed),
            Self::Mixed => Some(Self::Cpu),
            Self::Cpu => None,
        }
    }
}

impl fmt::Display for Route {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::FullGpu => "GPU",
            Self::Mixed => "GPU, filters on CPU",
            Self::Cpu => "CPU",
        })
    }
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

    fn has_audio(&self) -> bool {
        self.clip.has_audio && !self.settings.mute && self.settings.container != Container::Gif
    }

    /// The video bitrate that meets the target size, or `None` without one.
    fn video_bitrate(&self) -> Option<f64> {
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

    /// The fastest route that gives a correct result. A failure leads to the next
    /// route, but some mistakes go unnoticed: with everything on the GPU, FFmpeg
    /// crops a rotated clip in the wrong place and reports success.
    fn first_route(&self, gpu_can_crop: bool) -> Route {
        let Some((_, (min_width, min_height))) = self.settings.codec.nvenc() else {
            return Route::Cpu;
        };
        let (width, height) = self.output_size();
        let clip = &self.clip;
        if width < min_width || height < min_height {
            Route::Cpu
        } else if !gpu_can_crop
            || clip.rotated
            || !clip.square_pixels
            || clip.interlaced
            || clip.stored_crop.is_some()
            || clip.colour.is_rgb
            || clip.colour.has_alpha
            || self.to_sdr()
        {
            Route::Mixed
        } else {
            Route::FullGpu
        }
    }

    fn to_sdr(&self) -> bool {
        self.clip.hdr && !self.settings.codec.keeps_hdr()
    }
}

/// The part of the source to export. Its first moment gets the time 0.
struct Cut {
    /// Goes before `-i`.
    input: Vec<String>,
    /// Filters that do the rest of the work.
    video: String,
    audio: String,
    /// Seconds.
    length: f64,
}

/// Seconds as FFmpeg reads them, to the microsecond.
fn seconds(time: f64) -> String {
    format!("{time:.6}")
}

/// Selects the frames that the preview shows for the same times.
fn cut(job: &Job) -> Cut {
    let clip = &job.clip;
    // mpv shows the first frame that starts no more than 5 ms before the time it
    // seeks to. This also makes up for rounded timestamps, at both ends.
    let early = (0.4 / clip.fps).min(0.005);
    let start = (job.start - early).max(0.0);
    let length = job.end - early - start;
    let in_file = start + clip.time_offset;

    // Two filters that select by the timestamps they get and start again at 0.
    let trim = |prefix: &str, start: f64| {
        let (from, to) = (seconds(start), seconds(start + length));
        format!("{prefix}trim=start={from}:end={to},{prefix}setpts=PTS-({from})/TB")
    };
    let (input, video, audio) = match clip.seeking {
        Seeking::Exact => {
            // Some formats lose the first frames when they seek to 0.
            let (input, end) = if start > 0.0 {
                (vec!["-ss".to_owned(), seconds(in_file)], length)
            } else {
                (Vec::new(), length + in_file)
            };
            let end = seconds(end);
            (input, format!("trim=end={end}"), format!("atrim=end={end}"))
        }
        // `-ss` may land after the keyframe and lose everything up to the next
        // one. So seek further back and drop what is too much, by the file's own
        // timestamps, which is what `-copyts` keeps.
        Seeking::Loose => {
            let mut input = vec!["-copyts".to_owned()];
            let seek = start - LOOSE_SEEK_SECONDS;
            if seek > 0.0 {
                input.extend(["-ss".to_owned(), seconds(seek)]);
            }
            (input, trim("", in_file), trim("a", in_file))
        }
        // FFmpeg gets the times of all frames wrong by the same amount.
        Seeking::FromStart => (
            Vec::new(),
            format!("setpts=PTS-STARTPTS,{}", trim("", start)),
            trim("a", start),
        ),
    };
    Cut {
        input,
        video,
        audio,
        length,
    }
}

/// The matrix that players use for a picture of this size when the file does not
/// name one.
fn guessed_matrix((width, height): (u32, u32)) -> &'static str {
    if width >= 1280 || height > 576 {
        "bt709"
    } else {
        "smpte170m"
    }
}

/// Writes down what the file leaves open about its colours, if that matters.
fn missing_tags(job: &Job) -> Option<String> {
    let clip = &job.clip;
    let is_rgb = clip.colour.is_rgb;
    if job.to_sdr() {
        let tags: Vec<_> = [
            (clip.colour.has_primaries, "color_primaries=bt2020"),
            (clip.colour.has_matrix || is_rgb, "colorspace=bt2020nc"),
        ]
        .into_iter()
        .filter_map(|(is_known, tag)| (!is_known).then_some(tag))
        .collect();
        return (!tags.is_empty()).then(|| format!("setparams={}", tags.join(":")));
    }
    // FFmpeg guesses differently when it makes RGB of it, and players do when the
    // size changes.
    let matrix = guessed_matrix(clip.stored_size);
    let matters = job.settings.codec == Codec::Gif
        || clip.colour.has_alpha
        || clip.colour.wrong_matrix
        || matrix != guessed_matrix(job.output_size());
    (!is_rgb && !clip.hdr && !clip.colour.has_matrix && matters)
        .then(|| format!("setparams=colorspace={matrix}"))
}

fn video_filters(job: &Job, route: Route, cut: &Cut) -> String {
    let settings = &job.settings;
    let clip = &job.clip;
    let is_gif = settings.codec == Codec::Gif;
    let Crop { x, y, w, h } = job.crop;
    let (width, height) = job.output_size();
    let mut filters = vec![cut.video.clone()];
    if settings.fps.is_none() && !is_gif {
        // Matroska and FLV round times to 1 ms, so the first frame can be up to
        // 1 ms off and the others too. Counted from the first one, all land on
        // the right tick.
        let (num, den) = tick(clip.fps);
        filters.push(format!(
            "settb=AVTB,setpts=(round(STARTPTS*TB*{den}/{num})\
             +round((PTS-STARTPTS)*TB*{den}/{num}))*{num}/{den}/TB"
        ));
    }
    filters.extend(missing_tags(job));
    if !clip.square_pixels {
        // The crop is in display pixels.
        let (width, height) = (clip.width, clip.height);
        filters.push(format!("scale={width}:{height}:flags=bicubic,setsar=1"));
    }
    filters.push(format!("crop={w}:{h}:{x}:{y}"));

    let fps = settings.fps.map_or(clip.fps, f64::from);
    let fps = if is_gif && fps > f64::from(MAX_GIF_FPS) {
        Some(MAX_GIF_FPS)
    } else {
        settings.fps
    };
    if let Some(fps) = fps {
        // It repeats the last frame for as long as that lasted in the source. An
        // end before the middle of the first frame would drop that too.
        let end = cut.length.max(1.0 / f64::from(fps));
        filters.push(format!("fps={fps},trim=end={}", seconds(end)));
    } else if is_gif {
        // The average rate is low enough, but some frames may follow faster. A GIF
        // counts in hundredths of a second, so the rounded times have to differ.
        filters.push(
            "settb=1/100,select='isnan(prev_selected_pts)+gte(pts-prev_selected_pts,2)'".to_owned(),
        );
    }
    if clip.colour.has_alpha && !is_gif {
        // The preview has a black background too.
        filters.push("format=gbrap|gbrap10le|gbrap12le,premultiply=inplace=1".to_owned());
    }

    if route == Route::FullGpu {
        // Without `passthrough=0` it ignores the crop if the size stays the same.
        let mut scale = format!("scale_cuda={width}:{height}:interp_algo=bicubic:passthrough=0");
        if settings.codec == Codec::H264 {
            scale += ":format=yuv420p";
        }
        filters.push(scale);
    } else {
        let flags = if is_gif { "lanczos" } else { "bicubic" };
        let mut scale = format!("scale={width}:{height}:flags={flags}");
        if (clip.colour.is_rgb || clip.colour.has_alpha) && !is_gif {
            // It would use BT.601 and not say so.
            scale += ":out_color_matrix=bt709:out_range=tv,setparams=colorspace=bt709";
        }
        filters.push(scale);
    }
    // The scaler keeps the picture's shape by making pixels slightly oblong when
    // even rounding changed the ratio.
    filters.push("setsar=1".to_owned());

    if route != Route::FullGpu {
        if job.to_sdr() {
            filters.push(TO_SDR.to_owned());
        }
        filters.push(
            match settings.codec {
                Codec::H264 | Codec::Vp9 => "format=yuv420p",
                // Keeps 10 bits, in the layout that the encoder takes.
                Codec::Hevc | Codec::Av1 => "format=yuv420p|yuv420p10le|p010le",
                Codec::ProRes => "format=yuv422p10le",
                Codec::Gif => {
                    "split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer"
                }
            }
            .to_owned(),
        );
    }
    filters.join(",")
}

/// The unit that frame times are rounded to, as a fraction of a second.
///
/// FFmpeg drops frames that fall on the same tick, and its own ticks are as long
/// as an average frame. These are 2.5 to 3.75 ms, or half a frame above 200 fps:
/// short enough for clips with a variable frame rate, and long enough to even out
/// times that were rounded to 1 ms.
fn tick(fps: f64) -> (u64, u64) {
    // One picture can last for an hour.
    let fps = fps.max(0.01);
    let per_frame = (400.0 / fps).floor().max(2.0);
    let ntsc = (fps * 1.001).round();
    let (num, rate) = if (fps * 1.001 - ntsc).abs() < 0.0005 && fps.fract() != 0.0 {
        (1001, ntsc * 1000.0)
    } else {
        (1000, (fps * 1000.0).round())
    };
    (num, (rate * per_frame) as u64)
}

/// How frames are timed.
fn timing_args(job: &Job, length: f64) -> Vec<String> {
    let (num, den) = tick(job.settings.fps.map_or(job.clip.fps, f64::from));
    // The last frame may last longer in the source than the selection does.
    let end = format!("{}/TB", seconds(length));
    let own = format!("min(DURATION\\,{end}-PTS)");
    let (dts, duration) = match job.settings.container {
        // These add up durations in the order of the file. With B-frames the last
        // packet is not the last frame, but its duration has to reach the end. The
        // file's header also counts from when that packet is shown. Both are right
        // only if it is decoded no earlier before that than the first packet is.
        Container::Mp4 | Container::Mov => {
            let is_last = "eq(NEXT_PTS\\,NOPTS)";
            let dts = "max(DTS\\,PTS-STARTPTS+STARTDTS)";
            (
                format!("if({is_last}\\,{dts}\\,DTS)"),
                format!(
                    "0*st(0\\,max(ld(0)\\,min(PTS+DURATION\\,{end})))\
                     +if({is_last}\\,max({own}\\,ld(0)-STARTPTS+STARTDTS-{dts})\\,{own})"
                ),
            )
        }
        // Players slow down frames that last only 1/100 s.
        Container::Gif => ("DTS".to_owned(), format!("max(0.02/TB\\,{own})")),
        Container::Mkv | Container::WebM => ("DTS".to_owned(), own),
    };
    let last_frame = format!("setts=pts=PTS:dts={dts}:duration={duration}");
    // Older versions repeat frames to fill gaps in an MP4 without `vfr`.
    ["-fps_mode", "vfr"]
        .into_iter()
        .chain(["-enc_time_base", &format!("{num}:{den}")])
        .chain(["-bsf:v", &last_frame])
        .map(str::to_owned)
        .collect()
}

fn encoder_args(job: &Job, route: Route, video_bitrate: Option<f64>) -> Vec<String> {
    let codec = job.settings.codec;
    let quality = job.settings.quality;
    let mut args = Vec::new();
    let mut add = |text: String| args.extend(text.split(' ').map(str::to_owned));

    let nvenc = codec.nvenc().filter(|_| route != Route::Cpu);
    if let Some((encoder, _)) = nvenc {
        add(format!("-c:v {encoder} -preset p5 -rc vbr"));
        match video_bitrate {
            Some(rate) => add(format!(
                "-b:v {rate:.0} -maxrate {rate:.0} -bufsize {rate:.0} -multipass fullres"
            )),
            None => add(format!("-cq {quality} -b:v 0")),
        }
    } else {
        add(match codec {
            Codec::H264 => "-c:v libx264",
            Codec::Hevc => "-c:v libx265",
            Codec::Av1 => "-c:v libsvtav1 -preset 8",
            Codec::Vp9 => "-c:v libvpx-vp9 -b:v 0 -row-mt 1 -cpu-used 3",
            Codec::ProRes => "-c:v prores_ks -profile:v 3 -vendor apl0",
            Codec::Gif => "-c:v gif",
        }
        .to_owned());
        match video_bitrate {
            // It refuses a `maxrate` that equals the bitrate.
            Some(rate) if codec == Codec::Av1 => add(format!("-b:v {rate:.0}")),
            Some(rate) => add(format!(
                "-b:v {rate:.0} -maxrate {rate:.0} -bufsize {rate:.0}"
            )),
            None if codec.quality_range().is_some() => add(format!("-crf {quality}")),
            None => {}
        }
    }
    let container = job.settings.container;
    if codec == Codec::Hevc && matches!(container, Container::Mp4 | Container::Mov) {
        // Apple's players know HEVC only by this name.
        add("-tag:v hvc1".to_owned());
    }
    args
}

fn audio_args(job: &Job, cut: &Cut) -> Vec<String> {
    if !job.has_audio() {
        return vec!["-an".to_owned()];
    }
    let settings = &job.settings;
    let (codec, takes_layout) = match (settings.container, settings.codec) {
        (_, Codec::ProRes) => ("-c:a pcm_s16le", true),
        // It refuses many layouts, such as 5.1 with side speakers.
        (Container::WebM, _) => ("-c:a libopus -b:a 128k", false),
        _ => (
            // FFmpeg 9.1's default coder never finishes some mono sounds.
            match settings.target_bytes() {
                Some(_) => "-c:a aac -aac_coder fast -b:a 128k",
                None => "-c:a aac -aac_coder fast -b:a 192k",
            },
            (job.clip.channels.as_deref()).is_some_and(|layout| AAC_LAYOUTS.contains(&layout)),
        ),
    };
    let mut filters = cut.audio.clone();
    if !takes_layout {
        // FFmpeg would take mono for a stereo track with surround sound mixed in.
        let layout = match job.clip.channels.as_deref() {
            Some("downmix") => "aformat=channel_layouts=stereo",
            _ => COMMON_LAYOUT,
        };
        filters = format!("{filters},{layout}");
    }
    ["-af", &filters]
        .into_iter()
        .chain(codec.split(' '))
        .map(str::to_owned)
        .collect()
}

/// The arguments for one run of FFmpeg.
fn build_args(job: &Job, route: Route, video_bitrate: Option<f64>, output: &Path) -> Vec<OsString> {
    let cut = cut(job);
    let mut args: Vec<OsString> = Vec::new();
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    add(&["-y", "-nostdin", "-v", "error"]);
    add(&["-progress", "pipe:1", "-nostats"]);
    match route {
        Route::FullGpu => add(&["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"]),
        Route::Mixed if job.clip.decoder.is_none() => add(&["-hwaccel", "cuda"]),
        Route::Mixed | Route::Cpu => {}
    }
    if let Some(decoder) = job.clip.decoder {
        add(&["-c:v", decoder]);
    }
    args.extend(cut.input.iter().map(OsString::from));
    args.extend(["-i".into(), job.clip.path.clone().into_os_string()]);
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    add(&["-map", &format!("0:v:{}", job.clip.video_index)]);
    if job.has_audio() {
        add(&["-map", "0:a:0?"]);
    }
    // The source's chapters would not fit the selection.
    add(&["-map_chapters", "-1"]);
    add(&["-vf", &video_filters(job, route, &cut)]);
    args.extend(
        timing_args(job, cut.length)
            .into_iter()
            .chain(encoder_args(job, route, video_bitrate))
            .chain(audio_args(job, &cut))
            .map(OsString::from),
    );
    if matches!(job.settings.container, Container::Mp4 | Container::Mov) {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    args.push(output.into());
    args
}

/// How far an export has come.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Progress {
    /// `None` until FFmpeg starts.
    pub route: Option<Route>,
    /// Video frames written so far.
    pub frames: u64,
    /// From 0 to 1.
    pub fraction: f32,
    /// Times real time.
    pub speed: Option<f32>,
    /// The first result was too big, and this is the second try.
    pub second_try: bool,
}

impl Progress {
    /// Takes in one line of FFmpeg's `-progress` output.
    fn read(&mut self, line: &str, length: f64) {
        let Some((key, value)) = line.split_once('=') else {
            return;
        };
        let value = value.trim();
        match key {
            "frame" => self.frames = value.parse().unwrap_or(self.frames),
            "out_time_us" => {
                if let Ok(microseconds) = value.parse::<f64>() {
                    self.fraction = (microseconds / 1e6 / length).clamp(0.0, 1.0) as f32;
                }
            }
            "speed" => self.speed = value.trim_end_matches('x').parse().ok(),
            _ => {}
        }
    }
}

/// A finished export.
#[derive(Debug)]
pub struct Saved {
    pub path: PathBuf,
    pub bytes: u64,
    pub route: Route,
    /// Something the user should know about the file.
    pub warning: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    Cancelled,
    Error(String),
}

/// Lets the UI watch and stop an export that runs on another thread.
pub struct Control {
    state: Mutex<State>,
    changed: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct State {
    progress: Progress,
    child: Option<Child>,
    cancelled: bool,
}

impl Control {
    /// `changed` is called whenever the progress changes.
    pub fn new(changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::default(),
            changed: Box::new(changed),
        }
    }

    pub fn progress(&self) -> Progress {
        self.lock().progress.clone()
    }

    pub fn cancel(&self) {
        let mut state = self.lock();
        state.cancelled = true;
        if let Some(child) = &mut state.child {
            // Fails only if it has just ended by itself.
            let _ = child.kill();
        }
    }

    fn update(&self, change: impl FnOnce(&mut Progress)) {
        change(&mut self.lock().progress);
        (self.changed)();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state is valid after every single change.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Exports to `target`. Blocks until the file is complete, so call it from its
/// own thread.
pub fn run(job: &Job, target: &Path, control: &Control) -> Result<Saved, Failure> {
    let ffmpeg = tool_path("ffmpeg");
    let version = tool_command(&ffmpeg)
        .arg("-version")
        .output()
        .map_err(|error| Failure::Error(start_error(&ffmpeg, &error)))?;
    let gpu_can_crop = is_ffmpeg_8(&String::from_utf8_lossy(&version.stdout));
    run_from(job.first_route(gpu_can_crop), job, target, control)
}

/// Whether this is FFmpeg 8.0 or newer. Development builds have no version
/// number, but their libraries do.
fn is_ffmpeg_8(version: &str) -> bool {
    version
        .lines()
        .find_map(|line| line.strip_prefix("libavutil"))
        .and_then(|versions| versions.split('.').next()?.trim().parse::<u32>().ok())
        .is_some_and(|major| major >= 60)
}

fn run_from(route: Route, job: &Job, target: &Path, control: &Control) -> Result<Saved, Failure> {
    let error = |text: String| Failure::Error(text);
    let partial = partial_path(target);
    for path in [target, &partial] {
        if is_same_file(path, &job.clip.path) {
            return Err(error(
                "The export would overwrite the original video. Choose another name.".to_owned(),
            ));
        }
    }
    if let Some(problem) = job.problem() {
        return Err(error(problem.to_owned()));
    }
    // Opening an old partial file would write through a link to another file.
    remove(&partial)
        .map_err(|reason| error(format!("Could not replace {}: {reason}", partial.display())))?;

    let result = encode(route, job, &partial, control);
    if result.is_err() {
        // The error that led here matters more than one from cleaning up.
        let _ = remove(&partial);
    }
    let (route, bytes, warning) = result?;
    std::fs::rename(&partial, target).map_err(|reason| {
        error(format!(
            "The export is complete, but {} could not be replaced: {reason}. \
             The video is in {}.",
            target.display(),
            partial.display()
        ))
    })?;
    Ok(Saved {
        path: target.to_path_buf(),
        bytes,
        route,
        warning,
    })
}

/// Runs FFmpeg until it succeeds or there is nothing left to try. Returns the
/// route that worked, the size of the file and a warning.
fn encode(
    mut route: Route,
    job: &Job,
    output: &Path,
    control: &Control,
) -> Result<(Route, u64, Option<String>), Failure> {
    let mut bitrate = job.video_bitrate();
    let mut second_try = false;
    loop {
        control.update(|progress| {
            *progress = Progress {
                route: Some(route),
                second_try,
                ..Progress::default()
            };
        });
        let args = build_args(job, route, bitrate, output);
        if let Err(errors) = run_ffmpeg(&args, job.end - job.start, control)? {
            match route.next() {
                // Without a single frame, this route does not work on this PC.
                Some(next) if control.progress().frames == 0 => route = next,
                _ => return Err(Failure::Error(format!("The export failed.\n{errors}"))),
            }
            continue;
        }
        if control.progress().frames == 0 {
            return Err(Failure::Error(
                "The selected part of the clip has no video.".to_owned(),
            ));
        }

        let bytes = std::fs::metadata(output)
            .map_err(|error| Failure::Error(format!("Could not read the export: {error}")))?
            .len();
        let limit = job.settings.target_bytes().unwrap_or(f64::INFINITY);
        let excess = bytes as f64 / limit;
        if excess <= 1.0 {
            return Ok((route, bytes, None));
        }
        if second_try {
            let warning = "It is larger than you asked for, even after a second try.";
            return Ok((route, bytes, Some(warning.to_owned())));
        }
        second_try = true;
        bitrate = bitrate.map(|rate| rate / excess * SIZE_MARGIN);
    }
}

/// Runs FFmpeg once. Returns its last error messages if it fails.
fn run_ffmpeg(
    args: &[OsString],
    length: f64,
    control: &Control,
) -> Result<Result<(), String>, Failure> {
    let ffmpeg = tool_path("ffmpeg");
    let start_error = |error| Failure::Error(start_error(&ffmpeg, &error));
    let mut state = control.lock();
    if state.cancelled {
        return Err(Failure::Cancelled);
    }
    let mut child = tool_command(&ffmpeg)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(start_error)?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    state.child = Some(child);
    drop(state);

    // FFmpeg stops when a pipe is full, so both are read at the same time.
    let errors = thread::spawn(move || stderr.map(last_lines).unwrap_or_default());
    for line in stdout
        .into_iter()
        .flat_map(|out| BufReader::new(out).lines())
    {
        let Ok(line) = line else { break };
        control.update(|progress| progress.read(&line, length));
    }
    let errors = errors.join().unwrap_or_default();
    let child = control.lock().child.take();
    let status = child.map(|mut child| child.wait());
    if control.lock().cancelled {
        return Err(Failure::Cancelled);
    }
    match status {
        Some(Ok(status)) if status.success() => Ok(Ok(())),
        Some(Err(error)) => Err(start_error(error)),
        // x265 crashes silently on some very small sizes.
        _ if errors.is_empty() => Ok(Err("FFmpeg gave no reason.".to_owned())),
        _ => Ok(Err(errors)),
    }
}

/// Reads to the end and returns the last few lines that say something.
fn last_lines(stream: impl Read) -> String {
    const COUNT: usize = 6;
    // x265 and SVT-AV1 describe themselves, and FFmpeg's threads repeat that
    // they stop because of an error.
    const NOISE: [&str; 3] = ["[info]", "Task finished", "Terminating thread"];
    let mut lines = std::collections::VecDeque::with_capacity(COUNT + 1);
    for line in BufReader::new(stream).split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line).trim_end().to_owned();
        if line.is_empty() || NOISE.iter().any(|noise| line.contains(noise)) {
            continue;
        }
        lines.push_back(line);
        if lines.len() > COUNT {
            lines.pop_front();
        }
    }
    Vec::from(lines).join("\n")
}

/// `video.mp4` becomes `video.partial.mp4`. FFmpeg goes by the extension.
fn partial_path(target: &Path) -> PathBuf {
    let extension = target.extension().unwrap_or_default();
    let mut end = OsString::from("partial.");
    end.push(extension);
    target.with_extension(end)
}

/// Whether both paths lead to the same existing file.
fn is_same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        // Network drives keep the upper and lower case that they were opened with.
        (Ok(a), Ok(b)) => a == b || is_same_path(&a, &b),
        (Err(error), _) | (_, Err(error)) if error.kind() == io::ErrorKind::NotFound => false,
        // Some drives on Windows, such as RAM disks, cannot answer.
        _ => is_same_path(a, b),
    }
}

/// Compares two paths without looking at the disk.
fn is_same_path(a: &Path, b: &Path) -> bool {
    match (std::path::absolute(a), std::path::absolute(b)) {
        (Ok(a), Ok(b)) if cfg!(windows) => {
            a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        }
        (Ok(a), Ok(b)) => a == b,
        // Better to refuse than to risk the original.
        _ => true,
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use super::super::{
        probe::probe,
        testing::{Clip, clip_info, ffmpeg, run as run_command, scratch_dir, ssim, stream_info},
    };
    use super::*;

    const FULL_HD: Crop = crop(0, 0, 1920, 1080);

    const fn crop(x: u32, y: u32, w: u32, h: u32) -> Crop {
        Crop { x, y, w, h }
    }

    fn settings(container: Container, codec: Codec) -> Settings {
        let mut settings = Settings::default();
        settings.set_container(container);
        settings.set_codec(codec);
        settings
    }

    /// A job for a 1080p clip of 10 s that does not exist.
    fn job(crop: Crop, settings: Settings) -> Job {
        Job {
            clip: clip_info(1920, 1080),
            crop,
            start: 2.0,
            end: 5.0,
            settings,
        }
    }

    fn args(job: &Job, route: Route) -> String {
        let args = build_args(job, route, job.video_bitrate(), Path::new("OUT"));
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        args.join(" ")
            .replace(job.clip.path.to_str().unwrap(), "SRC")
    }

    #[track_caller]
    fn assert_contains(text: &str, parts: &[&str]) {
        for part in parts {
            assert!(text.contains(part), "no {part:?} in {text:?}");
        }
    }

    // Arguments

    /// Puts the frames of a 30 fps clip on even times.
    const EVEN: &str = "settb=AVTB,setpts=(round(STARTPTS*TB*390000/1000)\
                        +round((PTS-STARTPTS)*TB*390000/1000))*1000/390000/TB,";

    #[test]
    fn full_gpu_command() {
        let job = job(crop(480, 270, 960, 540), Settings::default());
        assert_eq!(
            args(&job, Route::FullGpu).replace(EVEN, "EVEN,"),
            "-y -nostdin -v error -progress pipe:1 -nostats \
             -hwaccel cuda -hwaccel_output_format cuda -ss 1.995000 -i SRC \
             -map 0:v:0 -map 0:a:0? -map_chapters -1 \
             -vf trim=end=3.000000,EVEN,crop=960:540:480:270,\
             scale_cuda=1920:1080:interp_algo=bicubic:passthrough=0:format=yuv420p,setsar=1 \
             -fps_mode vfr -enc_time_base 1000:390000 \
             -bsf:v setts=pts=PTS:\
             dts=if(eq(NEXT_PTS\\,NOPTS)\\,max(DTS\\,PTS-STARTPTS+STARTDTS)\\,DTS):\
             duration=0*st(0\\,max(ld(0)\\,min(PTS+DURATION\\,3.000000/TB)))\
             +if(eq(NEXT_PTS\\,NOPTS)\\,max(min(DURATION\\,3.000000/TB-PTS)\\,\
             ld(0)-STARTPTS+STARTDTS-max(DTS\\,PTS-STARTPTS+STARTDTS))\\,\
             min(DURATION\\,3.000000/TB-PTS)) \
             -c:v h264_nvenc -preset p5 -rc vbr -cq 21 -b:v 0 \
             -af atrim=end=3.000000 -c:a aac -aac_coder fast -b:a 192k -movflags +faststart OUT"
        );
    }

    #[test]
    fn mixed_and_cpu_commands() {
        let job = job(crop(0, 0, 1080, 1080), Settings::default());
        let rest = "-ss 1.995000 -i SRC -map 0:v:0 -map 0:a:0? -map_chapters -1 \
                    -vf trim=end=3.000000,EVEN,crop=1080:1080:0:0,\
                    scale=1080:1080:flags=bicubic,setsar=1,format=yuv420p";
        let rest = &rest.replace("EVEN,", EVEN);
        assert_contains(
            &args(&job, Route::Mixed),
            &[&format!("-hwaccel cuda {rest}"), " -c:v h264_nvenc "],
        );
        let cpu = args(&job, Route::Cpu);
        assert_contains(&cpu, &[rest, " -c:v libx264 -crf 21 "]);
        assert!(!cpu.contains("cuda") && !cpu.contains("nvenc"));
    }

    #[test]
    fn every_container_and_codec() {
        let gpu = |encoder| format!("-c:v {encoder} -preset p5 -rc vbr -cq");
        let aac = "-c:a aac -aac_coder fast -b:a 192k";
        let opus = ",aformat=channel_layouts=7.1|5.1|stereo|mono -c:a libopus -b:a 128k";
        let hdr_formats = "format=yuv420p|yuv420p10le|p010le";
        let mut checked = 0;
        for container in Container::ALL {
            for &codec in container.codecs() {
                let job = job(FULL_HD, settings(container, codec));
                let first = job.first_route(true);
                let cpu = args(&job, Route::Cpu);
                let encoder: &[&str] = match codec {
                    Codec::H264 => &["-c:v libx264 -crf 21", "format=yuv420p "],
                    Codec::Hevc => &["-c:v libx265 -crf 24", hdr_formats],
                    Codec::Av1 => &["-c:v libsvtav1 -preset 8 -crf 30", hdr_formats],
                    Codec::Vp9 => &["-c:v libvpx-vp9 -b:v 0", "-crf 31", "format=yuv420p "],
                    Codec::ProRes => &["-c:v prores_ks -profile:v 3", "format=yuv422p10le"],
                    Codec::Gif => &["-c:v gif", "palettegen=stats_mode=diff"],
                };
                assert_contains(&cpu, encoder);
                assert_contains(
                    &cpu,
                    &[match (container, codec) {
                        (Container::Gif, _) => " -an",
                        (Container::WebM, _) => opus,
                        (_, Codec::ProRes) => "-c:a pcm_s16le",
                        _ => aac,
                    }],
                );
                let nvenc = match codec {
                    Codec::H264 => Some("h264_nvenc"),
                    Codec::Hevc => Some("hevc_nvenc"),
                    Codec::Av1 => Some("av1_nvenc"),
                    _ => None,
                };
                if let Some(nvenc) = nvenc {
                    assert_eq!(first, Route::FullGpu);
                    let full = args(&job, first);
                    assert_contains(&full, &[&gpu(nvenc)]);
                    // 10 bits must stay 10 bits, except for H.264.
                    assert_eq!(full.contains("format=yuv420p"), codec == Codec::H264);
                } else {
                    assert_eq!(first, Route::Cpu);
                }
                let apple = matches!(container, Container::Mp4 | Container::Mov);
                assert_eq!(cpu.contains("+faststart"), apple);
                assert_eq!(cpu.contains("-tag:v hvc1"), apple && codec == Codec::Hevc);
                checked += 1;
            }
        }
        assert_eq!(checked, 13);
    }

    #[test]
    fn the_gpu_scaler_never_skips_the_crop() {
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            for crop in [FULL_HD, crop(480, 270, 960, 540), crop(0, 0, 608, 1080)] {
                let job = job(crop, settings(Container::Mkv, codec));
                assert_contains(
                    &args(&job, Route::FullGpu),
                    &["passthrough=0", "interp_algo=bicubic"],
                );
            }
        }
    }

    #[test]
    fn clips_that_the_gpu_would_crop_wrongly_start_on_the_mixed_route() {
        type Change = fn(&mut ClipInfo);
        let changes: [Change; 7] = [
            |clip| clip.rotated = true,
            |clip| clip.square_pixels = false,
            |clip| clip.interlaced = true,
            |clip| clip.hdr = true,
            |clip| clip.stored_crop = Some(FULL_HD),
            |clip| clip.colour.is_rgb = true,
            |clip| clip.colour.has_alpha = true,
        ];
        let plain = job(FULL_HD, Settings::default());
        assert_eq!(plain.first_route(true), Route::FullGpu);
        assert_eq!(plain.first_route(false), Route::Mixed);
        for change in changes {
            let mut job = plain.clone();
            change(&mut job.clip);
            assert_eq!(job.first_route(true), Route::Mixed);
        }
        // HEVC and AV1 keep HDR.
        for codec in [Codec::Hevc, Codec::Av1] {
            let mut job = job(FULL_HD, settings(Container::Mp4, codec));
            job.clip.hdr = true;
            assert_eq!(job.first_route(true), Route::FullGpu);
            assert!(!args(&job, Route::Cpu).contains("tonemap"));
        }
    }

    #[test]
    fn sizes_below_the_nvenc_minimum_start_on_the_cpu() {
        for (codec, w, h) in [
            (Codec::H264, 146, 50),
            (Codec::Hevc, 130, 34),
            (Codec::Av1, 130, 66),
        ] {
            let route =
                |w, h| job(crop(0, 0, w, h), settings(Container::Mp4, codec)).first_route(true);
            assert_eq!(route(w, h), Route::FullGpu);
            assert_eq!(route(w - 2, h), Route::Cpu);
            assert_eq!(route(w, h - 2), Route::Cpu);
        }
        // What counts is the size of the output.
        let mut zoom = job(crop(0, 0, 64, 36), Settings::default());
        assert_eq!(zoom.first_route(true), Route::FullGpu);
        zoom.settings.container = Container::Gif;
        zoom.settings.codec = Codec::Gif;
        assert_eq!(zoom.first_route(true), Route::Cpu);
    }

    #[test]
    fn fps_goes_between_the_crop_and_the_scaler() {
        let mut job = job(crop(0, 0, 1080, 1080), Settings::default());
        job.settings.fps = Some(24);
        assert_contains(
            &args(&job, Route::FullGpu),
            &["crop=1080:1080:0:0,fps=24,trim=end=3.000000,scale_cuda="],
        );
        assert_contains(
            &args(&job, Route::Cpu),
            &["crop=1080:1080:0:0,fps=24,trim=end=3.000000,scale="],
        );
    }

    #[test]
    fn gif_command() {
        let mut job = job(FULL_HD, settings(Container::Gif, Codec::Gif));
        let filters = |fps: &str| {
            format!(
                "-vf trim=end=3.000000,crop=1920:1080:0:0,{fps},scale=480:270:flags=lanczos,\
                 setsar=1,split[a][b];[a]palettegen=stats_mode=diff[p];\
                 [b][p]paletteuse=dither=bayer -fps_mode vfr "
            )
        };
        let cpu = args(&job, Route::Cpu);
        assert_contains(&cpu, &[&filters("fps=15,trim=end=3.000000")]);
        assert_contains(&cpu, &["-c:v gif -an OUT"]);
        // Players slow down anything faster than 50 fps, also for a while.
        job.settings.fps = None;
        let select = "settb=1/100,select='isnan(prev_selected_pts)+gte(pts-prev_selected_pts,2)'";
        assert_contains(&args(&job, Route::Cpu), &[&filters(select)]);
        for (fps, clip_fps) in [(Some(60), 30.0), (None, 59.94)] {
            job.settings.fps = fps;
            job.clip.fps = clip_fps;
            assert_contains(
                &args(&job, Route::Cpu),
                &[&filters("fps=50,trim=end=3.000000")],
            );
        }
    }

    #[test]
    fn ticks_are_a_fraction_of_a_frame() {
        let mut job = job(FULL_HD, Settings::default());
        for (fps, ticks) in [
            (60.0, "1000:360000"),
            (60000.0 / 1001.0, "1001:360000"),
            (24000.0 / 1001.0, "1001:384000"),
            (25.0, "1000:400000"),
            (33.0042, "1000:396048"),
            // Half a frame, or frames would fall together.
            (240.0, "1000:480000"),
            // One picture that is shown for 40 minutes.
            (1.0 / 2400.0, "1000:400000"),
        ] {
            job.clip.fps = fps;
            assert_contains(
                &args(&job, Route::Cpu),
                &[&format!("-enc_time_base {ticks} ")],
            );
        }
        job.settings.fps = Some(24);
        assert_contains(&args(&job, Route::Cpu), &["-enc_time_base 1000:384000 "]);
    }

    #[test]
    fn every_way_of_seeking() {
        let mut job = job(FULL_HD, Settings::default());
        (job.start, job.end) = (20.005, 25.005);
        // An older FFmpeg starts the clock of a Matroska file early.
        job.clip.time_offset = 0.023;
        assert_contains(
            &args(&job, Route::Cpu),
            &[
                " -ss 20.023000 -i SRC",
                &format!("-vf trim=end=5.000000,{EVEN}crop"),
                "-af atrim=end=5.000000 ",
            ],
        );
        job.start = 0.0;
        let from_start = args(&job, Route::Cpu);
        assert_contains(
            &from_start,
            &[&format!("-vf trim=end=25.023000,{EVEN}crop")],
        );
        assert!(!from_start.contains("-ss"));

        job.start = 20.005;
        job.clip.seeking = Seeking::Loose;
        job.clip.time_offset = 1.4;
        assert_contains(
            &args(&job, Route::Cpu),
            &[
                " -copyts -ss 9.000000 -i SRC",
                "-vf trim=start=21.400000:end=26.400000,setpts=PTS-(21.400000)/TB,",
                "-af atrim=start=21.400000:end=26.400000,asetpts=PTS-(21.400000)/TB ",
            ],
        );
        job.clip.seeking = Seeking::FromStart;
        job.clip.time_offset = 0.0;
        let decoded = args(&job, Route::Cpu);
        assert_contains(
            &decoded,
            &[
                "-vf setpts=PTS-STARTPTS,trim=start=20.000000:end=25.000000,setpts=",
                "-af atrim=start=20.000000:end=25.000000,asetpts=",
            ],
        );
        assert!(!decoded.contains("-ss") && !decoded.contains("-copyts"));
    }

    #[test]
    fn colours_that_the_file_leaves_open_are_filled_in() {
        let filters = |job: &Job, route| {
            let args = args(job, route);
            let (_, filters) = args.split_once("-vf trim=end=3.000000,").unwrap();
            filters.replace(EVEN, "")
        };
        let small = crop(0, 0, 640, 480);
        let mut untagged = job(small, Settings::default());
        assert!(filters(&untagged, Route::Cpu).starts_with("crop="));
        untagged.clip.colour.has_matrix = false;
        // Players would take the small picture for standard definition.
        for route in [Route::FullGpu, Route::Mixed, Route::Cpu] {
            assert!(filters(&untagged, route).starts_with("setparams=colorspace=bt709,crop="));
        }
        untagged.crop = FULL_HD;
        assert!(filters(&untagged, Route::Cpu).starts_with("crop="));
        // Players ignore a wrong name, but some encoders do not.
        untagged.clip.colour.wrong_matrix = true;
        assert!(filters(&untagged, Route::Cpu).starts_with("setparams=colorspace=bt709,crop="));
        untagged.clip.colour.wrong_matrix = false;
        untagged.settings.set_container(Container::Gif);
        assert!(filters(&untagged, Route::Cpu).starts_with("setparams=colorspace=bt709,crop="));
        // They guess by the stored size, which here is that of a rotated clip.
        untagged.clip.stored_size = (640, 480);
        assert!(filters(&untagged, Route::Cpu).starts_with("setparams=colorspace=smpte170m,crop="));

        let mut hdr = job(FULL_HD, Settings::default());
        hdr.clip.hdr = true;
        hdr.clip.colour.has_matrix = false;
        assert!(filters(&hdr, Route::Cpu).starts_with("setparams=colorspace=bt2020nc,crop="));
        hdr.clip.colour.has_primaries = false;
        let both = "setparams=color_primaries=bt2020:colorspace=bt2020nc,crop=";
        assert!(filters(&hdr, Route::Cpu).starts_with(both));
        hdr.clip.colour.is_rgb = true;
        let primaries = "setparams=color_primaries=bt2020,crop=";
        assert!(filters(&hdr, Route::Cpu).starts_with(primaries));

        let mut rgb = job(small, Settings::default());
        rgb.clip.colour.is_rgb = true;
        rgb.clip.colour.has_matrix = false;
        let to_yuv = ":out_color_matrix=bt709:out_range=tv,setparams=colorspace=bt709,setsar=1";
        assert_contains(&filters(&rgb, Route::Cpu), &[to_yuv]);
        assert!(!args(&rgb, Route::Cpu).contains("premultiply"));
        rgb.clip.colour.has_alpha = true;
        assert_contains(
            &filters(&rgb, Route::Cpu),
            &["premultiply=inplace=1,scale="],
        );
        rgb.settings.set_container(Container::Gif);
        let gif = filters(&rgb, Route::Cpu);
        assert!(!gif.contains("premultiply") && !gif.contains("bt709"));
    }

    #[test]
    fn unusual_audio_channels_are_converted() {
        let mut job = job(FULL_HD, Settings::default());
        for (channels, is_converted) in [
            (Some("mono"), false),
            (Some("5.1(side)"), false),
            (Some("7.1"), true),
            (Some("1 channels (FL)"), true),
            (None, true),
        ] {
            job.clip.channels = channels.map(str::to_owned);
            let args = args(&job, Route::Cpu);
            assert_eq!(args.contains(COMMON_LAYOUT), is_converted, "{channels:?}");
        }
    }

    #[test]
    fn display_pixels_come_before_the_crop() {
        let mut job = job(crop(0, 0, 1080, 1080), Settings::default());
        job.clip.square_pixels = false;
        assert_contains(
            &args(&job, Route::Mixed),
            &[&format!(
                "-vf trim=end=3.000000,{EVEN}scale=1920:1080:flags=bicubic,setsar=1,\
                 crop=1080:1080:0:0,"
            )],
        );
    }

    #[test]
    fn hdr_becomes_sdr_after_the_scaler() {
        for (codec, format) in [
            (Codec::H264, "yuv420p "),
            (Codec::Vp9, "yuv420p "),
            (Codec::ProRes, "yuv422p10le "),
        ] {
            let mut job = job(FULL_HD, Settings::default());
            job.settings.codec = codec;
            job.clip.hdr = true;
            let expected = format!(
                "setsar=1,zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                 tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format={format}"
            );
            assert_contains(&args(&job, Route::Cpu), &[&expected]);
        }
    }

    #[test]
    fn target_size_sets_the_bitrate() {
        let mut job = job(FULL_HD, Settings::default());
        job.settings.limit_size = true;
        job.settings.megabytes = 2.0;
        // 2,000,000 bytes in 3 s, less 128 kb/s for the audio.
        let bitrate = 2e6 * 8.0 * 0.97 / 3.0 - 128_000.0;
        let rates = format!("-b:v {bitrate:.0} -maxrate {bitrate:.0} -bufsize {bitrate:.0}");
        let gpu = args(&job, Route::FullGpu);
        assert_contains(
            &gpu,
            &[
                &format!("{rates} -multipass fullres"),
                "-c:a aac -aac_coder fast -b:a 128k",
            ],
        );
        assert!(!gpu.contains("-cq"));
        assert_contains(&args(&job, Route::Cpu), &[&format!("-c:v libx264 {rates}")]);

        job.settings.codec = Codec::Av1;
        let av1 = args(&job, Route::Cpu);
        assert_contains(&av1, &[&format!("-b:v {bitrate:.0} ")]);
        assert!(!av1.contains("-maxrate") && !av1.contains("-crf"));

        job.settings.mute = true;
        assert_eq!(job.video_bitrate(), Some(2e6 * 8.0 * 0.97 / 3.0));
        // The setting is hidden for other codecs and must do nothing.
        job.settings.codec = Codec::Vp9;
        assert_eq!(job.video_bitrate(), None);
        assert_contains(&args(&job, Route::Cpu), &["-crf 21"]);
    }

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
    fn mute_drops_the_audio() {
        let mut job = job(FULL_HD, Settings::default());
        job.settings.mute = true;
        let args = args(&job, Route::Cpu);
        assert_contains(&args, &[" -an "]);
        assert!(!args.contains("0:a") && !args.contains("-c:a"));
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

    #[test]
    fn reads_the_ffmpeg_version() {
        let version = |avutil: &str| format!("ffmpeg version N\nlibavutil      {avutil}\n");
        assert!(!is_ffmpeg_8(&version("58. 29.100 / 58. 29.100")));
        assert!(!is_ffmpeg_8(&version("59. 39.100 / 59. 39.100")));
        assert!(is_ffmpeg_8(&version("60.  8.100 / 60.  8.100")));
        assert!(!is_ffmpeg_8("nonsense"));
    }

    #[test]
    fn reads_the_progress() {
        let mut progress = Progress::default();
        for line in [
            "frame=60",
            "out_time_us=N/A",
            "speed=N/A",
            "progress=continue",
        ] {
            progress.read(line, 4.0);
        }
        assert_eq!((progress.frames, progress.fraction), (60, 0.0));
        for line in ["frame=90", "out_time_us=1000000", "speed= 8.2x"] {
            progress.read(line, 4.0);
        }
        assert_eq!((progress.frames, progress.fraction), (90, 0.25));
        assert_eq!(progress.speed, Some(8.2));
        progress.read("out_time_us=4100000", 4.0);
        assert_eq!(progress.fraction, 1.0);
    }

    #[test]
    fn partial_files_keep_the_extension() {
        let partial = |path| partial_path(Path::new(path));
        assert_eq!(partial("a/b.mp4"), Path::new("a/b.partial.mp4"));
        assert_eq!(partial("a/b.c.gif"), Path::new("a/b.c.partial.gif"));
    }

    #[test]
    fn paths_are_compared_without_the_disk() {
        let same = |a: &str, b: &str| is_same_path(Path::new(a), Path::new(b));
        assert!(same("a/b.mp4", "a/./b.mp4"));
        assert!(!same("a/b.mp4", "a/c.mp4"));
        assert_eq!(same("a/b.mp4", "A/B.MP4"), cfg!(windows));
        let share = |path| format!(r"\\?\UNC\{path}\a.mp4");
        assert_eq!(
            same(&share(r"NAS\Videos"), &share(r"nas\videos")),
            cfg!(windows)
        );
        // A file that does not exist yet is not the original.
        assert!(!is_same_file(Path::new("missing"), Path::new("missing")));
    }

    // Exports

    /// Makes a job for the whole of a real clip. The quality is high, so that
    /// only mistakes make a difference.
    fn real_job(clip: &Path, crop: Crop, mut settings: Settings) -> Job {
        let clip = probe(clip).unwrap();
        settings.quality = 6;
        Job {
            crop,
            start: 0.0,
            end: clip.duration,
            settings,
            clip,
        }
    }

    fn export(job: &Job, route: Route, target: &Path) -> Result<Saved, Failure> {
        run_from(route, job, target, &Control::new(|| ()))
    }

    /// What the export should look like, without loss.
    fn reference(job: &Job, dir: &Path, filters: &str) -> PathBuf {
        let path = dir.join("reference.mkv");
        run_command(
            ffmpeg()
                .arg("-i")
                .arg(&job.clip.path)
                .args(["-vf", filters, "-an", "-c:v", "ffv1"])
                .arg(&path),
        );
        path
    }

    /// The names of the files in a folder.
    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Exports a crop in one container with every codec and compares it with a
    /// reference.
    fn check_container(container: Container) {
        let dir = scratch_dir(&format!("export-{}", container.extension()));
        let clip = Clip::new(320, 180).create(&dir, "clip.mp4");
        for &codec in container.codecs() {
            let mut settings = settings(container, codec);
            settings.resolution = Resolution::Auto;
            settings.fps = None;
            let mut job = real_job(&clip, crop(80, 20, 160, 160), settings);
            job.start = 0.5;
            job.end = 1.5;
            let target = dir.join(format!("{}.{}", codec.label(), container.extension()));
            let saved = export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(saved.path, target);
            assert_eq!((saved.route, saved.warning), (Route::Cpu, None));
            assert_eq!(saved.bytes, target.metadata().unwrap().len());

            let info = stream_info(&target);
            let name = match codec {
                Codec::H264 => "h264",
                Codec::Hevc => "hevc",
                Codec::Av1 => "av1",
                Codec::Vp9 => "vp9",
                Codec::ProRes => "prores",
                Codec::Gif => "gif",
            };
            let audio = match (container, codec) {
                (Container::Gif, _) => None,
                (Container::WebM, _) => Some("opus"),
                (_, Codec::ProRes) => Some("pcm_s16le"),
                _ => Some("aac"),
            };
            assert_eq!(info.video["codec_name"], name);
            assert_eq!(info.audio_codec.as_deref(), audio);
            assert_eq!(
                (&info.video["width"], &info.video["height"]),
                (&160.into(), &160.into())
            );
            assert_eq!(info.frames, 30, "{codec:?}");
            let duration = probe(&target).unwrap().duration;
            assert!((duration - 1.0).abs() < 0.06, "{codec:?}: {duration} s");

            let filters = "trim=start_frame=15:end_frame=45,crop=160:160:80:20";
            let score = ssim(&target, &reference(&job, &dir, filters));
            // GIF has only 256 colours.
            let least = if codec == Codec::Gif { 0.85 } else { 0.95 };
            assert!(score > least, "{codec:?}: {score}");
        }
        assert!(!files(&dir).iter().any(|name| name.contains("partial")));
    }

    #[test]
    fn exports_mp4() {
        check_container(Container::Mp4);
    }

    #[test]
    fn exports_mkv() {
        check_container(Container::Mkv);
    }

    #[test]
    fn exports_mov() {
        check_container(Container::Mov);
    }

    #[test]
    fn exports_webm() {
        check_container(Container::WebM);
    }

    #[test]
    fn exports_gif() {
        check_container(Container::Gif);
    }

    #[test]
    fn a_zoom_is_scaled_up_to_the_source_size() {
        let dir = scratch_dir("export-zoom");
        let clip = Clip::new(320, 180).seconds(0.5).create(&dir, "clip.mp4");
        let job = real_job(&clip, crop(102, 40, 82, 46), Settings::default());
        let target = dir.join("zoom.mp4");
        export(&job, Route::Cpu, &target).unwrap();
        let info = stream_info(&target);
        assert_eq!(
            (&info.video["width"], &info.video["height"]),
            (&320.into(), &180.into())
        );
        assert_eq!(info.video["sample_aspect_ratio"], "1:1");
        let filters = "crop=82:46:102:40,scale=320:180:flags=bicubic,setsar=1";
        assert!(ssim(&target, &reference(&job, &dir, filters)) > 0.95);
    }

    /// Copies a clip and marks it as turned by 90 degrees.
    fn rotate(clip: &Path, output: &Path) -> PathBuf {
        run_command(
            ffmpeg()
                .args(["-display_rotation", "90", "-i"])
                .arg(clip)
                .args(["-c", "copy"])
                .arg(output),
        );
        output.to_path_buf()
    }

    #[test]
    fn rotated_and_oblong_clips_are_cropped_as_displayed() {
        let dir = scratch_dir("export-display");
        let plain = Clip::new(320, 180).seconds(0.5).create(&dir, "plain.mp4");
        let rotated = rotate(&plain, &dir.join("rotated.mp4"));
        let oblong = Clip::from_source("testsrc2=size=160x180:rate=30,setsar=2")
            .seconds(0.5)
            .create(&dir, "oblong.mp4");
        for (clip, crop, filters) in [
            (rotated, crop(10, 200, 160, 80), "crop=160:80:10:200"),
            (
                oblong,
                crop(100, 20, 200, 100),
                "scale=320:180:flags=bicubic,setsar=1,crop=200:100:100:20",
            ),
        ] {
            let job = real_job(&clip, crop, Settings::default());
            assert_eq!(job.first_route(true), Route::Mixed);
            let target = dir.join("out.mp4");
            export(&job, Route::Cpu, &target).unwrap();
            let exported = probe(&target).unwrap();
            assert_eq!((exported.width, exported.height), (crop.w, crop.h));
            assert!(!exported.rotated && exported.square_pixels);
            let score = ssim(&target, &reference(&job, &dir, filters));
            assert!(score > 0.95, "{}: {score}", clip.display());
        }
    }

    #[test]
    fn hdr_is_kept_or_converted() {
        let dir = scratch_dir("export-hdr");
        let clip = hdr_clip(&dir, 160, 90);
        assert!(probe(&clip).unwrap().hdr);
        for (codec, format, transfer) in [
            (Codec::Hevc, "yuv420p10le", "smpte2084"),
            (Codec::Av1, "yuv420p10le", "smpte2084"),
            (Codec::H264, "yuv420p", "bt709"),
            (Codec::Vp9, "yuv420p", "bt709"),
        ] {
            let job = real_job(&clip, crop(0, 0, 90, 90), settings(Container::Mkv, codec));
            let target = dir.join("out.mkv");
            export(&job, Route::Cpu, &target).unwrap();
            let video = stream_info(&target).video;
            assert_eq!(video["pix_fmt"], format, "{codec:?}");
            assert_eq!(video["color_transfer"], transfer, "{codec:?}");
        }
    }

    /// 10-bit HEVC with the tags of HDR10.
    fn hdr_clip(dir: &Path, width: u32, height: u32) -> PathBuf {
        let tags = "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";
        Clip::from_source(&format!(
            "testsrc2=size={width}x{height}:rate=30,format=yuv420p10le,{tags}"
        ))
        .seconds(0.5)
        .output(&["-c:v", "libx265", "-x265-params", "log-level=error"])
        .args(&["-crf", "10", "-color_primaries", "bt2020"])
        .args(&["-color_trc", "smpte2084", "-colorspace", "bt2020nc"])
        .create(dir, "hdr.mkv")
    }

    #[test]
    fn pictures_without_yuv_become_ordinary_video() {
        let dir = scratch_dir("export-rgb");
        let clip = Clip::new(160, 90).seconds(0.2).silent().output(&[]);
        let job = real_job(
            &clip.create(&dir, "clip.gif"),
            crop(0, 0, 90, 90),
            settings(Container::Mp4, Codec::Hevc),
        );
        let target = dir.join("out.mp4");
        export(&job, Route::Cpu, &target).unwrap();
        let video = stream_info(&target).video;
        assert_eq!(video["pix_fmt"], "yuv420p");
        assert_eq!(video["codec_tag_string"], "hvc1");
    }

    #[test]
    fn surround_sound_fits_into_webm() {
        let dir = scratch_dir("export-surround");
        let clip = Clip::new(160, 90)
            .seconds(0.3)
            .args(&["-af", "aformat=channel_layouts=5.1(side)", "-c:a", "ac3"])
            .create(&dir, "clip.mkv");
        let job = real_job(
            &clip,
            crop(0, 0, 90, 90),
            settings(Container::WebM, Codec::Vp9),
        );
        let target = dir.join("out.webm");
        export(&job, Route::Cpu, &target).unwrap();
        assert_eq!(stream_info(&target).audio_codec.as_deref(), Some("opus"));
    }

    /// Every frame has its own brightness, so that it can be recognised.
    fn numbered_frames(output: &Path) -> Vec<u32> {
        let grey = run_command(
            ffmpeg()
                .arg("-i")
                .arg(output)
                .args(["-map", "0:v", "-fps_mode", "passthrough"])
                .args(["-vf", "crop=16:16,scale=1:1:flags=area"])
                .args(["-pix_fmt", "gray", "-f", "rawvideo", "-"]),
        );
        let number = |level: &u8| (f64::from(*level) / 2.0).round() as u32;
        grey.iter().map(number).collect()
    }

    #[test]
    fn cuts_on_the_frames_that_the_preview_shows() {
        let dir = scratch_dir("export-cut");
        let source = "color=black:size=64x64:rate=30000/1001,format=gray,\
                      geq=lum=2*mod(N\\,110)+16";
        // Few keyframes, reordered frames, and audio that starts before the video.
        let clip = Clip::from_source(source)
            .seconds(3.4)
            .args(&["-preset", "medium", "-bf", "2", "-g", "40", "-crf", "1"]);
        for extension in ["mp4", "mkv", "mov", "avi", "ts", "m2ts", "mpg", "flv"] {
            let clip = if extension == "mpg" {
                let mpeg2 = ["-c:v", "mpeg2video", "-q:v", "1", "-bf", "2", "-g", "15"];
                Clip::from_source(source)
                    .seconds(3.4)
                    .output(&mpeg2)
                    .args(&["-pix_fmt", "yuv420p", "-c:a", "mp2"])
                    .create(&dir, "clip.mpg")
            } else {
                clip.create(&dir, &format!("clip.{extension}"))
            };
            let all = numbered_frames(&clip);
            assert_eq!(all.len(), 102, "{extension}");
            let whole = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
            let at = |frame: u32| match frame {
                0 => 0.0,
                frame => whole.clip.first_frame + f64::from(frame) * 1001.0 / 30000.0,
            };
            for (start, end) in [(0, 45), (1, 2), (50, 73), (99, 101)] {
                for mute in [false, true] {
                    let mut job = whole.clone();
                    (job.start, job.end) = (at(start), at(end));
                    job.settings.mute = mute;
                    let target = dir.join("out.mp4");
                    export(&job, Route::Cpu, &target).unwrap();
                    assert_eq!(
                        numbered_frames(&target),
                        all[start as usize..end as usize],
                        "{extension}, frames {start} to {end}, mute: {mute}"
                    );
                }
            }
        }
    }

    /// 30 fps, but nothing new between 1 and 4 s, as in a screen recording. The
    /// brightness tells the frames apart.
    fn clip_with_a_pause(dir: &Path, name: &str) -> PathBuf {
        let source = "color=black:size=64x64:rate=30,format=gray,geq=lum=2*mod(N\\,110)+16,\
                      select='lt(n,31)+gte(n,120)'";
        Clip::from_source(source)
            .seconds(6.0)
            .args(&["-crf", "1", "-fps_mode", "passthrough"])
            .create(dir, name)
    }

    /// Runs `ffprobe` and returns the numbers it prints.
    fn numbers(path: &Path, stream: &str, entries: &str) -> Vec<f64> {
        let output = run_command(
            tool_command(&tool_path("ffprobe"))
                .args(["-v", "error", "-select_streams", stream])
                .args(["-show_entries", entries, "-of", "csv=p=0"])
                .arg(path),
        );
        let output = String::from_utf8(output).unwrap();
        output
            .split([',', '\n'])
            .filter_map(|number| number.trim().parse().ok())
            .collect()
    }

    /// When each video frame is shown.
    fn times(path: &Path) -> Vec<f64> {
        let mut times = numbers(path, "v:0", "packet=pts_time");
        times.sort_by(f64::total_cmp);
        times
    }

    /// The shortest and the longest time between two frames.
    fn steps(path: &Path) -> (f64, f64) {
        times(path)
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .fold((f64::INFINITY, 0.0), |(shortest, longest), step| {
                (step.min(shortest), step.max(longest))
            })
    }

    /// When a stream of an MP4 ends.
    fn end(path: &Path, stream: &str) -> f64 {
        numbers(path, stream, "stream=start_time,duration")
            .iter()
            .sum()
    }

    #[test]
    fn exports_end_at_the_out_point_despite_pauses() {
        let dir = scratch_dir("export-pause");
        for name in ["clip.mp4", "clip.mkv"] {
            let clip = clip_with_a_pause(&dir, name);
            let whole = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
            let target = dir.join("out.mp4");
            let run = |start, end, fps| {
                let mut job = whole.clone();
                (job.start, job.end, job.settings.fps) = (start, end, fps);
                export(&job, Route::Cpu, &target).map(|_| times(&target))
            };
            // The first frame comes a second after the in point.
            let video = run(3.0, 4.5, None).unwrap();
            assert_eq!(video.len(), 15, "{name}");
            assert!((video[0] - 1.0).abs() < 0.01, "{name}: {}", video[0]);
            assert_eq!(numbered_frames(&target)[0], 120 % 110 + 8, "{name}");
            // The last frame lasts longer than the selection.
            for fps in [None, Some(30), Some(15)] {
                let count = run(0.5, 3.0, fps).unwrap().len();
                let end = end(&target, "v:0");
                if let Some(fps) = fps {
                    let expected = (fps * 5).div_ceil(2) as usize;
                    // FFmpeg 6.1 makes one less from Matroska.
                    assert!(count.abs_diff(expected) <= 1, "{name}, {fps}: {count}");
                } else {
                    assert_eq!(count, 16, "{name}");
                    if name == "clip.mkv" {
                        // Matroska does not say how long a frame lasts, so the
                        // video ends with the last new frame.
                        assert!(end < 2.55, "{end}");
                        continue;
                    }
                }
                assert!((end - 2.5).abs() < 0.05, "{name}, {fps:?}: {end}");
            }
            let nothing = run(2.0, 3.0, None).unwrap_err();
            assert!(matches!(nothing, Failure::Error(text) if text.contains("no video")));
        }
    }

    #[test]
    fn a_pause_at_the_end_is_kept_whatever_the_frame_order() {
        let dir = scratch_dir("export-pause-order");
        let source = "testsrc2=size=128x64:rate=30,select='lt(mod(t,4),1.5)'";
        let clip = Clip::from_source(source)
            .silent()
            .seconds(9.0)
            .args(&["-fps_mode", "passthrough"])
            .create(&dir, "clip.mp4");
        for (container, codec) in [
            (Container::Mp4, Codec::H264),
            (Container::Mp4, Codec::Hevc),
            (Container::Mov, Codec::Hevc),
        ] {
            let mut job = real_job(&clip, crop(0, 0, 128, 64), settings(container, codec));
            job.settings.quality = 28;
            let target = dir.join(format!("out.{}", container.extension()));
            // The last one ends a few frames after the pause.
            for (start, length) in [(0.0, 3.5), (0.5, 2.5), (0.0, 4.06), (0.0, 7.5)] {
                (job.start, job.end) = (start, start + length);
                export(&job, Route::Cpu, &target).unwrap();
                let end = end(&target, "v:0");
                assert!((end - length).abs() < 0.04, "{codec:?} {length}: {end}");
            }
        }
    }

    /// How long an MP4 or MOV is according to its header, in seconds. Some
    /// players go by this and not by the streams.
    fn header_length(path: &Path) -> f64 {
        let bytes = std::fs::read(path).unwrap();
        let header = bytes.windows(4).position(|name| name == b"mvhd").unwrap();
        let number = |at: usize| {
            let at = header + at;
            u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
        };
        assert_eq!(number(4), 0, "version");
        f64::from(number(20)) / f64::from(number(16))
    }

    #[test]
    fn pauses_near_both_ends_keep_the_length() {
        let dir = scratch_dir("export-pause-edges");
        for (name, frames, length) in [
            (
                "slides",
                "eq(n,0)+eq(n,60)+eq(n,150)+eq(n,195)+eq(n,270)",
                8.0,
            ),
            ("typing", "lt(t,1.01)+eq(n,60)+eq(n,90)+gte(t,4.98)", 5.05),
        ] {
            // The picture changes completely near the end, as with a new window.
            let source = format!(
                "testsrc2=size=128x64:rate=30:duration=9.5,select='{frames}',\
                 negate=enable='gte(t,6.4)'"
            );
            let clip = Clip::from_source(&source)
                .silent()
                .seconds(9.5)
                .args(&["-fps_mode", "passthrough"])
                .create(&dir, &format!("{name}.mp4"));
            for (container, codec) in [
                (Container::Mp4, Codec::H264),
                (Container::Mp4, Codec::Hevc),
                (Container::Mov, Codec::Hevc),
            ] {
                let mut job = real_job(&clip, crop(0, 0, 128, 64), settings(container, codec));
                job.end = length;
                let target = dir.join(format!("out.{}", container.extension()));
                export(&job, Route::Cpu, &target).unwrap();
                for (part, found) in [
                    ("video", end(&target, "v:0")),
                    ("header", header_length(&target)),
                ] {
                    assert!(
                        (found - length).abs() < 0.04,
                        "{name}, {codec:?} {container:?}, {part}: {found}"
                    );
                }
            }
        }
    }

    /// How long each picture of a GIF lasts, in 1/100 s. FFmpeg reads short ones
    /// as longer than they are.
    fn gif_delays(path: &Path) -> Vec<u16> {
        std::fs::read(path)
            .unwrap()
            .windows(8)
            .filter(|block| block[..3] == [0x21, 0xf9, 4] && block[7] == 0)
            .map(|block| u16::from_le_bytes([block[4], block[5]]))
            .collect()
    }

    #[test]
    fn no_frame_of_a_gif_is_too_short_for_players() {
        let dir = scratch_dir("export-gif-delays");
        let run = |name: &str, source: &str, start, end| {
            let clip = Clip::from_source(source)
                .silent()
                .args(&["-fps_mode", "passthrough", "-enc_time_base", "1:90000"])
                .create(&dir, name);
            let mut job = real_job(
                &clip,
                crop(0, 0, 64, 64),
                settings(Container::Gif, Codec::Gif),
            );
            (job.start, job.end, job.settings.fps) = (start, end, None);
            let target = dir.join("out.gif");
            export(&job, Route::Cpu, &target).unwrap();
            let delays = gif_delays(&target);
            assert!(delays.len() > 30, "{name}: {delays:?}");
            assert!(delays.iter().all(|delay| *delay >= 2), "{name}: {delays:?}");
        };
        // Every other step is 19 ms, with 45 fps on average.
        let uneven = "testsrc2=size=64x64:rate=48,settb=1/90000,\
                      setpts='(floor(N/2)*0.044+mod(N\\,2)*0.019)/TB'";
        run("uneven.mp4", uneven, 0.0, 2.0);
        // The last frame starts just before the out point.
        let even = "testsrc2=size=64x64:rate=60";
        run("even.mp4", even, 0.5, 1.35);
    }

    #[test]
    fn a_single_frame_fits_into_a_slower_export() {
        let dir = scratch_dir("export-single-frame");
        let clip = Clip::new(64, 64).create(&dir, "clip.mp4");
        for (container, codec) in [(Container::Gif, Codec::Gif), (Container::Mp4, Codec::H264)] {
            let mut job = real_job(&clip, crop(0, 0, 64, 64), settings(container, codec));
            (job.start, job.end) = (1.0, 1.0 + 1.0 / 30.0);
            job.settings.fps = Some(15);
            let target = dir.join(format!("out.{}", container.extension()));
            export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(stream_info(&target).frames, 1, "{codec:?}");
        }
    }

    #[test]
    fn sound_that_starts_before_the_video_is_kept_to_the_end() {
        let dir = scratch_dir("export-late-video");
        for name in ["clip.mp4", "clip.mkv", "clip.ts"] {
            let clip = Clip::new(64, 64)
                .seconds(5.0)
                .args(&["-vf", "trim=start=2"])
                .create(&dir, name);
            let job = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
            assert!((job.clip.first_frame - 2.0).abs() < 0.1, "{name}");
            let target = dir.join("out.mp4");
            export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(times(&target).len(), 90, "{name}");
            for stream in ["v:0", "a:0"] {
                let end = end(&target, stream);
                assert!((end - 5.0).abs() < 0.1, "{name}, {stream}: {end}");
            }
        }
    }

    #[test]
    fn a_variable_frame_rate_keeps_every_frame() {
        let dir = scratch_dir("export-vfr");
        // A second with 60 fps, then one with 5 fps, and so on.
        let source = "testsrc2=size=64x64:rate=60,select='lt(mod(t,2),1)+not(mod(n,12))'";
        let clip = Clip::from_source(source)
            .silent()
            .seconds(4.0)
            .args(&["-fps_mode", "passthrough"])
            .create(&dir, "clip.mkv");
        let frames = stream_info(&clip).frames;
        assert_eq!(frames, 130);
        for (container, codec) in [
            (Container::Mp4, Codec::H264),
            (Container::Mp4, Codec::Hevc),
            (Container::Mkv, Codec::Av1),
            (Container::WebM, Codec::Vp9),
            (Container::Mov, Codec::ProRes),
        ] {
            let job = real_job(&clip, crop(0, 0, 64, 64), settings(container, codec));
            let target = dir.join(format!("out.{}", container.extension()));
            export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(stream_info(&target).frames, frames, "{codec:?}");
        }
        // A GIF cannot show frames that last less than 1/50 s.
        let mut job = real_job(
            &clip,
            crop(0, 0, 64, 64),
            settings(Container::Gif, Codec::Gif),
        );
        job.settings.fps = None;
        let target = dir.join("out.gif");
        export(&job, Route::Cpu, &target).unwrap();
        let (shortest, _) = steps(&target);
        assert!(shortest > 0.0199, "{shortest}");
    }

    #[test]
    fn a_constant_frame_rate_stays_even() {
        let dir = scratch_dir("export-cfr");
        // Matroska and FLV round times to 1 ms. With sound the first frame is not
        // at 0.
        for (name, rate, frames) in [
            ("clip.mkv", "60", 120),
            ("clip.mkv", "60000/1001", 120),
            ("clip.mkv", "24000/1001", 48),
            ("clip.mkv", "240", 480),
            ("clip.flv", "30", 60),
        ] {
            let clip =
                Clip::from_source(&format!("testsrc2=size=64x64:rate={rate}")).create(&dir, name);
            let mut job = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
            let first_frame = job.clip.first_frame;
            for skipped in [0, 1, 11, 20] {
                job.start = first_frame + f64::from(skipped) / job.clip.fps;
                let target = dir.join("out.mp4");
                export(&job, Route::Cpu, &target).unwrap();
                let (shortest, longest) = steps(&target);
                assert!(
                    longest - shortest < 2e-5,
                    "{name} {rate}, {skipped}: {shortest} to {longest}"
                );
                let count = times(&target).len();
                assert!(count.abs_diff(frames - skipped as usize) <= 1, "{count}");
            }
        }
    }

    #[test]
    fn chapters_of_the_source_are_left_out() {
        let dir = scratch_dir("export-chapters");
        let list = dir.join("chapters.txt");
        let chapter = |start, end| {
            format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={start}\nEND={end}\ntitle={start}\n")
        };
        let text = format!(";FFMETADATA1\n{}{}", chapter(0, 1), chapter(1, 2));
        std::fs::write(&list, text).unwrap();
        let clip = Clip::new(64, 64)
            .args(&["-f", "matroska"])
            .create(&dir, "plain.mkv");
        let with_chapters = dir.join("clip.mkv");
        run_command(
            ffmpeg()
                .arg("-i")
                .arg(&clip)
                .arg("-i")
                .arg(&list)
                .args(["-c", "copy", "-map_chapters", "1"])
                .arg(&with_chapters),
        );
        let mut job = real_job(&with_chapters, crop(0, 0, 64, 64), Settings::default());
        job.end = 0.5;
        let target = dir.join("out.mp4");
        export(&job, Route::Cpu, &target).unwrap();
        let chapters = |path: &Path| {
            let output = run_command(
                tool_command(&tool_path("ffprobe"))
                    .args(["-v", "error", "-show_chapters", "-of", "csv=p=0"])
                    .arg(path),
            );
            String::from_utf8(output).unwrap().lines().count()
        };
        assert_eq!((chapters(&with_chapters), chapters(&target)), (2, 0));
    }

    /// The colour of the first frame at a point, read like a player does: by the
    /// matrix that the file names, or else by the size.
    fn colour_at(path: &Path, x: u32) -> [u8; 3] {
        let clip = probe(path).unwrap();
        let matrix = if clip.colour.has_matrix || clip.colour.is_rgb {
            "auto"
        } else {
            guessed_matrix(clip.stored_size)
        };
        let pixel = run_command(
            ffmpeg()
                .arg("-i")
                .arg(path)
                .args(["-frames:v", "1", "-f", "rawvideo", "-vf"])
                .arg(format!(
                    "scale=in_color_matrix={matrix},format=gbrp,crop=4:4:{x}:20,\
                     scale=1:1:flags=area,format=rgb24"
                ))
                .arg("-"),
        );
        [pixel[0], pixel[1], pixel[2]]
    }

    /// The start of a source with exact colours for a GIF. The palette needs the end
    /// of the source, and `color` has none.
    fn with_palette(source: &str) -> String {
        format!("{source},trim=end=0.3,split[a][b];[a]palettegen[p];[b][p]paletteuse")
    }

    #[track_caller]
    fn assert_colour(actual: [u8; 3], expected: [u8; 3]) {
        let is_close = actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) < 6);
        assert!(is_close, "{actual:?} instead of {expected:?}");
    }

    #[test]
    fn colours_survive_another_size() {
        let dir = scratch_dir("export-colours");
        let green = [32, 176, 64];
        let source = "color=c=0x20B040:size=1280x720:rate=10";
        let hd = format!(
            "{source},format=gbrp,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"
        );
        let sd = "color=c=0x20B040:size=640x480:rate=10,format=gbrp,\
                  scale=out_color_matrix=smpte170m:out_range=tv,format=yuv420p";
        let clip = |source: &str| Clip::from_source(source).silent().seconds(0.3);
        // Removes the tag that newer versions of FFmpeg write. MP4 would keep a
        // second one.
        let untagged = ["-bsf:v", "h264_metadata=matrix_coefficients=2"];
        let clips = [
            clip(&hd).args(&untagged).create(&dir, "hd.ts"),
            clip(sd).args(&untagged).create(&dir, "sd.ts"),
            clip(source)
                .output(&["-c:v", "libx264rgb", "-crf", "1"])
                .create(&dir, "rgb.mp4"),
            clip(&with_palette(source))
                .output(&[])
                .create(&dir, "rgb.gif"),
            // YUV, but the file calls it RGB.
            clip(sd)
                .args(&["-bsf:v", "h264_metadata=matrix_coefficients=0"])
                .create(&dir, "wrong.ts"),
            // As a phone held upright stores it.
            rotate(&dir.join("sd.ts"), &dir.join("rotated.mp4")),
        ];
        for path in clips {
            let is_untagged = !probe(&path).unwrap().colour.has_matrix;
            assert!(is_untagged || path.extension().unwrap() != "ts");
            assert_colour(colour_at(&path, 20), green);
            for (container, codec) in [(Container::Mp4, Codec::H264), (Container::Gif, Codec::Gif)]
            {
                for height in [240, 720] {
                    let mut job = real_job(&path, crop(0, 0, 320, 240), settings(container, codec));
                    job.settings.resolution = Resolution::Height(height);
                    let target = dir.join(format!("out.{}", container.extension()));
                    export(&job, Route::Cpu, &target).unwrap();
                    println!("{} to {container:?} {height}", path.display());
                    assert_colour(colour_at(&target, 20), green);
                }
            }
        }
    }

    #[test]
    fn transparent_parts_become_black() {
        let dir = scratch_dir("export-alpha");
        let source = "color=c=0xC02828:size=128x64:rate=10,format=rgba,\
                      geq=r=192:g=40:b=40:a='255*lt(X\\,64)'";
        let clip = |source: &str| Clip::from_source(source).silent().seconds(0.3);
        for path in [
            clip(&with_palette(source))
                .output(&[])
                .create(&dir, "clip.gif"),
            clip(source)
                .output(&["-c:v", "prores_ks", "-profile:v", "4444"])
                .args(&["-pix_fmt", "yuva444p10le"])
                .create(&dir, "clip.mov"),
            clip(source)
                .output(&["-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p"])
                .create(&dir, "vp9.webm"),
            clip(source)
                .output(&[
                    "-c:v",
                    "libvpx",
                    "-auto-alt-ref",
                    "0",
                    "-pix_fmt",
                    "yuva420p",
                ])
                .create(&dir, "vp8.webm"),
        ] {
            let job = real_job(&path, crop(0, 0, 128, 64), Settings::default());
            assert!(job.clip.colour.has_alpha, "{}", path.display());
            let target = dir.join("out.mp4");
            export(&job, Route::Cpu, &target).unwrap();
            assert_colour(colour_at(&target, 20), [192, 40, 40]);
            assert_colour(colour_at(&target, 100), [0, 0, 0]);
        }
    }

    #[test]
    fn hdr_without_all_tags_can_be_converted() {
        let dir = scratch_dir("export-hdr-untagged");
        let tagged = hdr_clip(&dir, 160, 90);
        for tags in [
            "colour_primaries=2:transfer_characteristics=16:matrix_coefficients=2",
            "transfer_characteristics=16:matrix_coefficients=2",
        ] {
            // MP4 would keep a second copy of the tags.
            let clip = dir.join("clip.ts");
            run_command(
                ffmpeg()
                    .arg("-i")
                    .arg(&tagged)
                    .args([
                        "-an",
                        "-c",
                        "copy",
                        "-bsf:v",
                        &format!("hevc_metadata={tags}"),
                    ])
                    .arg(&clip),
            );
            let job = real_job(&clip, crop(0, 0, 90, 90), Settings::default());
            assert!(job.clip.hdr && !job.clip.colour.has_matrix, "{tags}");
            let target = dir.join("out.mp4");
            export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(stream_info(&target).video["color_transfer"], "bt709");
        }
    }

    #[test]
    fn hdr_stored_as_rgb_can_be_converted() {
        let dir = scratch_dir("export-hdr-rgb");
        let clip = Clip::from_source("testsrc2=size=64x64:rate=10")
            .silent()
            .seconds(0.3)
            .output(&["-c:v", "libx265", "-x265-params", "log-level=error"])
            .args(&[
                "-pix_fmt",
                "gbrp10le",
                "-vf",
                "setparams=color_trc=smpte2084",
            ])
            .create(&dir, "clip.mkv");
        let job = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
        assert!(job.clip.hdr && job.clip.colour.is_rgb && !job.clip.colour.has_primaries);
        let target = dir.join("out.mp4");
        export(&job, Route::Cpu, &target).unwrap();
        assert_eq!(stream_info(&target).video["color_transfer"], "bt709");
    }

    #[test]
    fn a_wrong_matrix_is_replaced_for_every_encoder() {
        let dir = scratch_dir("export-wrong-matrix");
        let clip = Clip::new(64, 64)
            .silent()
            .seconds(0.3)
            .args(&["-bsf:v", "h264_metadata=matrix_coefficients=0"])
            .create(&dir, "clip.mp4");
        for (container, codec) in [(Container::Mp4, Codec::Av1), (Container::WebM, Codec::Vp9)] {
            let job = real_job(&clip, crop(0, 0, 64, 64), settings(container, codec));
            assert!(job.clip.colour.wrong_matrix);
            let target = dir.join(format!("out.{}", container.extension()));
            export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(stream_info(&target).video["color_space"], "smpte170m");
        }
    }

    #[test]
    fn mono_sound_with_silent_gaps_is_exported() {
        let dir = scratch_dir("export-mono");
        // FFmpeg 9.1's default AAC coder never finishes these.
        for (rate, phase) in [(48000, 0.3), (48000, 0.4), (32000, 0.3), (32000, 0.4)] {
            let clip = dir.join("clip.mov");
            let tone = format!("0.4*sin(2*PI*300*t)*lt(mod(t+{phase},0.7),0.25)");
            run_command(
                ffmpeg()
                    .args(["-f", "lavfi", "-i", "testsrc2=size=64x64:rate=10"])
                    .args(["-f", "lavfi", "-i"])
                    .arg(format!("aevalsrc='{tone}':s={rate}"))
                    .args(["-t", "8", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
                    .args(["-c:a", "pcm_s16le"])
                    .arg(&clip),
            );
            for limit_size in [false, true] {
                let mut job = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
                job.settings.limit_size = limit_size;
                let target = dir.join("out.mp4");
                let control = Arc::new(Control::new(|| ()));
                let worker = thread::spawn({
                    let control = control.clone();
                    move || run_from(Route::Cpu, &job, &target, &control)
                });
                let started = Instant::now();
                while !worker.is_finished() && started.elapsed() < Duration::from_secs(30) {
                    thread::sleep(Duration::from_millis(10));
                }
                control.cancel();
                worker.join().unwrap().unwrap();
            }
        }
    }

    #[test]
    fn stereo_with_surround_sound_mixed_in_stays_stereo() {
        let dir = scratch_dir("export-downmix");
        let clip = Clip::new(64, 64)
            .seconds(0.3)
            .args(&[
                "-af",
                "aformat=channel_layouts=stereo,channelmap=map=FL-DL|FR-DR",
            ])
            .args(&["-c:a", "pcm_s16le"])
            .create(&dir, "clip.mov");
        for (container, codec) in [(Container::Mp4, Codec::H264), (Container::WebM, Codec::Vp9)] {
            let job = real_job(&clip, crop(0, 0, 64, 64), settings(container, codec));
            assert_eq!(job.clip.channels.as_deref(), Some("downmix"));
            let target = dir.join(format!("out.{}", container.extension()));
            export(&job, Route::Cpu, &target).unwrap();
            assert_eq!(numbers(&target, "a:0", "stream=channels"), [2.0]);
        }
    }

    #[test]
    fn a_single_left_channel_can_be_exported() {
        let dir = scratch_dir("export-left");
        let clip = Clip::new(64, 64)
            .seconds(0.3)
            .args(&["-af", "aformat=channel_layouts=FL", "-c:a", "pcm_s16le"])
            .create(&dir, "clip.mov");
        let job = real_job(&clip, crop(0, 0, 64, 64), Settings::default());
        let target = dir.join("out.mp4");
        export(&job, Route::Cpu, &target).unwrap();
        assert_eq!(stream_info(&target).audio_codec.as_deref(), Some("aac"));
    }

    #[test]
    fn a_large_target_size_works_for_a_short_clip() {
        let dir = scratch_dir("export-large-size");
        let clip = Clip::new(64, 64).seconds(0.2).create(&dir, "clip.mp4");
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            let mut job = real_job(&clip, crop(0, 0, 64, 64), settings(Container::Mp4, codec));
            job.settings.limit_size = true;
            job.settings.megabytes = 100.0;
            export(&job, Route::Cpu, &dir.join("out.mp4")).unwrap();
        }
    }

    #[test]
    fn a_target_size_is_not_exceeded() {
        let dir = scratch_dir("export-size");
        let clip = Clip::from_source("testsrc2=size=320x180:rate=30,noise=alls=40:allf=t")
            .create(&dir, "clip.mp4");
        for (codec, name) in [
            (Codec::H264, "h264.mp4"),
            (Codec::Hevc, "hevc.mp4"),
            (Codec::Av1, "av1.mp4"),
        ] {
            let mut job = real_job(&clip, crop(0, 0, 320, 180), settings(Container::Mp4, codec));
            job.settings.limit_size = true;
            job.settings.megabytes = 0.25;
            let saved = export(&job, Route::Cpu, &dir.join(name)).unwrap();
            assert!(
                saved.bytes <= 250_000 || saved.warning.is_some(),
                "{codec:?}: {} bytes",
                saved.bytes
            );
            assert!(saved.bytes > 100_000, "{codec:?}: {} bytes", saved.bytes);
        }
    }

    #[test]
    fn falls_back_to_the_cpu() {
        let dir = scratch_dir("export-fallback");
        // Too wide for NVIDIA's H.264 encoder, so this fails on every PC.
        let clip = Clip::new(4128, 64).seconds(0.2).create(&dir, "clip.mp4");
        let job = real_job(&clip, crop(0, 0, 4128, 64), Settings::default());
        assert_eq!(job.first_route(true), Route::FullGpu);
        let saved = export(&job, Route::FullGpu, &dir.join("out.mp4")).unwrap();
        assert_eq!(saved.route, Route::Cpu);
        assert_eq!(stream_info(&saved.path).frames, 6);
    }

    #[test]
    fn the_original_is_never_overwritten() {
        let dir = scratch_dir("export-original");
        let clip = Clip::new(64, 64).seconds(0.2).create(&dir, "a.partial.mp4");
        let before = std::fs::read(&clip).unwrap();
        let job = real_job(&clip, crop(0, 0, 32, 32), Settings::default());
        // The file itself, by another spelling, and as a partial file.
        let folder = dir.file_name().unwrap();
        for target in [
            clip.clone(),
            dir.join("..").join(folder).join("a.partial.mp4"),
            dir.join("a.mp4"),
        ] {
            let error = export(&job, Route::Cpu, &target).unwrap_err();
            assert!(matches!(error, Failure::Error(text) if text.contains("original")));
        }
        assert_eq!(files(&dir), ["a.partial.mp4"]);

        // A leftover partial file that is a second name of the original.
        std::fs::hard_link(&clip, dir.join("b.partial.mp4")).unwrap();
        export(&job, Route::Cpu, &dir.join("b.mp4")).unwrap();
        assert_eq!(files(&dir), ["a.partial.mp4", "b.mp4"]);
        assert_eq!(std::fs::read(&clip).unwrap(), before);
    }

    #[test]
    fn cancelling_leaves_no_file() {
        let dir = scratch_dir("export-cancel");
        let clip = Clip::new(640, 360).seconds(20.0).create(&dir, "clip.mp4");
        let job = real_job(
            &clip,
            crop(0, 0, 640, 360),
            settings(Container::Mkv, Codec::Vp9),
        );
        let target = dir.join("out.mkv");
        let control = Arc::new(Control::new(|| ()));
        let worker = thread::spawn({
            let (control, target) = (control.clone(), target.clone());
            move || run_from(Route::Cpu, &job, &target, &control)
        });
        let started = Instant::now();
        while control.progress().frames == 0 {
            assert!(!worker.is_finished() && started.elapsed() < Duration::from_secs(60));
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(files(&dir), ["clip.mp4", "out.partial.mkv"]);
        control.cancel();
        assert_eq!(worker.join().unwrap().unwrap_err(), Failure::Cancelled);
        assert_eq!(files(&dir), ["clip.mp4"]);
    }

    #[test]
    fn a_failure_is_explained_and_cleaned_up() {
        let dir = scratch_dir("export-failure");
        let clip = Clip::new(64, 64).seconds(0.2).create(&dir, "clip.mp4");
        let mut job = real_job(&clip, crop(0, 0, 32, 32), Settings::default());
        // Larger than the frame.
        job.crop.w = 100;
        let error = export(&job, Route::Cpu, &dir.join("out.mp4")).unwrap_err();
        assert!(
            matches!(&error, Failure::Error(text) if text.contains("crop")),
            "{error:?}"
        );
        assert_eq!(files(&dir), ["clip.mp4"]);
    }

    // NVIDIA. Run with `cargo test -- --ignored`.

    /// Exports as the app does and compares the result with an export on the
    /// CPU.
    fn check_gpu(job: &Job, dir: &Path, route: Route) {
        let extension = job.settings.container.extension();
        let gpu = dir.join(format!("gpu.{extension}"));
        let saved = run(job, &gpu, &Control::new(|| ())).unwrap();
        assert_eq!(saved.route, route, "FFmpeg refused the faster route");
        let cpu = dir.join(format!("cpu.{extension}"));
        export(job, Route::Cpu, &cpu).unwrap();

        let (ours, expected) = (stream_info(&gpu), stream_info(&cpu));
        assert_eq!(ours.frames, expected.frames);
        for key in ["codec_name", "width", "height", "sample_aspect_ratio"] {
            assert_eq!(ours.video[key], expected.video[key], "{key}");
        }
        let score = ssim(&gpu, &cpu);
        println!("{:?} {:?}: {score}", job.settings.codec, job.crop);
        assert!(score >= 0.95, "{:?}: {score}", job.settings.codec);
    }

    /// Checks one crop with every codec that NVIDIA can encode.
    fn check_gpu_codecs(name: &str, crop: Crop, resolution: Resolution) {
        let dir = scratch_dir(name);
        let clip = Clip::new(1920, 1080).seconds(1.0).create(&dir, "clip.mp4");
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            let mut job = real_job(&clip, crop, settings(Container::Mp4, codec));
            job.settings.resolution = resolution;
            check_gpu(&job, &dir, Route::FullGpu);
        }
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_crop() {
        check_gpu_codecs("gpu-crop", crop(420, 0, 1080, 1080), Resolution::Auto);
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_zoom_2x() {
        check_gpu_codecs("gpu-zoom-2x", crop(600, 200, 960, 540), Resolution::Auto);
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_zoom_4x() {
        check_gpu_codecs("gpu-zoom-4x", crop(100, 700, 480, 270), Resolution::Auto);
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_portrait_scaled_up() {
        let crop = crop(200, 100, 304, 540);
        check_gpu_codecs("gpu-portrait-up", crop, Resolution::Height(1080));
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_portrait_scaled_down() {
        let crop = crop(656, 0, 608, 1080);
        check_gpu_codecs("gpu-portrait-down", crop, Resolution::Height(720));
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_rotated() {
        let dir = scratch_dir("gpu-rotated");
        let plain = Clip::new(1280, 720).seconds(1.0).create(&dir, "plain.mp4");
        let clip = rotate(&plain, &dir.join("clip.mp4"));
        let job = real_job(&clip, crop(100, 700, 540, 400), Settings::default());
        check_gpu(&job, &dir, Route::Mixed);
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_keeps_hdr() {
        let dir = scratch_dir("gpu-hdr");
        let clip = hdr_clip(&dir, 1280, 720);
        for codec in [Codec::Hevc, Codec::Av1] {
            let settings = settings(Container::Mp4, codec);
            let job = real_job(&clip, crop(320, 180, 640, 360), settings);
            check_gpu(&job, &dir, Route::FullGpu);
            let video = stream_info(&dir.join("gpu.mp4")).video;
            // NVIDIA's and other encoders name the same 10 bits differently.
            let format = video["pix_fmt"].as_str().unwrap();
            assert!(format.contains("10"), "{codec:?}: {format}");
            assert_eq!(video["color_transfer"], "smpte2084", "{codec:?}");
            assert_eq!(video["color_primaries"], "bt2020", "{codec:?}");
            assert_eq!(video["color_space"], "bt2020nc", "{codec:?}");
        }
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_small_output_uses_the_cpu() {
        let dir = scratch_dir("gpu-small");
        let clip = Clip::new(640, 360).seconds(0.5).create(&dir, "clip.mp4");
        let job = real_job(&clip, crop(100, 100, 120, 48), Settings::default());
        check_gpu(&job, &dir, Route::Cpu);
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_target_size() {
        let dir = scratch_dir("gpu-size");
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60,noise=alls=20:allf=t")
            .seconds(5.0)
            .create(&dir, "clip.mp4");
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            let mut job = real_job(
                &clip,
                crop(320, 180, 640, 360),
                settings(Container::Mp4, codec),
            );
            job.settings.limit_size = true;
            job.settings.megabytes = 2.0;
            let target = dir.join(format!("{}.mp4", codec.label()));
            let saved = run(&job, &target, &Control::new(|| ())).unwrap();
            println!("{codec:?}: {} bytes", saved.bytes);
            assert_eq!(saved.route, Route::FullGpu);
            assert!(saved.bytes <= 2_000_000, "{codec:?}: {}", saved.bytes);
            assert!(saved.bytes > 1_000_000, "{codec:?}: {}", saved.bytes);
        }
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn gpu_trims_and_changes_the_frame_rate() {
        let dir = scratch_dir("gpu-trim");
        for name in ["clip.mp4", "clip.ts"] {
            let clip = Clip::new(1280, 720)
                .seconds(4.0)
                .args(&["-g", "60"])
                .create(&dir, name);
            for fps in [None, Some(15)] {
                let mut job = real_job(&clip, crop(320, 180, 640, 360), Settings::default());
                job.start = job.clip.first_frame + 1.5;
                job.end = job.clip.first_frame + 3.0;
                job.settings.fps = fps;
                check_gpu(&job, &dir, Route::FullGpu);
                let frames = stream_info(&dir.join("gpu.mp4")).frames;
                assert_eq!(frames, if fps.is_some() { 23 } else { 45 }, "{name}");
            }
        }
    }
}
