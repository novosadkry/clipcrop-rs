//! Plays a clip with libmpv and draws it into an OpenGL texture.
//!
//! mpv forbids calling its client API from the thread that renders, because
//! the core may be waiting for that thread. So the UI thread only renders. One
//! thread sends commands to mpv and another one reads its events.

use std::{
    ffi::{CStr, CString, c_void},
    ptr,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
};

use eframe::glow::{self, HasContext as _};
use libmpv2::{
    Format, Mpv,
    events::{Event, PropertyData},
    render::{OpenGLInitParams, RenderContext, RenderParam, RenderParamApiType, mpv_render_update},
};

use super::probe::ClipInfo;

/// Looks up an OpenGL function by name, as eframe provides it.
pub type GetProcAddress = Arc<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

/// Options set before mpv starts. The preview must show what an export
/// contains, so no subtitles, on-screen display or files found next to the clip.
const OPTIONS: &[(&str, &str)] = &[
    ("vo", "libmpv"),
    ("hwdec", "nvdec,auto-copy"),
    ("keep-open", "yes"),
    ("config", "no"),
    ("terminal", "no"),
    ("aid", "1"),
    ("sid", "no"),
    ("osd-level", "0"),
    ("autoload-files", "no"),
    ("load-scripts", "no"),
    ("ytdl", "no"),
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
    /// When the first frame is shown.
    first_frame: f64,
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
        }
    }

    pub fn with_start(self, time: f64) -> Self {
        let latest = (self.end - self.frame).max(0.0);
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

    pub fn length(self) -> f64 {
        self.end - self.start
    }

    /// Whether the frame shown at this time is selected.
    pub fn contains(self, time: f64) -> bool {
        // Times from mpv are a little inexact.
        let tolerance = self.frame / 4.0;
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

#[derive(Debug)]
enum Request {
    Load { path: String, loose_seek: bool },
    Pause(bool),
    Seek(f64, Seek),
    Loop(f64, f64),
    Step { forward: bool },
    Quit,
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
    /// A seek is under way, so positions from mpv are out of date.
    seeking: bool,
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
        *lock(&self.playback) = Playback::default();
        self.request(Request::Pause(false));
        self.request(Request::Load {
            path: path.to_owned(),
            loose_seek: clip.loose_seek.is_some(),
        });
        Ok(())
    }

    pub fn set_paused(&self, paused: bool) {
        lock(&self.playback).paused = paused;
        self.request(Request::Pause(paused));
    }

    pub fn seek(&self, seconds: f64, precision: Seek) {
        let mut playback = lock(&self.playback);
        playback.position = seconds;
        playback.seeking = true;
        drop(playback);
        self.request(Request::Seek(seconds, precision));
    }

    /// Loops between two times. `end` is exclusive.
    pub fn set_loop(&self, start: f64, end: f64) {
        self.request(Request::Loop(start, end));
    }

    /// Shows the next or previous frame and pauses.
    pub fn step(&self, forward: bool) {
        lock(&self.playback).paused = true;
        self.request(Request::Step { forward });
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
        if self.render.take().is_some() {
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

/// Runs until `Request::Quit`. Calls into mpv may block here, never on the UI
/// thread.
fn send_requests(
    mpv: &Mpv,
    inbox: &mpsc::Receiver<Request>,
    playback: &Mutex<Playback>,
    repaint: &dyn Fn(),
) {
    let mut waiting = None;
    while let Some(request) = waiting.take().or_else(|| inbox.recv().ok()) {
        // While the user drags, only the latest position matters.
        if let Request::Seek(..) | Request::Loop(..) = request {
            waiting = inbox.try_recv().ok();
            if waiting.as_ref().is_some_and(|next| {
                std::mem::discriminant(next) == std::mem::discriminant(&request)
            }) {
                continue;
            }
        }
        let result = match &request {
            Request::Load { path, loose_seek } => {
                let early = if *loose_seek { LOOSE_SEEK_SECONDS } else { 0.0 };
                mpv.set_property("hr-seek-demuxer-offset", early)
                    .and_then(|()| mpv.command("loadfile", &[path, "replace"]))
            }
            Request::Pause(paused) => mpv.set_property("pause", *paused),
            Request::Seek(seconds, precision) => {
                let mode = match precision {
                    Seek::Keyframe => "absolute+keyframes",
                    Seek::Exact => "absolute+exact",
                };
                mpv.command("seek", &[&format!("{seconds:.6}"), mode])
            }
            Request::Loop(start, end) => mpv
                .set_property("ab-loop-a", *start)
                .and_then(|()| mpv.set_property("ab-loop-b", *end)),
            Request::Step { forward: true } => mpv.command("frame-step", &[]),
            Request::Step { forward: false } => mpv.command("frame-back-step", &[]),
            Request::Quit => {
                let _ = mpv.command("quit", &[]);
                return;
            }
        };
        if let Err(error) = result {
            let mut playback = lock(playback);
            match request {
                Request::Load { .. } => {
                    playback.error = Some(format!("mpv cannot open this file: {error}"));
                }
                // Refused while a clip loads or at its very end. Nothing moves.
                _ => playback.seeking = false,
            }
            drop(playback);
            repaint();
        }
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
            Ok(Event::PlaybackRestart) => playback.seeking = false,
            Ok(Event::PropertyChange { name, change, .. }) => match (name, change) {
                ("time-pos", PropertyData::Double(seconds)) if !playback.seeking => {
                    playback.position = seconds.max(0.0);
                }
                ("pause", PropertyData::Flag(paused)) => playback.paused = paused,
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
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    use super::super::{
        probe::probe,
        testing::{Clip, clip_info, scratch_dir},
    };
    use super::*;

    /// mpv without a window or a sound card.
    fn start(clip: &Path) -> Controls {
        let options: Vec<_> = OPTIONS
            .iter()
            .map(|&(name, value)| match name {
                "vo" => (name, "null"),
                "hwdec" => (name, "no"),
                _ => (name, value),
            })
            .chain([("ao", "null")])
            .collect();
        let (controls, _) = Controls::start(&options, || ()).unwrap();
        controls.load(&probe(clip).unwrap()).unwrap();
        wait(&controls, "the clip loads", |playback| playback.loaded);
        controls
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
            first_frame,
            fps: 25.0,
            ..clip_info(64, 64)
        })
    }

    fn is_at(seconds: f64) -> impl Fn(&Playback) -> bool {
        move |playback| !playback.seeking && (playback.position - seconds).abs() < 0.002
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
        controls.step(true);
        wait(&controls, "one frame on", is_at(1.0 + 1.0 / 30.0));
        // mpv ignores a step back while it is still busy with the last one.
        controls.step(false);
        wait(&controls, "one frame back", is_at(1.0));
        controls.step(false);
        wait(&controls, "another frame back", is_at(1.0 - 1.0 / 30.0));
        assert!(controls.playback().paused);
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
