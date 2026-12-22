//! Plays a clip with libmpv and draws it into an OpenGL texture.
//!
//! mpv forbids calling its client API from the thread that renders, because
//! the core may be waiting for that thread. So the UI thread only renders. One
//! thread sends commands to mpv and another one reads its events.

use std::{
    collections::VecDeque,
    ffi::{CStr, CString, c_void},
    ptr,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use eframe::glow::{self, HasContext as _};
use libmpv2::{
    Format, Mpv,
    events::{Event, PropertyData},
    render::{OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType, mpv_render_update},
};

use super::probe::{ClipInfo, Seeking};

/// Looks up an OpenGL function by name, as eframe provides it.
pub type GetProcAddress = Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

/// Options set before mpv starts. The preview must show what an export
/// contains, so no subtitles, on-screen display, files found next to the clip or
/// chapters in another order.
const OPTIONS: &[(&str, &str)] = &[
    ("vo", "libmpv"),
    ("hwdec", "nvdec,auto-copy"),
    ("keep-open", "yes"),
    ("config", "no"),
    ("terminal", "no"),
    ("sid", "no"),
    ("osd-level", "0"),
    ("autoload-files", "no"),
    ("load-scripts", "no"),
    ("ytdl", "no"),
    ("ordered-chapters", "no"),
    // Without a sound device mpv would turn the audio track off, and then ignore
    // the tracks chosen for the next file if it has others.
    ("audio-fallback-to-null", "yes"),
    // mpv does not find the start of a Matroska file where FFmpeg does. This way it
    // uses the file's own times. See `ClipInfo::mpv_offset`.
    ("demuxer-mkv-probe-start-time", "no"),
    // The texture already has the clip's display aspect ratio.
    ("keepaspect", "no"),
    // Otherwise rendering waits for the frame's display time and stalls the UI.
    ("video-timing-offset", "0"),
    // The texture has the clip's own size, so only chroma is scaled. mpv's
    // default scalers read a table it does not fill completely, which makes
    // the picture black at random with Mesa's software renderer.
    ("scale", "bilinear"),
    ("cscale", "bilinear"),
    ("dscale", "bilinear"),
];

/// How precisely to seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    /// To a nearby keyframe. Fast, for scrubbing.
    Keyframe,
    /// To the exact frame.
    Exact,
}

/// How much earlier than the target to start decoding in a clip where a seek
/// may miss the keyframe it needs. Longer than x264's default distance between
/// keyframes, 250 frames, at 24 fps.
pub const LOOSE_SEEK_SECONDS: f64 = 11.0;

/// An exact seek shows the first frame that starts at most this long before the
/// target. A constant of mpv.
const SEEK_TOLERANCE: f64 = 0.005;

/// The part of the clip to play and export, in seconds. `end` is exclusive, and
/// there is always at least one frame inside, or the whole clip if that is
/// shorter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Selection {
    pub start: f64,
    pub end: f64,
    /// Length of the clip.
    duration: f64,
    /// Length of a frame.
    frame: f64,
    /// When the first and the last frame of the clip are shown.
    first_frame: f64,
    latest: f64,
}

impl Selection {
    /// Selects the whole clip.
    pub fn new(clip: &ClipInfo) -> Self {
        Self {
            start: 0.0,
            end: clip.duration,
            duration: clip.duration,
            frame: 1.0 / clip.fps,
            first_frame: clip.first_frame,
            latest: clip.last_frame,
        }
    }

    pub fn with_start(self, time: f64) -> Self {
        let latest = (self.end - self.frame).min(self.latest).max(0.0);
        Self {
            start: time.clamp(0.0, latest),
            ..self
        }
    }

    pub fn with_end(self, time: f64) -> Self {
        let earliest = (self.start + self.frame).min(self.duration);
        Self {
            end: time.clamp(earliest, self.duration),
            ..self
        }
    }

    /// Starts at `time`. Goes on to the end of the clip if it ended before that.
    pub fn starting_at(self, time: f64) -> Self {
        let is_before = time > self.end - self.tolerance();
        let end = if is_before { self.duration } else { self.end };
        Self { end, ..self }.with_start(time)
    }

    /// Ends at `time`. Starts with the clip if it started after that.
    pub fn ending_at(self, time: f64) -> Self {
        let is_after = time < self.start + self.tolerance();
        let start = if is_after { 0.0 } else { self.start };
        Self { start, ..self }.with_end(time)
    }

    pub fn length(self) -> f64 {
        self.end - self.start
    }

    /// How inexact times from mpv are at most. Not a part of the average frame:
    /// a clip with a variable frame rate can have much shorter ones.
    fn tolerance(self) -> f64 {
        tolerance(self.frame)
    }

    /// Whether the frame shown at this time is selected.
    pub fn contains(self, time: f64) -> bool {
        let tolerance = self.tolerance();
        time >= self.start - tolerance && time < self.end - tolerance
    }

    /// The time of the last selected frame.
    pub fn last_frame(self) -> f64 {
        (self.end - self.frame).max(self.start)
    }

    /// The start of the frame nearest to `time`. The end of the clip counts,
    /// so that the selection can reach it.
    pub fn snap(self, time: f64) -> f64 {
        if self.duration - time < self.frame / 2.0 {
            self.duration
        } else {
            let frames = ((time - self.first_frame) / self.frame).round();
            (self.first_frame + frames * self.frame).max(0.0)
        }
    }
}

fn tolerance(frame: f64) -> f64 {
    (frame * 0.4).min(0.005)
}

#[derive(Debug)]
enum Request {
    Load(Box<Source>),
    Pause(bool),
    Seek(f64, Seek),
    Loop(f64, f64),
    Step {
        forward: bool,
        /// Comes from a held key.
        repeat: bool,
        /// See `Playback`.
        sought: f64,
    },
    Quit,
}

/// A clip as far as the thread that sends commands has to know it.
#[derive(Debug, Default)]
struct Source {
    path: String,
    /// mpv options that only apply to this file.
    options: String,
    /// Length of an average frame.
    frame: f64,
    second_frame: f64,
    last_frame: f64,
    next_to_last_frame: Option<f64>,
    has_audio: bool,
    /// What to add to a time to get mpv's.
    offset: f64,
}

impl Source {
    /// The target for an exact seek that shows the first frame from `seconds` on.
    /// As in an export, a frame counts if it starts only a little earlier.
    fn target(&self, seconds: f64) -> f64 {
        seconds + self.offset + SEEK_TOLERANCE - tolerance(self.frame)
    }
}

/// Whether mpv is done with the last seek or step back that it got. It does a step
/// back with a seek.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Progress {
    #[default]
    Done,
    /// mpv has not begun with it.
    Sent,
    Begun,
}

/// What mpv last reported.
#[derive(Debug, Clone, Default)]
pub struct Playback {
    /// Seconds from the start of the clip.
    pub position: f64,
    pub paused: bool,
    /// A clip is loaded and can be controlled.
    pub loaded: bool,
    /// The decoder in use, `nvdec` when all goes well. Empty until known.
    pub hwdec: String,
    /// Why the clip cannot be played.
    pub error: Option<String>,
    /// A requested seek is not done, so positions from mpv are out of date.
    seeking: bool,
    /// How many of the requested seeks mpv did not get yet.
    waiting: u32,
    progress: Progress,
    /// In a clip with sound the target of the last exact seek, until something else
    /// moves the playhead. If the picture there stays past the end of the loop or
    /// clip, mpv's time is that of the sound, and about 0.2 s too early.
    sought: f64,
    has_audio: bool,
    /// What mpv adds to its times.
    offset: f64,
    /// The last request was a step. mpv plays for one frame to do it, which does
    /// not count as playing.
    stepping: bool,
}

impl Playback {
    /// Shows `seconds` until mpv has got there.
    fn await_seek(&mut self, seconds: f64) {
        self.position = seconds;
        self.seeking = true;
        self.sought = 0.0;
    }

    /// mpv is done with a seek or refused it.
    fn finish_seek(&mut self) {
        self.progress = Progress::Done;
        // Another one may have been requested since.
        self.seeking = self.waiting > 0;
    }
}

/// Where the playhead is if mpv's time is `seconds`. See `Playback::sought`.
fn playhead(seconds: f64, sought: f64) -> f64 {
    // The frame that a seek shows can start a little before the target.
    if sought > seconds + SEEK_TOLERANCE + 0.001 {
        sought
    } else {
        seconds
    }
}

/// Sends requests to mpv and knows what it last reported. Never blocks.
pub struct Controls {
    requests: mpsc::Sender<Request>,
    playback: Arc<Mutex<Playback>>,
}

/// The one player of the process.
pub struct Player {
    pub controls: Controls,
    render: Option<RenderContext<'static>>,
    gl: Arc<glow::Context>,
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    max_size: u32,
    size: (i32, i32),
    /// The texture's content is out of date even if mpv has no new frame.
    redraw: bool,
}

impl Controls {
    /// Starts mpv with `options` and the two threads that talk to it.
    fn start(
        options: &[(&str, &str)],
        repaint: impl Fn() + Clone + Send + 'static,
    ) -> Result<(Self, &'static Mpv), String> {
        let mpv = Mpv::with_initializer(|init| {
            options
                .iter()
                .try_for_each(|(name, value)| init.set_option(name, *value))
        })
        .map_err(|error| format!("Could not start mpv: {error}"))?;
        // Black behind transparent pictures, as in an export. mpv 0.38 renamed the
        // option, and each version knows only one of them.
        if mpv.set_property("background", "color").is_err() {
            let _ = mpv.set_property("alpha", "blend");
        }
        // `RenderContext` borrows the handle, and there is one player for the
        // life of the process, so the handle is never freed.
        let mpv: &'static Mpv = Box::leak(Box::new(mpv));
        for (name, format) in [
            ("time-pos", Format::Double),
            ("pause", Format::Flag),
            ("hwdec-current", Format::String),
        ] {
            mpv.observe_property(name, format, 0)
                .map_err(|error| format!("Could not start mpv: {error}"))?;
        }

        let playback = Arc::new(Mutex::new(Playback::default()));
        let (requests, inbox) = mpsc::channel();
        spawn("mpv events", {
            let (playback, repaint) = (playback.clone(), repaint.clone());
            move || read_events(mpv, &playback, &repaint)
        })?;
        spawn("mpv commands", {
            let playback = playback.clone();
            move || send_requests(mpv, &inbox, &playback, &repaint)
        })?;
        Ok((Self { requests, playback }, mpv))
    }

    pub fn playback(&self) -> Playback {
        lock(&self.playback).clone()
    }

    /// Returns an error once, so that dismissing it is final.
    pub fn take_error(&self) -> Option<String> {
        lock(&self.playback).error.take()
    }

    /// Replaces the clip and plays it.
    fn load(&self, clip: &ClipInfo) -> Result<(), String> {
        let path = clip
            .path
            .to_str()
            .ok_or("mpv cannot open a file whose name is not valid Unicode.")?;
        *lock(&self.playback) = Playback {
            has_audio: clip.has_audio,
            offset: clip.mpv_offset,
            ..Playback::default()
        };
        self.request(Request::Load(Box::new(Source {
            path: path.to_owned(),
            options: file_options(clip),
            frame: 1.0 / clip.fps,
            second_frame: clip.second_frame,
            last_frame: clip.last_frame,
            next_to_last_frame: clip.next_to_last_frame,
            has_audio: clip.has_audio,
            offset: clip.mpv_offset,
        })));
        // Not before that: at its end the old clip would pause at once again.
        self.request(Request::Pause(false));
        Ok(())
    }

    pub fn set_paused(&self, paused: bool) {
        let mut playback = lock(&self.playback);
        playback.paused = paused;
        playback.stepping = false;
        if !paused {
            playback.sought = 0.0;
        }
        drop(playback);
        self.request(Request::Pause(paused));
    }

    pub fn seek(&self, seconds: f64, precision: Seek) {
        let mut playback = lock(&self.playback);
        playback.await_seek(seconds);
        playback.waiting += 1;
        if precision == Seek::Exact && playback.has_audio {
            playback.sought = seconds;
        }
        drop(playback);
        self.request(Request::Seek(seconds, precision));
    }

    /// Loops between two times. `end` is exclusive.
    pub fn set_loop(&self, start: f64, end: f64) {
        self.request(Request::Loop(start, end));
    }

    /// Shows the next or previous frame and pauses. `repeat` is for a held key.
    pub fn step(&self, forward: bool, repeat: bool) {
        let mut playback = lock(&self.playback);
        playback.paused = true;
        playback.stepping = true;
        let sought = std::mem::take(&mut playback.sought);
        drop(playback);
        self.request(Request::Step {
            forward,
            repeat,
            sought,
        });
    }

    fn request(&self, request: Request) {
        // The thread only ends after `Quit`, when nothing is left to control.
        let _ = self.requests.send(request);
    }
}

impl Player {
    /// Starts mpv. The OpenGL context must be current. `repaint` is called from
    /// mpv's threads when there is something new to show.
    pub fn new(
        gl: Arc<glow::Context>,
        get_proc_address: GetProcAddress,
        repaint: impl Fn() + Clone + Send + 'static,
    ) -> Result<Self, String> {
        let (controls, mpv) = Controls::start(OPTIONS, repaint.clone())?;
        let mut render = mpv
            .create_render_context([
                RenderParam::ApiType(RenderParamApiType::OpenGl),
                RenderParam::InitParams(OpenGLInitParams {
                    get_proc_address: |get: &GetProcAddress, name| {
                        CString::new(name).map_or(ptr::null_mut(), |name| get(&name).cast_mut())
                    },
                    ctx: get_proc_address,
                }),
            ])
            .map_err(|error| format!("mpv cannot draw with this OpenGL driver: {error}"))?;
        render.set_update_callback(repaint);

        // SAFETY: the caller guarantees that `gl` is current on this thread. The
        // new objects belong to this player, and no texture is left bound.
        let (framebuffer, texture, max_size) = unsafe {
            let framebuffer = gl.create_framebuffer()?;
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            let max_size = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            (framebuffer, texture, max_size.max(1024) as u32)
        };

        Ok(Self {
            controls,
            render: Some(render),
            gl,
            framebuffer,
            texture,
            max_size,
            size: (0, 0),
            redraw: false,
        })
    }

    /// The texture that holds the current frame, top row first.
    pub fn texture(&self) -> glow::Texture {
        self.texture
    }

    /// Replaces the clip and plays it. The OpenGL context must be current.
    pub fn load(&mut self, clip: &ClipInfo) -> Result<(), String> {
        self.resize(clip.width, clip.height)?;
        self.controls.load(clip)
    }

    /// Draws a new frame into the texture if there is one. Call it before egui
    /// paints, with the OpenGL context current. Returns whether it drew.
    pub fn render(&mut self) -> Result<bool, String> {
        let Some(render) = &self.render else {
            return Ok(false);
        };
        let update = render.update().map_err(|error| error.to_string())?;
        let new_frame = update & mpv_render_update::Frame != 0;
        if self.size == (0, 0) || !(new_frame || self.redraw) {
            return Ok(false);
        }
        self.redraw = false;

        let gl = &self.gl;
        // SAFETY: `gl` is current. mpv expects OpenGL's default state, and egui
        // leaves blending on and its own objects bound.
        let previous = unsafe {
            let previous = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            for capability in [
                glow::BLEND,
                glow::SCISSOR_TEST,
                glow::CULL_FACE,
                glow::DEPTH_TEST,
                glow::STENCIL_TEST,
            ] {
                gl.disable(capability);
            }
            gl.color_mask(true, true, true, true);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            previous
        };
        let (width, height) = self.size;
        let result = render.render::<GetProcAddress>(
            self.framebuffer.0.get() as i32,
            width,
            height,
            // Row 0 of the texture is the top of the picture, as egui expects.
            false,
        );
        // SAFETY: `gl` is current. egui sets everything else it needs before it
        // paints, but not the framebuffer, and it needs no texture left bound.
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, previous);
        }
        result.map_err(|error| format!("mpv could not draw a frame: {error}"))?;
        Ok(true)
    }

    /// Stops playback and frees everything that uses OpenGL, whose context must
    /// be current.
    pub fn shut_down(&mut self) {
        // The render context must go before mpv does.
        if let Some(mut render) = self.render.take() {
            // libmpv2 frees the callback before mpv stops calling it. This one
            // holds no data, so nothing is read after it was freed.
            render.set_update_callback(|| ());
            drop(render);
            self.controls.request(Request::Quit);
            // SAFETY: `gl` is current, both objects belong to this player, and
            // nothing draws after this because `render` is gone.
            unsafe {
                self.gl.delete_framebuffer(self.framebuffer);
                self.gl.delete_texture(self.texture);
            }
        }
    }

    /// Gives the texture the clip's display size, or less if the driver's limit
    /// is lower.
    fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let limit = f64::from(self.max_size) / f64::from(width.max(height));
        let fit = |side: u32| (f64::from(side) * limit.min(1.0)).round().max(1.0) as i32;
        let size = (fit(width), fit(height));
        let gl = &self.gl;
        // SAFETY: `gl` is current, and both objects belong to this player. No
        // pixel data is read, since the pointer is null.
        let status = unsafe {
            let previous = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                size.0,
                size.1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.texture),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            // Until the first frame, show black and not leftover memory.
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, previous);
            status
        };
        if status != glow::FRAMEBUFFER_COMPLETE {
            self.size = (0, 0);
            return Err(format!(
                "The graphics driver cannot draw into a {}x{} texture.",
                size.0, size.1
            ));
        }
        self.size = size;
        self.redraw = true;
        Ok(())
    }
}

/// The options for one clip, as mpv's `loadfile` takes them. They choose the
/// streams that an export uses, because mpv would prefer others that the file
/// marks as default.
fn file_options(clip: &ClipInfo) -> String {
    // mpv counts from 1, separately for each kind of stream.
    let mut options = format!("vid={},aid=1", clip.video_index + 1);
    if let Some(crop) = clip.stored_crop {
        // By itself mpv applies it only in Matroska files.
        options += &format!(",video-crop={}x{}+{}+{}", crop.w, crop.h, crop.x, crop.y);
    }
    if let Some(decoder) = clip.decoder {
        // With hardware decoding mpv would ignore the choice.
        options += &format!(",vd={decoder},hwdec=no");
    }
    if clip.seeking == Seeking::Loose {
        options += &format!(",hr-seek-demuxer-offset={LOOSE_SEEK_SECONDS}");
    }
    options
}

/// Runs until `Request::Quit`. Calls into mpv may block here, never on the UI
/// thread.
fn send_requests(
    mpv: &Mpv,
    inbox: &mpsc::Receiver<Request>,
    playback: &Mutex<Playback>,
    repaint: &dyn Fn(),
) {
    let mut queue = VecDeque::new();
    let mut clip = Source::default();
    let mut loop_end: Option<f64> = None;
    let mut looping = false;
    // Whether mpv may have come to the end of the loop. mpv 0.38 and newer then
    // read no further, also after the loop is off, until the next seek.
    let mut is_clipped = false;
    // Whether the last request was a step.
    let mut stepping = false;
    // When mpv got the last seek or step back.
    let mut sent = Instant::now();
    while let Some(request) = queue.pop_front().or_else(|| inbox.recv().ok()) {
        if let Request::Seek(..) = request {
            // mpv's events do not say which seek they belong to. The end of the last
            // one is known only if mpv began with it before it got this one.
            while lock(playback).progress == Progress::Sent
                && sent.elapsed() < Duration::from_millis(500)
            {
                thread::sleep(Duration::from_millis(1));
            }
        }
        if let Request::Seek(..) | Request::Loop(..) = request {
            queue.extend(inbox.try_iter());
        }
        if let Request::Seek(..) = request {
            let mut playback = lock(playback);
            playback.waiting = playback.waiting.saturating_sub(1);
        }
        if is_replaced(&request, &queue) {
            continue;
        }
        let mut is_load = false;
        let result = match request {
            Request::Load(new) => {
                is_load = true;
                clip = *new;
                let (path, options) = (&clip.path, &clip.options);
                mpv.command("loadfile", &[path, "replace", "-1", options])
                    // mpv 0.37 and older have no index, and refuse the extra
                    // argument.
                    .or_else(|_| mpv.command("loadfile", &[path, "replace", options]))
            }
            Request::Pause(paused) => {
                if stepping {
                    // Forgets steps that are still under way. Otherwise mpv
                    // pauses when they are done.
                    let _ = mpv.set_property("pause", true);
                }
                stepping = false;
                looping = true;
                is_clipped = true;
                set_loop_end(mpv, loop_end).and_then(|()| {
                    if paused {
                        pause(mpv, playback, &mut sent)
                    } else {
                        mpv.set_property("pause", false)
                    }
                })
            }
            Request::Seek(seconds, precision) => {
                if stepping {
                    // The seek ends a step that is still under way, and mpv would
                    // play on from there.
                    let _ = mpv.set_property("pause", true);
                }
                is_clipped = looping;
                sent = Instant::now();
                lock(playback).progress = Progress::Sent;
                match precision {
                    Seek::Keyframe => {
                        let target = format!("{:.6}", seconds + clip.offset);
                        mpv.command("seek", &[&target, "absolute+keyframes"])
                    }
                    Seek::Exact => seek_exactly(mpv, clip.target(seconds)),
                }
            }
            Request::Loop(start, end) => {
                // A frame that starts a little before the end is the one at the
                // end, with its time rounded. An export leaves it out too.
                let end = end - tolerance(clip.frame);
                // With nothing but a frame at 0 in the loop, mpv takes the clip for
                // a still picture, and from then on its seeks are wrong.
                loop_end = Some(end.max(clip.second_frame + 0.001));
                loop_end = loop_end.map(|end| end + clip.offset);
                mpv.set_property("ab-loop-a", clip.target(start))
                    .and_then(|()| set_loop_end(mpv, loop_end.filter(|_| looping)))
            }
            // A held key asks for steps faster than mpv plays them, and they would
            // go on after the key is released.
            Request::Step {
                forward: true,
                repeat: true,
                ..
            } if stepping && !mpv.get_property("pause").unwrap_or(true) => {
                continue;
            }
            Request::Step {
                forward,
                repeat,
                sought,
            } => {
                let is_first = !std::mem::replace(&mut stepping, true);
                if is_first || !forward {
                    // mpv may refuse the step and would play on. Not during a step
                    // forward, because this would drop it.
                    let _ = pause(mpv, playback, &mut sent);
                }
                if !wait_for_seek(inbox, &mut queue, playback, sent, repeat) {
                    continue;
                }
                let time = mpv.get_property("time-pos").unwrap_or(clip.offset);
                let time = playhead(time - clip.offset, sought);
                let target = if forward {
                    loop_end
                        .filter(|_| is_clipped)
                        .and_then(|end| step_inside(time, end, &clip))
                } else {
                    // After the last frame mpv's time is that of the sound. The frame
                    // before that is the last one, which is already there.
                    clip.next_to_last_frame.filter(|_| {
                        clip.has_audio && time > clip.last_frame - tolerance(clip.frame)
                    })
                };
                // Otherwise a step from the last selected frame goes to the first.
                looping = false;
                let is_seek = target.is_some() || !forward;
                if is_seek {
                    is_clipped = false;
                    sent = Instant::now();
                    let mut playback = lock(playback);
                    playback.progress = Progress::Sent;
                    if let Some(target) = target.filter(|_| playback.waiting == 0) {
                        playback.await_seek(target);
                    }
                }
                set_loop_end(mpv, None).and_then(|()| match target {
                    Some(target) => seek_exactly(mpv, clip.target(target)),
                    None if forward => mpv.command("frame-step", &[]),
                    None => mpv.command("frame-back-step", &[]),
                })
            }
            Request::Quit => {
                let _ = mpv.command("quit", &[]);
                return;
            }
        };
        if let Err(error) = result {
            let mut playback = lock(playback);
            if is_load {
                playback.error = Some(format!("mpv cannot open this file: {error}"));
            } else {
                // Refused while a clip loads or at its very end. Nothing moves.
                playback.finish_seek();
            }
            drop(playback);
            repaint();
        }
    }
}

/// Whether a request that is still queued makes this one pointless. While the user
/// drags, only the latest position matters.
fn is_replaced(request: &Request, queue: &VecDeque<Request>) -> bool {
    match request {
        Request::Seek(..) => {
            let mut others = queue
                .iter()
                .filter(|next| !matches!(next, Request::Loop(..) | Request::Pause(_)));
            matches!(
                others.next(),
                Some(Request::Seek(..) | Request::Load(_) | Request::Quit)
            )
        }
        Request::Loop(..) => matches!(queue.front(), Some(Request::Loop(..))),
        _ => false,
    }
}

/// Pauses. If a loop is just starting again, mpv never gets there while it is paused:
/// it waits for the end of the sound that was already on its way. So this seeks there.
fn pause(mpv: &Mpv, playback: &Mutex<Playback>, sent: &mut Instant) -> libmpv2::Result<()> {
    mpv.set_property("pause", true)?;
    let is_seeking = mpv.get_property("seeking").unwrap_or(false);
    let is_restarting = is_seeking && lock(playback).progress == Progress::Done;
    if is_restarting && let Ok(target) = mpv.get_property("time-pos") {
        *sent = Instant::now();
        lock(playback).progress = Progress::Sent;
        seek_exactly(mpv, target)?;
    }
    Ok(())
}

fn seek_exactly(mpv: &Mpv, target: f64) -> libmpv2::Result<()> {
    mpv.command("seek", &[&format!("{target:.6}"), "absolute+exact"])
}

/// Waits until mpv is done with the last seek or step back, which it got at `sent`.
/// Until then it drops other steps, and plays on after a dropped step forward.
/// Returns whether the step should still be done: not if a later request goes
/// elsewhere, and not for a held key, which would go on after its release.
fn wait_for_seek(
    inbox: &mpsc::Receiver<Request>,
    queue: &mut VecDeque<Request>,
    playback: &Mutex<Playback>,
    sent: Instant,
    repeat: bool,
) -> bool {
    loop {
        {
            let mut playback = lock(playback);
            // mpv may never begin with a step back that it got during a seek. With other
            // seeks version 0.37 may take a second.
            if playback.progress == Progress::Sent && sent.elapsed() > Duration::from_secs(2) {
                playback.progress = Progress::Done;
            }
            if playback.progress == Progress::Done {
                return true;
            }
        }
        queue.extend(inbox.try_iter());
        let goes_on = |next: &Request| matches!(next, Request::Step { .. } | Request::Loop(..));
        if repeat || !queue.iter().all(goes_on) {
            return false;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// Where to seek for a step forward from a frame inside the loop. After such a
/// frame mpv may read no further, so it cannot step.
fn step_inside(time: f64, loop_end: f64, clip: &Source) -> Option<f64> {
    let loop_end = loop_end - clip.offset;
    // The time is a little after the end if it is that of the sound.
    let is_inside = time < loop_end + 2.0 * tolerance(clip.frame);
    // The first frame that starts more than 1 ms later. After the last frame in the
    // loop that is the first one outside.
    let next = (time + 0.001).min(loop_end) + tolerance(clip.frame);
    (is_inside && loop_end <= clip.last_frame).then_some(next)
}

/// Sets where playback goes back to the start of the selection.
fn set_loop_end(mpv: &Mpv, end: Option<f64>) -> libmpv2::Result<()> {
    match end {
        Some(end) => mpv.set_property("ab-loop-b", end),
        None => mpv.set_property("ab-loop-b", "no"),
    }
}

/// Runs until mpv shuts down.
fn read_events(mpv: &Mpv, playback: &Mutex<Playback>, repaint: &dyn Fn()) {
    loop {
        // A negative timeout waits for as long as it takes.
        let Some(event) = mpv.wait_event(-1.0) else {
            continue;
        };
        let mut playback = lock(playback);
        match event {
            Ok(Event::Shutdown) => return,
            Ok(Event::FileLoaded) => playback.loaded = true,
            Ok(Event::Seek) if playback.progress == Progress::Sent => {
                playback.progress = Progress::Begun;
            }
            // Also comes after loading a clip, when the first seek may already have
            // been requested.
            Ok(Event::PlaybackRestart) if playback.progress == Progress::Begun => {
                playback.finish_seek();
            }
            Ok(Event::PropertyChange { name, change, .. }) => match (name, change) {
                ("time-pos", PropertyData::Double(seconds)) if !playback.seeking => {
                    let seconds = (seconds - playback.offset).max(0.0);
                    playback.position = if playback.paused {
                        playhead(seconds, playback.sought)
                    } else {
                        seconds
                    };
                }
                ("pause", PropertyData::Flag(paused)) => {
                    playback.paused = paused || playback.stepping;
                }
                ("hwdec-current", PropertyData::Str(name)) => playback.hwdec = name.to_owned(),
                _ => continue,
            },
            // The only failure that arrives as an event: playback ended early.
            Err(error) => {
                playback.loaded = false;
                playback.error = Some(format!("mpv cannot play this file: {error}"));
            }
            Ok(_) => continue,
        }
        drop(playback);
        repaint();
    }
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> Result<(), String> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map(|_| ())
        .map_err(|error| format!("Could not start a thread: {error}"))
}

/// Locks even if another thread panicked: the data is plain values.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::{
        crop::Crop,
        probe::probe,
        testing::{Clip, clip_info, ffmpeg, run, scratch_dir},
    };
    use super::*;

    /// mpv without a window or a sound card.
    fn start(clip: &Path) -> Controls {
        let (controls, _) = Controls::start(&test_options(), || ()).unwrap();
        controls.load(&probe(clip).unwrap()).unwrap();
        wait(&controls, "the clip loads", |playback| playback.loaded);
        controls
    }

    fn test_options() -> Vec<(&'static str, &'static str)> {
        OPTIONS
            .iter()
            .map(|&(name, value)| match name {
                "vo" => (name, "null"),
                "hwdec" => (name, "no"),
                _ => (name, value),
            })
            .chain([("ao", "null")])
            .collect()
    }

    fn wait(controls: &Controls, what: &str, done: impl Fn(&Playback) -> bool) -> Playback {
        let started = Instant::now();
        loop {
            let playback = controls.playback();
            if done(&playback) {
                return playback;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out: {what}. {playback:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn whole_clip(duration: f64, first_frame: f64) -> Selection {
        Selection::new(&ClipInfo {
            duration,
            last_frame: duration - 0.04,
            first_frame,
            fps: 25.0,
            ..clip_info(64, 64)
        })
    }

    /// Waits until the playhead is there, and checks that it stays.
    fn stops_at(controls: &Controls, what: &str, seconds: f64) {
        wait(controls, what, is_at(seconds));
        // Longer than a frame of the slowest clip.
        thread::sleep(Duration::from_millis(700));
        let playback = controls.playback();
        assert!(is_at(seconds)(&playback), "{what} goes on: {playback:?}");
    }

    /// In Matroska the times of mpv and ffprobe can differ by a few milliseconds.
    fn is_at(seconds: f64) -> impl Fn(&Playback) -> bool {
        move |playback| !playback.seeking && (playback.position - seconds).abs() < 0.005
    }

    #[test]
    fn the_selection_holds_at_least_one_frame() {
        let whole = whole_clip(10.0, 0.0);
        assert_eq!((whole.start, whole.end, whole.length()), (0.0, 10.0, 10.0));
        let selection = whole.with_start(2.0).with_end(6.0);
        assert_eq!((selection.start, selection.end), (2.0, 6.0));
        assert_eq!(selection.with_start(8.0).start, 6.0 - 0.04);
        assert_eq!(selection.with_end(1.0).end, 2.0 + 0.04);
        assert_eq!(whole.with_start(-1.0).with_end(99.0), whole);
        // A clip shorter than its frame.
        let still = whole_clip(0.01, 0.0);
        assert_eq!(still.with_start(1.0).with_end(0.0), still);
    }

    #[test]
    fn the_selection_starts_no_later_than_the_last_frame() {
        // The audio goes on for a little longer than the video.
        let clip = Selection {
            latest: 9.96,
            ..whole_clip(10.05, 0.0)
        };
        assert!((clip.with_start(10.05).start - 9.96).abs() < 1e-9);
        assert_eq!(clip.with_start(10.05).end, 10.05);
    }

    #[test]
    fn new_limits_push_the_old_ones_away() {
        let selection = whole_clip(10.0, 0.0).with_start(2.0).with_end(4.0);
        let limits = |selection: Selection| (selection.start, selection.end);
        assert_eq!(limits(selection.starting_at(3.0)), (3.0, 4.0));
        assert_eq!(limits(selection.starting_at(6.0)), (6.0, 10.0));
        assert_eq!(limits(selection.starting_at(4.0)), (4.0, 10.0));
        // The last selected frame, a little late.
        assert_eq!(limits(selection.starting_at(3.9601)), (3.96, 4.0));
        assert_eq!(limits(selection.ending_at(3.0)), (2.0, 3.0));
        assert_eq!(limits(selection.ending_at(1.0)), (0.0, 1.0));
        assert_eq!(limits(selection.ending_at(2.0)), (0.0, 2.0));
        assert_eq!(limits(selection.ending_at(0.0)), (0.0, 0.04));
    }

    #[test]
    fn the_end_of_the_selection_is_exclusive() {
        let selection = whole_clip(10.0, 0.0).with_start(2.0).with_end(6.0);
        assert!(selection.contains(2.0) && selection.contains(5.96));
        assert!(!selection.contains(1.96) && !selection.contains(6.0));
        assert!((selection.last_frame() - 5.96).abs() < 1e-9);
    }

    #[test]
    fn times_snap_to_frames() {
        let clip = whole_clip(10.01, 0.0);
        assert!((clip.snap(2.05) - 2.04).abs() < 1e-9);
        assert!((clip.snap(2.07) - 2.08).abs() < 1e-9);
        assert_eq!(clip.snap(10.0), 10.01);
        // The first frame is shown a little after the audio starts.
        let late = whole_clip(10.01, 0.023);
        assert!((late.snap(2.05) - 2.063).abs() < 1e-9);
        assert_eq!(late.snap(0.0), 0.0);
    }

    #[test]
    fn seeks_and_steps_to_exact_frames() {
        let dir = scratch_dir("player-seek");
        let controls = start(&Clip::new(64, 64).create(&dir, "a b'ü.mp4"));
        controls.set_paused(true);
        controls.seek(1.0, Seek::Exact);
        wait(&controls, "seek to 1 s", is_at(1.0));
        controls.step(true, false);
        wait(&controls, "one frame on", is_at(1.0 + 1.0 / 30.0));
        // mpv ignores a step back while it is still busy with the last one.
        controls.step(false, false);
        wait(&controls, "one frame back", is_at(1.0));
        controls.step(false, false);
        wait(&controls, "another frame back", is_at(1.0 - 1.0 / 30.0));
        assert!(controls.playback().paused);
    }

    #[test]
    fn a_seek_right_after_loading_is_waited_for() {
        let dir = scratch_dir("player-early-seek");
        let clip = Clip::new(640, 360).create(&dir, "clip.mp4");
        let info = probe(&clip).unwrap();
        let controls = start(&clip);
        for _ in 0..20 {
            controls.load(&info).unwrap();
            wait(&controls, "the clip loads", |playback| playback.loaded);
            controls.set_paused(true);
            controls.seek(1.0, Seek::Exact);
            wait(&controls, "seek to 1 s", is_at(1.0));
            controls.step(true, false);
            wait(&controls, "one frame on", is_at(1.0 + 1.0 / 30.0));
        }
    }

    #[test]
    fn steps_out_of_the_selection() {
        let dir = scratch_dir("player-step-out");
        let controls = start(&Clip::new(64, 64).create(&dir, "clip.mp4"));
        controls.set_paused(true);
        controls.set_loop(0.5, 1.0);
        let frame = 1.0 / 30.0;
        controls.seek(1.0 - 2.0 * frame, Seek::Exact);
        wait(&controls, "seek", is_at(1.0 - 2.0 * frame));
        for frames in [-1.0, 0.0, 1.0] {
            controls.step(true, false);
            wait(&controls, "a step", is_at(1.0 + frames * frame));
            assert!(controls.playback().paused);
        }
        // Playing keeps to the selection again.
        controls.seek(0.5, Seek::Exact);
        controls.set_paused(false);
        wait(&controls, "it plays", |playback| {
            !playback.seeking && playback.position > 0.8
        });
        let playback = wait(&controls, "it loops", |playback| playback.position < 0.6);
        assert!(!playback.paused);
    }

    #[test]
    fn steps_on_from_the_last_selected_frame() {
        let dir = scratch_dir("player-step-last");
        let frame = 1.0 / 30.0;
        for clip in [
            Clip::new(64, 64).create(&dir, "sound.mp4"),
            Clip::new(64, 64).silent().create(&dir, "silent.mp4"),
        ] {
            let controls = start(&clip);
            controls.set_paused(true);
            controls.set_loop(0.5, 1.0);
            controls.seek(1.0 - frame, Seek::Exact);
            wait(&controls, "seek", is_at(1.0 - frame));
            for frames in [0.0, 1.0, 2.0] {
                controls.step(true, false);
                wait(&controls, "a step", is_at(1.0 + frames * frame));
            }
            // From outside the selection a step does not go back to its end.
            controls.set_paused(true);
            controls.seek(1.5, Seek::Exact);
            wait(&controls, "seek outside", is_at(1.5));
            controls.step(true, false);
            wait(&controls, "a step outside", is_at(1.5 + frame));
        }
    }

    #[test]
    fn steps_back_from_the_end() {
        let dir = scratch_dir("player-step-end");
        let clip = Clip::new(64, 64).create(&dir, "clip.mp4");
        let frame = 1.0 / 30.0;
        let end = probe(&clip).unwrap().last_frame + frame;
        let controls = start(&clip);
        controls.set_loop(0.0, end);
        controls.set_paused(true);
        controls.seek(end - 3.0 * frame, Seek::Exact);
        wait(&controls, "seek", is_at(end - 3.0 * frame));
        for _ in 0..4 {
            controls.step(true, false);
            thread::sleep(Duration::from_millis(150));
        }
        assert!(controls.playback().position > end - 1.1 * frame);
        for _ in 0..4 {
            controls.step(false, false);
            thread::sleep(Duration::from_millis(150));
        }
        wait(&controls, "four steps back", |playback| {
            playback.position < end - 3.5 * frame
        });
    }

    #[test]
    fn a_clip_opened_from_the_end_of_another_plays() {
        let dir = scratch_dir("player-next");
        let clip = Clip::new(64, 64).silent().create(&dir, "clip.mp4");
        let info = probe(&clip).unwrap();
        let controls = start(&clip);
        for _ in 0..8 {
            controls.set_loop(0.0, 1.5);
            controls.set_paused(true);
            controls.seek(info.last_frame, Seek::Exact);
            for _ in 0..3 {
                controls.step(true, false);
                thread::sleep(Duration::from_millis(60));
            }
            controls.load(&info).unwrap();
            wait(&controls, "it plays", |playback| {
                playback.loaded && playback.position > 0.1 && playback.position < 1.0
            });
        }
    }

    #[test]
    fn a_refused_step_pauses() {
        let dir = scratch_dir("player-step-refused");
        // One keyframe, so that a seek takes a while.
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60").seconds(8.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_loop(7.0, 7.5);
        for forward in [false, true] {
            controls.set_paused(false);
            controls.seek(7.2, Seek::Exact);
            thread::sleep(Duration::from_millis(30));
            controls.step(forward, false);
            thread::sleep(Duration::from_millis(1500));
            let position = controls.playback().position;
            assert!(position < 7.4, "{forward} {position}");
            assert!(controls.playback().paused);
        }
    }

    #[test]
    fn separate_steps_add_up() {
        let dir = scratch_dir("player-step-slow");
        let clip = Clip::from_source("testsrc2=size=64x64:rate=5").seconds(4.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_paused(true);
        controls.seek(0.4, Seek::Exact);
        wait(&controls, "seek", is_at(0.4));
        for _ in 0..4 {
            controls.step(true, false);
            thread::sleep(Duration::from_millis(100));
        }
        wait(&controls, "four steps", is_at(1.2));
    }

    /// Pictures at 60 fps for half a second every second, then one that stays.
    /// The average rate is far below that.
    fn uneven_clip() -> Clip {
        Clip::from_source("testsrc2=size=64x64:rate=60,select='not(mod(n,60))+between(n,250,290)'")
            .args(&["-fps_mode", "passthrough"])
            .seconds(8.0)
    }

    #[test]
    fn a_step_right_after_a_seek_moves_one_frame() {
        let dir = scratch_dir("player-seek-step");
        // One keyframe, so that a seek takes a while.
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60").seconds(6.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_loop(1.0, 3.0);
        controls.set_paused(true);
        for delay in [0, 30, 100, 200, 300] {
            // As when the playhead is dragged and released.
            for time in [2.0, 2.5, 3.0, 3.4] {
                controls.seek(time, Seek::Keyframe);
                thread::sleep(Duration::from_millis(20));
            }
            controls.seek(3.5, Seek::Exact);
            thread::sleep(Duration::from_millis(delay));
            controls.step(true, false);
            stops_at(&controls, "a step after a seek", 3.5 + 1.0 / 60.0);
        }
    }

    #[test]
    fn a_seek_right_after_a_step_does_not_play() {
        let dir = scratch_dir("player-step-seek");
        let clip = Clip::from_source("testsrc2=size=64x64:rate=2").seconds(8.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_loop(0.0, 8.0);
        controls.set_paused(true);
        controls.seek(1.0, Seek::Exact);
        wait(&controls, "seek", is_at(1.0));
        for time in [3.0, 5.0] {
            controls.step(true, false);
            thread::sleep(Duration::from_millis(100));
            controls.seek(time, Seek::Exact);
            stops_at(&controls, "a seek after a step", time);
        }
    }

    #[test]
    fn a_dropped_step_still_pauses() {
        let dir = scratch_dir("player-step-dropped");
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60").seconds(6.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_loop(0.0, 6.0);
        controls.set_paused(false);
        controls.seek(4.0, Seek::Exact);
        controls.step(true, false);
        controls.seek(2.0, Seek::Exact);
        stops_at(&controls, "a seek after a dropped step", 2.0);
    }

    #[test]
    fn steps_show_every_frame_near_the_out_point() {
        let dir = scratch_dir("player-step-uneven");
        let controls = start(&uneven_clip().create(&dir, "clip.mp4"));
        controls.set_loop(4.2, 4.8);
        controls.set_paused(true);
        controls.seek(4.65, Seek::Exact);
        wait(&controls, "seek", is_at(4.65));
        for frame in 280..=290 {
            controls.step(true, false);
            wait(&controls, "a step", is_at(f64::from(frame) / 60.0));
        }
    }

    #[test]
    fn a_step_leaves_a_picture_that_stays_past_the_out_point() {
        let dir = scratch_dir("player-step-still");
        let controls = start(&uneven_clip().create(&dir, "clip.mp4"));
        controls.set_loop(4.2, 5.8);
        // The picture stays from 5 s to 6 s, and the sound goes on.
        for time in [5.05, 5.15] {
            controls.seek(5.0, Seek::Exact);
            controls.set_paused(false);
            wait(&controls, "it plays", |playback| {
                !playback.seeking && playback.position > time
            });
            controls.set_paused(true);
            thread::sleep(Duration::from_millis(200));
            controls.step(true, false);
            wait(&controls, "a step after a pause", is_at(6.0));
        }
        for time in [5.0, 5.3] {
            // The first one turns the loop on again.
            controls.set_paused(true);
            controls.seek(time, Seek::Exact);
            controls.set_paused(true);
            thread::sleep(Duration::from_millis(400));
            wait(&controls, "a click", is_at(time));
            controls.step(true, false);
            wait(&controls, "a step after a click", is_at(6.0));
        }
    }

    #[test]
    fn separate_steps_back_add_up() {
        let dir = scratch_dir("player-step-back");
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60").seconds(4.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_paused(true);
        controls.seek(3.0, Seek::Exact);
        wait(&controls, "seek", is_at(3.0));
        for _ in 0..6 {
            controls.step(false, false);
            thread::sleep(Duration::from_millis(60));
        }
        wait(&controls, "six steps", is_at(3.0 - 0.1));
    }

    #[test]
    fn the_loop_leaves_out_the_frame_at_its_end() {
        let dir = scratch_dir("player-loop-end");
        // Matroska rounds 2.0333 s to 2.033 s.
        let clip = Clip::new(64, 64).silent().seconds(4.0);
        let controls = start(&clip.create(&dir, "clip.mkv"));
        controls.set_paused(true);
        controls.set_loop(1.0, 61.0 / 30.0);
        controls.seek(2.02, Seek::Exact);
        // The last frame before that.
        wait(&controls, "seek", is_at(2.0));
    }

    #[test]
    fn steps_back_from_the_end_whatever_the_sound_does() {
        let dir = scratch_dir("player-step-tail");
        for (name, tail) in [("tail.mp4", 0.5), ("exact.mkv", 0.0), ("tail.mkv", 0.5)] {
            let path = dir.join(name);
            run(ffmpeg()
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=64x64:rate=25:duration=4",
                ])
                .args([
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("sine=duration={}", 4.0 + tail),
                ])
                .args(["-g", "50"])
                .arg(&path));
            let clip = probe(&path).unwrap();
            // Older versions of FFmpeg start the video a little late in Matroska.
            let at = |frame: u32| clip.first_frame + f64::from(frame) / 25.0;
            let last = clip.last_frame;
            assert!((last - at(99)).abs() < 0.002, "{name}: {last}");
            let controls = start(&path);
            controls.set_loop(0.0, clip.duration);
            controls.set_paused(true);
            controls.seek(at(97), Seek::Exact);
            wait(&controls, "seek", is_at(at(97)));
            for _ in 0..4 {
                controls.step(true, false);
                thread::sleep(Duration::from_millis(150));
            }
            // Then again after a click on the last frame.
            for click in [false, true] {
                if click {
                    controls.seek(at(99), Seek::Exact);
                    controls.set_paused(true);
                    thread::sleep(Duration::from_millis(300));
                    wait(&controls, "a click", is_at(at(99)));
                }
                for frame in [98, 97, 96] {
                    controls.step(false, false);
                    wait(&controls, name, is_at(at(frame)));
                }
            }
        }
    }

    #[test]
    fn steps_back_from_a_last_picture_that_is_short() {
        let dir = scratch_dir("player-step-short");
        // One picture a second, but 3 on average.
        let source = "testsrc2=size=64x64:rate=60,select='not(mod(n,60))+lt(n,15)'";
        let clip = || {
            Clip::from_source(source)
                .args(&["-fps_mode", "passthrough"])
                .seconds(7.01)
        };
        for (name, clip) in [
            ("silent.mp4", clip().silent()),
            ("sound.mp4", clip()),
            ("short sound.mp4", clip().args(&["-af", "atrim=end=3"])),
        ] {
            let controls = start(&clip.create(&dir, name));
            controls.set_paused(true);
            controls.seek(7.0, Seek::Exact);
            wait(&controls, "seek", is_at(7.0));
            for time in [6.0, 5.0] {
                controls.step(false, false);
                wait(&controls, name, is_at(time));
            }
        }
    }

    #[test]
    fn a_step_back_from_the_only_picture_stays_there() {
        let dir = scratch_dir("player-step-only");
        let clip = Clip::new(64, 64).args(&["-frames:v", "1"]);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_paused(true);
        controls.seek(0.0, Seek::Exact);
        wait(&controls, "seek", is_at(0.0));
        controls.step(false, false);
        stops_at(&controls, "a step back", 0.0);
    }

    #[test]
    fn counts_from_where_ffmpeg_does_in_matroska() {
        let dir = scratch_dir("player-clock");
        // The video starts later than the sound, but is stored first because of its
        // reordered frames. mpv would count from there.
        let clip = Clip::new(64, 64)
            .args(&["-vf", "settb=1/1000,setpts=PTS+20", "-preset", "medium"])
            .args(&["-fps_mode", "passthrough", "-enc_time_base", "1:1000"])
            .seconds(4.0);
        for (name, clip) in [
            ("early.mkv", clip),
            // The clock of the file does not start at 0.
            (
                "late.mkv",
                Clip::new(64, 64)
                    .seconds(4.0)
                    .args(&["-output_ts_offset", "20"]),
            ),
        ] {
            let path = clip.create(&dir, name);
            let time = probe(&path).unwrap().first_frame + 2.0;
            let controls = start(&path);
            controls.set_paused(true);
            controls.seek(time, Seek::Exact);
            wait(&controls, name, is_at(time));
            for frame in [1.0, 2.0] {
                controls.step(true, false);
                stops_at(&controls, name, time + frame / 30.0);
            }
        }
    }

    #[test]
    fn shows_the_frame_that_an_export_starts_with() {
        let dir = scratch_dir("player-fast");
        for rate in [120, 240] {
            let frame = 1.0 / f64::from(rate);
            let clip = Clip::from_source(&format!("testsrc2=size=64x64:rate={rate}"));
            let controls = start(&clip.create(&dir, &format!("{rate}.mp4")));
            controls.set_loop(0.5, 1.8);
            for part in [0.0, 0.3, 0.5, 0.9] {
                let target = 1.0 + part * frame;
                controls.set_paused(true);
                controls.seek(target, Seek::Exact);
                // An export starts with the first frame from 0.4 frames earlier on.
                let first = 1.0 + (part - 0.4).ceil() * frame;
                let is_at = |time: f64| {
                    move |playback: &Playback| {
                        !playback.seeking && (playback.position - time).abs() < 0.1 * frame
                    }
                };
                wait(&controls, "a click", is_at(first));
                controls.step(true, false);
                wait(&controls, "a step", is_at(first + frame));
            }
        }
    }

    #[test]
    fn a_step_right_after_a_drag_moves_one_frame() {
        let dir = scratch_dir("player-step-drag");
        // One keyframe, so that a seek takes a while.
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60").args(&["-g", "600"]);
        let controls = start(&clip.silent().seconds(5.0).create(&dir, "clip.mp4"));
        controls.set_paused(true);
        for (forward, delay) in [(true, 0), (false, 0), (true, 60), (false, 60), (true, 200)] {
            for time in [3.0, 3.2, 3.5] {
                thread::sleep(Duration::from_millis(17));
                controls.seek(time, Seek::Keyframe);
            }
            controls.set_loop(0.0, 5.0);
            controls.seek(3.5, Seek::Exact);
            controls.set_paused(true);
            thread::sleep(Duration::from_millis(delay));
            controls.step(forward, false);
            let frame = if forward { 1.0 } else { -1.0 } / 60.0;
            stops_at(&controls, "a step after a drag", 3.5 + frame);
        }
    }

    #[test]
    fn a_step_while_a_loop_starts_again_moves_one_frame() {
        let dir = scratch_dir("player-step-loop");
        // One keyframe, so that going back to the start takes a while.
        let clip = Clip::from_source("testsrc2=size=1280x720:rate=60").args(&["-g", "600"]);
        let controls = start(&clip.seconds(4.0).create(&dir, "clip.mp4"));
        controls.set_loop(3.0, 3.1);
        for forward in [true, false, true, false] {
            controls.seek(3.05, Seek::Exact);
            controls.set_paused(false);
            wait(&controls, "playback", |playback| {
                !playback.seeking && playback.position > 3.06
            });
            wait(&controls, "the start", |playback| playback.position < 3.01);
            controls.set_paused(true);
            controls.step(forward, false);
            let frame = if forward { 1.0 } else { -1.0 } / 60.0;
            stops_at(&controls, "a step", 3.0 + frame);
        }
    }

    #[test]
    fn a_seek_goes_on_until_the_last_one_is_done() {
        let mut playback = Playback::default();
        playback.await_seek(1.0);
        playback.progress = Progress::Begun;
        // The user goes elsewhere before mpv is done, and mpv does not know yet.
        playback.await_seek(2.0);
        playback.waiting = 1;
        playback.finish_seek();
        assert!(playback.seeking && playback.position == 2.0);
        playback.waiting = 0;
        playback.finish_seek();
        assert!(!playback.seeking);
    }

    #[test]
    fn the_playhead_stays_where_a_drag_ends() {
        let dir = scratch_dir("player-drag-end");
        // Large frames, so that a seek takes longer than a movement of the mouse.
        let clip = Clip::from_source("testsrc2=size=1920x1080:rate=30").args(&["-g", "15"]);
        let controls = start(&clip.silent().seconds(4.0).create(&dir, "clip.mp4"));
        controls.set_paused(true);
        for gap in (0..40).map(|n| Duration::from_micros(n * 100)) {
            controls.seek(0.5, Seek::Keyframe);
            wait(&controls, "a drag", |playback| !playback.seeking);
            controls.seek(1.2, Seek::Keyframe);
            thread::sleep(gap);
            controls.seek(3.4, Seek::Exact);
            let released = Instant::now();
            while released.elapsed() < Duration::from_millis(120) {
                let position = controls.playback().position;
                assert!((position - 3.4).abs() < 0.005, "{gap:?}: at {position}");
            }
            wait(&controls, "the end of a drag", is_at(3.4));
        }
    }

    #[test]
    fn knows_when_a_later_request_replaces_one() {
        let seek = |time| Request::Seek(time, Seek::Keyframe);
        let step = || Request::Step {
            forward: true,
            repeat: false,
            sought: 0.0,
        };
        let is_replaced = |request: Request, queue: Vec<Request>| {
            super::is_replaced(&request, &queue.into_iter().collect())
        };
        assert!(!is_replaced(seek(1.0), vec![]));
        assert!(is_replaced(seek(1.0), vec![seek(2.0)]));
        assert!(is_replaced(
            seek(1.0),
            vec![Request::Loop(0.0, 1.0), Request::Pause(true), seek(2.0)]
        ));
        assert!(!is_replaced(seek(1.0), vec![step(), seek(2.0)]));
        assert!(!is_replaced(seek(1.0), vec![Request::Loop(0.0, 1.0)]));
        assert!(is_replaced(
            Request::Loop(0.0, 1.0),
            vec![Request::Loop(0.0, 2.0)]
        ));
        assert!(!is_replaced(Request::Loop(0.0, 1.0), vec![seek(2.0)]));
        assert!(!is_replaced(
            Request::Pause(true),
            vec![Request::Pause(false)]
        ));
    }

    #[test]
    fn stops_stepping_when_the_key_is_released() {
        let dir = scratch_dir("player-step-hold");
        let clip = Clip::from_source("testsrc2=size=64x64:rate=10").seconds(4.0);
        let controls = start(&clip.create(&dir, "clip.mp4"));
        controls.set_paused(true);
        controls.seek(0.0, Seek::Exact);
        wait(&controls, "seek", is_at(0.0));
        // The key repeats faster than the clip's frames.
        for press in 0..30 {
            controls.step(true, press > 0);
            assert!(controls.playback().paused);
            thread::sleep(Duration::from_millis(20));
        }
        let released = controls.playback().position;
        assert!(released > 0.15, "{released}");
        thread::sleep(Duration::from_millis(500));
        let stopped = controls.playback().position;
        assert!(stopped - released < 0.15, "{released} to {stopped}");
        // Playing right after a step must not pause again.
        controls.step(true, false);
        controls.set_paused(false);
        wait(&controls, "it plays", |playback| {
            playback.position > stopped + 0.5
        });
        assert!(!controls.playback().paused);
    }

    #[test]
    fn plays_the_streams_that_are_exported() {
        let dir = scratch_dir("player-streams");
        // The second video and the second audio track are marked as default.
        let path = dir.join("two.mkv");
        run(ffmpeg()
            .args(["-f", "lavfi", "-i", "color=red:size=64x64:duration=1"])
            .args(["-f", "lavfi", "-i", "color=blue:size=128x64:duration=1"])
            .args(["-f", "lavfi", "-i", "sine=duration=1"])
            .args(["-map", "0", "-map", "1", "-map", "2", "-map", "2"])
            .args(["-disposition", "0", "-disposition:v:1", "default"])
            .args(["-disposition:a:1", "default"])
            .arg(&path));
        let plain = Clip::new(64, 64).create(&dir, "plain.mp4");
        // A PC without a sound device.
        let mut options = test_options();
        options.retain(|(name, _)| *name != "ao");
        options.extend([("ao", "pcm"), ("ao-pcm-file", "no such folder/audio.wav")]);
        let (controls, mpv) = Controls::start(&options, || ()).unwrap();
        for clip in [&path, &plain, &path] {
            controls.load(&probe(clip).unwrap()).unwrap();
            wait(&controls, "it plays", |playback| playback.position > 0.1);
            let track = |name| mpv.get_property::<String>(name).unwrap();
            assert_eq!((track("vid").as_str(), track("aid").as_str()), ("1", "1"));
        }
    }

    #[test]
    fn options_for_one_clip() {
        let mut clip = clip_info(64, 64);
        assert_eq!(file_options(&clip), "vid=1,aid=1");
        clip.video_index = 1;
        clip.stored_crop = Some(Crop {
            x: 2,
            y: 40,
            w: 640,
            h: 320,
        });
        assert_eq!(file_options(&clip), "vid=2,aid=1,video-crop=640x320+2+40");
        clip.stored_crop = None;
        clip.seeking = Seeking::Loose;
        assert_eq!(file_options(&clip), "vid=2,aid=1,hr-seek-demuxer-offset=11");
        clip.seeking = Seeking::Exact;
        clip.decoder = Some("libvpx");
        assert_eq!(file_options(&clip), "vid=2,aid=1,vd=libvpx,hwdec=no");
    }

    #[test]
    fn seeks_exactly_in_a_transport_stream() {
        let dir = scratch_dir("player-seek-ts");
        let clip = Clip::new(64, 64)
            .seconds(4.0)
            .args(&["-g", "60"])
            .create(&dir, "clip.ts");
        let first_frame = probe(&clip).unwrap().first_frame;
        let controls = start(&clip);
        controls.set_paused(true);
        // Halfway between two keyframes.
        controls.seek(first_frame + 1.5, Seek::Exact);
        wait(&controls, "seek to 1.5 s", is_at(first_frame + 1.5));
    }

    #[test]
    fn loops_inside_the_selection() {
        let dir = scratch_dir("player-loop");
        let controls = start(&Clip::new(64, 64).create(&dir, "clip.mp4"));
        controls.set_loop(0.5, 0.8);
        controls.seek(0.5, Seek::Exact);
        let mut latest = 0.0;
        for _ in 0..2 {
            wait(&controls, "the end nears", |playback| {
                playback.position > 0.7
            });
            latest = wait(&controls, "it starts again", |playback| {
                playback.position < 0.6
            })
            .position;
        }
        // The first frame at or after the start is at 0.5.
        assert!(latest > 0.499, "{latest}");
        assert!(!controls.playback().paused);
    }

    #[test]
    fn loops_the_whole_clip() {
        let dir = scratch_dir("player-loop-all");
        let controls = start(&Clip::new(64, 64).seconds(0.5).create(&dir, "clip.mp4"));
        controls.set_loop(0.0, 0.5);
        for _ in 0..2 {
            wait(&controls, "the end nears", |playback| {
                playback.position > 0.4
            });
            wait(&controls, "it starts again", |playback| {
                playback.position < 0.2
            });
        }
        assert!(!controls.playback().paused);
    }

    #[test]
    fn reports_a_file_it_cannot_play() {
        let dir = scratch_dir("player-error");
        let path = dir.join("broken.mp4");
        std::fs::write(&path, "not a video").unwrap();
        let (controls, _) = Controls::start(&[("vo", "null"), ("ao", "null")], || ()).unwrap();
        controls
            .load(&ClipInfo {
                path,
                ..clip_info(64, 64)
            })
            .unwrap();
        wait(&controls, "the error", |playback| playback.error.is_some());
        assert!(controls.take_error().is_some());
        assert!(controls.take_error().is_none());
    }
}
