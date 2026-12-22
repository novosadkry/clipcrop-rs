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
    probe::{ClipInfo, start_error, tool_command, tool_path},
};

/// Below this the picture falls apart, so such an export is blocked.
const MIN_VIDEO_BITRATE: f64 = 100_000.0;
/// Leaves room for the container and for encoders that overshoot.
const SIZE_MARGIN: f64 = 0.97;
/// GIF stores a frame's length in 1/100 s, and players slow down a frame that
/// lasts only 1/100 s.
const MAX_GIF_FPS: u32 = 50;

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
        Some(bytes * 8.0 * SIZE_MARGIN / (self.end - self.start) - audio)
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

/// The part of the source that FFmpeg reads.
struct Cut {
    /// Goes before `-i`.
    input: Vec<String>,
    /// Filters that do the rest of the work, for video and audio.
    video: Option<String>,
    audio: Option<String>,
}

/// Selects the frames that the preview shows for the same times.
fn cut(job: &Job) -> Cut {
    let frame = 1.0 / job.clip.fps;
    // mpv shows the first frame that starts no more than 5 ms before the time it
    // seeks to. Timestamps are rounded, often to 1 ms.
    let early = (0.4 * frame).min(0.005);
    let rounding = (0.4 * frame).min(0.002);
    // Rounded down, because one frame too many is worse than a microsecond.
    let time = |seconds: f64| format!("{:.6}", (seconds * 1e6).floor() / 1e6);

    let Some(origin) = job.clip.loose_seek else {
        let mut input = Vec::new();
        let start = job.start - early;
        // Some formats lose the first frames when they seek to 0.
        if start > 0.0 {
            input.extend(["-ss".to_owned(), time(start)]);
        }
        // FFmpeg counts this from the first frame it finds.
        let length = job.end - job.start.max(job.clip.first_frame) - rounding;
        input.extend(["-t".to_owned(), time(length.max(rounding))]);
        return Cut {
            input,
            video: None,
            audio: None,
        };
    };

    // `-ss` may land after the keyframe and lose everything up to the next one.
    // So seek further back and drop what is too much, by the file's own
    // timestamps, which is what `-copyts` keeps.
    let mut input = vec!["-copyts".to_owned()];
    let seek = job.start - LOOSE_SEEK_SECONDS;
    if seek > 0.0 {
        input.extend(["-ss".to_owned(), time(seek)]);
    }
    let start = time(origin + job.start - early);
    let end = time(origin + job.end - early - rounding);
    let filters = |prefix: &str| {
        Some(format!(
            "{prefix}trim=start={start}:end={end},{prefix}setpts=PTS-({start})/TB"
        ))
    };
    Cut {
        input,
        video: filters(""),
        audio: filters("a"),
    }
}

fn video_filters(job: &Job, route: Route, trim: Option<String>) -> String {
    let settings = &job.settings;
    let Crop { x, y, w, h } = job.crop;
    let (width, height) = job.output_size();
    let mut filters = Vec::from_iter(trim);
    if !job.clip.square_pixels {
        // The crop is in display pixels.
        let (width, height) = (job.clip.width, job.clip.height);
        filters.push(format!("scale={width}:{height}:flags=bicubic,setsar=1"));
    }
    filters.push(format!("crop={w}:{h}:{x}:{y}"));

    let fps = settings.fps.map_or(job.clip.fps, f64::from);
    if settings.codec == Codec::Gif && fps > f64::from(MAX_GIF_FPS) {
        filters.push(format!("fps={MAX_GIF_FPS}"));
    } else if let Some(fps) = settings.fps {
        filters.push(format!("fps={fps}"));
    }

    if route == Route::FullGpu {
        // Without `passthrough=0` it ignores the crop if the size stays the same.
        let mut scale = format!("scale_cuda={width}:{height}:interp_algo=bicubic:passthrough=0");
        if settings.codec == Codec::H264 {
            scale += ":format=yuv420p";
        }
        filters.push(scale);
    } else {
        let flags = match settings.codec {
            Codec::Gif => "lanczos",
            _ => "bicubic",
        };
        filters.push(format!("scale={width}:{height}:flags={flags}"));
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

fn audio_args(job: &Job, trim: Option<String>) -> Vec<String> {
    if !job.has_audio() {
        return vec!["-an".to_owned()];
    }
    let mut filters = Vec::from_iter(trim);
    let codec = match (job.settings.container, job.settings.codec) {
        (_, Codec::ProRes) => "-c:a pcm_s16le",
        (Container::WebM, _) => {
            // The encoder refuses other layouts, such as 5.1 with side speakers.
            filters.push("aformat=channel_layouts=7.1|5.1|stereo|mono".to_owned());
            "-c:a libopus -b:a 128k"
        }
        _ if job.settings.target_bytes().is_some() => "-c:a aac -b:a 128k",
        _ => "-c:a aac -b:a 192k",
    };
    let mut args = Vec::new();
    if !filters.is_empty() {
        args.extend(["-af".to_owned(), filters.join(",")]);
    }
    args.extend(codec.split(' ').map(str::to_owned));
    args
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
        Route::Mixed => add(&["-hwaccel", "cuda"]),
        Route::Cpu => {}
    }
    args.extend(cut.input.iter().map(OsString::from));
    args.extend(["-i".into(), job.clip.path.clone().into_os_string()]);
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    add(&["-map", &format!("0:v:{}", job.clip.video_index)]);
    if job.has_audio() {
        add(&["-map", "0:a:0?"]);
    }
    add(&["-vf", &video_filters(job, route, cut.video)]);
    // Older versions repeat frames to fill gaps in an MP4.
    add(&["-fps_mode", "vfr"]);
    args.extend(
        encoder_args(job, route, video_bitrate)
            .into_iter()
            .chain(audio_args(job, cut.audio))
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
        (Ok(a), Ok(b)) => a == b,
        _ => false,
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

    #[test]
    fn full_gpu_command() {
        let job = job(crop(480, 270, 960, 540), Settings::default());
        assert_eq!(
            args(&job, Route::FullGpu),
            "-y -nostdin -v error -progress pipe:1 -nostats \
             -hwaccel cuda -hwaccel_output_format cuda -ss 1.995000 -t 2.998000 -i SRC \
             -map 0:v:0 -map 0:a:0? \
             -vf crop=960:540:480:270,\
             scale_cuda=1920:1080:interp_algo=bicubic:passthrough=0:format=yuv420p,setsar=1 -fps_mode vfr \
             -c:v h264_nvenc -preset p5 -rc vbr -cq 21 -b:v 0 \
             -c:a aac -b:a 192k -movflags +faststart OUT"
        );
    }

    #[test]
    fn mixed_and_cpu_commands() {
        let job = job(crop(0, 0, 1080, 1080), Settings::default());
        let rest = "-ss 1.995000 -t 2.998000 -i SRC -map 0:v:0 -map 0:a:0? \
                    -vf crop=1080:1080:0:0,scale=1080:1080:flags=bicubic,setsar=1,format=yuv420p";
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
        let aac = "-c:a aac -b:a 192k";
        let opus = "-af aformat=channel_layouts=7.1|5.1|stereo|mono -c:a libopus -b:a 128k";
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
        let changes: [Change; 4] = [
            |clip| clip.rotated = true,
            |clip| clip.square_pixels = false,
            |clip| clip.interlaced = true,
            |clip| clip.hdr = true,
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
            &["crop=1080:1080:0:0,fps=24,scale_cuda="],
        );
        assert_contains(
            &args(&job, Route::Cpu),
            &["crop=1080:1080:0:0,fps=24,scale="],
        );
    }

    #[test]
    fn gif_command() {
        let mut job = job(FULL_HD, settings(Container::Gif, Codec::Gif));
        let filters = |fps: &str| {
            format!(
                "-vf crop=1920:1080:0:0,{fps}scale=480:270:flags=lanczos,setsar=1,\
                 split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer \
                 -fps_mode vfr -c:v gif -an OUT"
            )
        };
        assert_contains(&args(&job, Route::Cpu), &[&filters("fps=15,")]);
        job.settings.fps = None;
        assert_contains(&args(&job, Route::Cpu), &[&filters("")]);
        // Players slow down anything faster.
        for (fps, clip_fps) in [(Some(60), 30.0), (None, 59.94)] {
            job.settings.fps = fps;
            job.clip.fps = clip_fps;
            assert_contains(&args(&job, Route::Cpu), &[&filters("fps=50,")]);
        }
    }

    #[test]
    fn display_pixels_come_before_the_crop() {
        let mut job = job(crop(0, 0, 1080, 1080), Settings::default());
        job.clip.square_pixels = false;
        assert_contains(
            &args(&job, Route::Mixed),
            &["-vf scale=1920:1080:flags=bicubic,setsar=1,crop=1080:1080:0:0,"],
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
            &[&format!("{rates} -multipass fullres"), "-c:a aac -b:a 128k"],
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
        for extension in ["mp4", "mkv", "mov", "ts", "m2ts", "mpg", "flv"] {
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
