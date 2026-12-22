//! Drives the real app in a real window. `tests/window.rs` runs it.
//!
//! On Linux it needs a display: run `xvfb-run -a cargo test` where there is
//! none. On Windows it needs a graphics driver, so it only runs with
//! `cargo test --test window -- --ignored`.

use std::{
    cell::Cell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use eframe::glow::{self, HasContext as _};

use super::{
    testing::{Clip, scratch_dir},
    *,
};

/// One step of the script. Runs after every frame until it returns `true`.
type Step = Box<dyn FnMut(&mut Stage<'_>) -> bool>;

/// What a step can look at and do.
struct Stage<'a> {
    app: &'a mut App,
    gl: &'a glow::Context,
    context: &'a egui::Context,
    /// Input for the next frames, one event per frame.
    input: &'a mut VecDeque<egui::Event>,
}

impl Stage<'_> {
    fn clip(&self) -> &Loaded {
        self.app.clip.as_ref().unwrap()
    }

    fn crop(&self) -> Crop {
        self.clip().cropper.crop()
    }

    fn playback(&self) -> player::Playback {
        self.app.player.controls.playback()
    }

    /// Whether all input was handled and egui has settled.
    fn is_idle(&self) -> bool {
        self.input.is_empty()
            && self
                .context
                .input(|input| input.smooth_scroll_delta().y == 0.0)
    }

    /// A point inside a widget, given as fractions of its size.
    fn point(&self, widget: &'static str, x: f32, y: f32) -> Pos2 {
        let rect = self
            .context
            .read_response(egui::Id::unique(widget))
            .unwrap()
            .rect;
        rect.min + rect.size() * vec2(x, y)
    }

    fn drag(&mut self, from: Pos2, to: Pos2) {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.input.extend([
            egui::Event::PointerMoved(from),
            button(from, true),
            egui::Event::PointerMoved(from + (to - from) / 2.0),
            egui::Event::PointerMoved(to),
            button(to, false),
        ]);
    }

    fn scroll(&mut self, at: Pos2, lines: f32) {
        self.input.extend([
            egui::Event::PointerMoved(at),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, lines),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            },
        ]);
    }

    fn press(&mut self, key: Key) {
        self.input
            .extend([true, false].map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }));
    }
}

struct Driver {
    app: App,
    steps: std::vec::IntoIter<(&'static str, Step)>,
    current: Option<(&'static str, Step)>,
    step_started: Instant,
    input: VecDeque<egui::Event>,
}

impl eframe::App for Driver {
    fn raw_input_hook(&mut self, _context: &egui::Context, raw: &mut egui::RawInput) {
        raw.events.extend(self.input.pop_front());
    }

    fn logic(&mut self, context: &egui::Context, frame: &mut eframe::Frame) {
        self.app.logic(context, frame);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        let context = ui.ctx();
        let Some((name, step)) = &mut self.current else {
            context.send_viewport_cmd(ViewportCommand::Close);
            return;
        };
        let mut stage = Stage {
            app: &mut self.app,
            gl: frame.gl().unwrap(),
            context,
            input: &mut self.input,
        };
        if step(&mut stage) {
            self.current = self.steps.next();
            self.step_started = Instant::now();
        } else {
            assert!(
                self.step_started.elapsed() < Duration::from_secs(20),
                "timed out: {name}. Notice: {:?}, playback: {:?}",
                self.app.notice.as_ref().map(|notice| &notice.text),
                self.app.player.controls.playback(),
            );
        }
        context.request_repaint_after(Duration::from_millis(5));
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.app.on_exit(gl);
    }
}

/// The colour at a point of the video texture, given as fractions of it.
fn pixel(stage: &Stage<'_>, x: f64, y: f64) -> [u8; 3] {
    let (gl, clip) = (stage.gl, &stage.clip().info);
    let mut pixel = [0; 4];
    // SAFETY: eframe keeps the context current while it draws the UI. The buffer
    // has room for the one pixel that is read, and the framebuffer is unbound
    // and deleted again.
    unsafe {
        let framebuffer = gl.create_framebuffer().unwrap();
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::READ_FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(stage.app.player.texture()),
            0,
        );
        gl.read_pixels(
            (x * f64::from(clip.width)) as i32,
            (y * f64::from(clip.height)) as i32,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixel)),
        );
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        gl.delete_framebuffer(framebuffer);
    }
    [pixel[0], pixel[1], pixel[2]]
}

fn is_close(actual: [u8; 3], expected: [u8; 3]) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(actual, expected)| actual.abs_diff(expected) < 40)
}

/// Whether a window can be opened here. Says so if not.
fn can_run() -> bool {
    let asked = std::env::args().any(|arg| arg == "--ignored" || arg == "--include-ignored");
    if cfg!(windows) {
        if !asked {
            println!("window test: ignored. Run `cargo test --test window -- --ignored`.");
        }
        return asked;
    }
    let has_display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    if !has_display {
        println!("window test: SKIPPED, no display. Run `xvfb-run -a cargo test`.");
    }
    has_display
}

pub fn run() {
    if !can_run() {
        return;
    }

    let dir = scratch_dir("window");
    // Red over blue, so that a flipped picture is noticed.
    let two_colours = Clip::from_source(
        "color=red:size=320x120:rate=30[top];color=blue:size=320x120:rate=30[bottom];\
         [top][bottom]vstack",
    )
    .create(&dir, "two colours.mp4");
    let text = dir.join("notes.txt");
    std::fs::write(&text, "not a video").unwrap();

    let mut steps: Vec<(&'static str, Step)> = Vec::new();
    let mut step = |name, step: Step| steps.push((name, step));

    // Opening files
    let paths = [two_colours.clone(), text.clone()];
    step(
        "open two files",
        Box::new(move |stage| {
            stage.app.open(&paths);
            true
        }),
    );
    step(
        "the first one is drawn, top row first",
        Box::new(|stage| {
            stage.app.clip.is_some()
                && is_close(pixel(stage, 0.5, 0.25), [254, 0, 0])
                && is_close(pixel(stage, 0.5, 0.75), [0, 0, 254])
        }),
    );
    step(
        "the second file is reported as ignored",
        Box::new(|stage| {
            let notice = stage.app.notice.as_ref().unwrap();
            assert!(!notice.is_error && notice.text.contains("ignored"));
            true
        }),
    );
    step(
        "it plays",
        Box::new(|stage| stage.playback().position > 0.2),
    );
    step(
        "open a file without video",
        Box::new(move |stage| {
            stage.app.open(std::slice::from_ref(&text));
            true
        }),
    );
    step(
        "the error is shown and the clip stays open",
        Box::new(move |stage| {
            let Some(notice) = &stage.app.notice else {
                return false;
            };
            assert!(notice.is_error && notice.text.contains("notes.txt"));
            assert_eq!(stage.clip().info.path, two_colours);
            true
        }),
    );

    // Editing. The clip is 320x240.
    step(
        "scroll down over the frame",
        Box::new(|stage| {
            assert_eq!(
                stage.crop(),
                Crop {
                    x: 0,
                    y: 0,
                    w: 320,
                    h: 240
                }
            );
            let at = stage.point("preview", 0.5, 0.5);
            stage.scroll(at, -8.0);
            true
        }),
    );
    step(
        "the box shrinks around the cursor",
        Box::new(|stage| {
            if !stage.is_idle() {
                return false;
            }
            let Crop { x, y, w, h } = stage.crop();
            assert!(w < 200 && w.abs_diff(h * 4 / 3) <= 2, "{w}x{h}");
            assert!((x + w / 2).abs_diff(160) <= 2 && (y + h / 2).abs_diff(120) <= 2);
            true
        }),
    );
    step(
        "drag the box to the top left",
        Box::new(|stage| {
            let from = stage.point("preview", 0.5, 0.5);
            let to = stage.point("preview", 0.0, 0.0);
            stage.drag(from, to);
            true
        }),
    );
    let size_before = Rc::new(Cell::new((0, 0)));
    let size = size_before.clone();
    step(
        "it stops at the corner",
        Box::new(move |stage| {
            let crop = stage.crop();
            size.set((crop.w, crop.h));
            stage.is_idle() && (crop.x, crop.y) == (0, 0)
        }),
    );
    let size = size_before.clone();
    step(
        "in the result view, dragging left pans right",
        Box::new(move |stage| {
            assert_eq!((stage.crop().w, stage.crop().h), size.get());
            stage.app.view_mode = ViewMode::Result;
            let from = stage.point("preview", 0.5, 0.5);
            let to = stage.point("preview", 0.4, 0.5);
            stage.drag(from, to);
            true
        }),
    );
    step(
        "the crop moved right and kept its size",
        Box::new(move |stage| {
            let crop = stage.crop();
            assert_eq!((crop.w, crop.h), size_before.get());
            stage.is_idle() && crop.x > 0 && crop.y == 0
        }),
    );
    step(
        "scroll up in the result view",
        Box::new(|stage| {
            let at = stage.point("preview", 0.5, 0.5);
            stage.scroll(at, 4.0);
            true
        }),
    );
    step(
        "it zooms in",
        Box::new(|stage| stage.is_idle() && stage.crop().w < 140),
    );

    // Trimming. The clip is 2 s long and has 30 fps.
    step(
        "drag the playhead",
        Box::new(|stage| {
            stage.app.view_mode = ViewMode::Edit;
            let from = stage.point("seek bar", 0.1, 0.1);
            let to = stage.point("seek bar", 0.5, 0.1);
            stage.press(Key::Space);
            stage.drag(from, to);
            true
        }),
    );
    step(
        "it lands on the exact frame and stays paused",
        Box::new(|stage| {
            let playback = stage.playback();
            stage.is_idle() && playback.paused && (playback.position - 1.0).abs() < 0.001
        }),
    );
    step(
        "start the selection there",
        Box::new(|stage| {
            stage.press(Key::I);
            true
        }),
    );
    step(
        "drag its end to the left",
        Box::new(|stage| {
            if !stage.is_idle() {
                return false;
            }
            assert!((stage.clip().selection.start - 1.0).abs() < 0.001);
            let from = stage.point("seek bar", 0.995, 0.9);
            let to = stage.point("seek bar", 0.7, 0.9);
            stage.drag(from, to);
            true
        }),
    );
    step(
        "the end sits on a frame and the last frame is shown",
        Box::new(|stage| {
            let end = stage.clip().selection.end;
            let frames = end * 30.0;
            (1.3..1.5).contains(&end)
                && (frames - frames.round()).abs() < 1e-6
                && (stage.playback().position - (end - 1.0 / 30.0)).abs() < 0.001
        }),
    );
    step(
        "play",
        Box::new(|stage| {
            stage.press(Key::Space);
            true
        }),
    );
    step(
        "it loops inside the selection",
        Box::new(|stage| {
            let position = stage.playback().position;
            stage.is_idle() && !stage.playback().paused && (0.999..1.1).contains(&position)
        }),
    );

    // Exporting
    let target = dir.join("out.mp4");
    let job = |stage: &Stage<'_>| {
        let (clip, settings) = (stage.clip(), &stage.app.settings);
        Job {
            clip: clip.info.clone(),
            crop: clip.cropper.crop(),
            start: clip.selection.start,
            end: clip.selection.end,
            settings: settings.clone(),
        }
    };
    let crop_before = Rc::new(Cell::new(None));
    let crop_during = crop_before.clone();
    let path = target.clone();
    step(
        "export, and try to edit meanwhile",
        Box::new(move |stage| {
            crop_before.set(Some(stage.crop()));
            let job = job(stage);
            stage.app.start_export(job, path.clone());
            assert!(stage.app.export.is_some());
            let at = stage.point("preview", 0.5, 0.5);
            stage.scroll(at, -8.0);
            stage.press(Key::O);
            true
        }),
    );
    let path = target.clone();
    step(
        "the edits are ignored and the file is complete",
        Box::new(move |stage| {
            if stage.app.export.is_some() {
                assert_eq!(Some(stage.crop()), crop_during.get());
                return false;
            }
            let saved = stage.app.saved.as_ref().unwrap();
            assert_eq!(saved.path, path);
            let info = probe::probe(&path).unwrap();
            assert_eq!((info.width, info.height), (320, 240));
            assert!((info.duration - stage.clip().selection.length()).abs() < 0.05);
            true
        }),
    );
    let partial = dir.join("cancelled.partial.mkv");
    let (path, unfinished) = (dir.join("cancelled.mkv"), partial.clone());
    step(
        "start a slow export",
        Box::new(move |stage| {
            if stage.app.export.is_none() {
                let mut job = job(stage);
                job.settings.set_container(export::Container::Mkv);
                job.settings.set_codec(export::Codec::Vp9);
                job.settings.resolution = Resolution::Height(2160);
                stage.app.start_export(job, path.clone());
            }
            unfinished.exists()
        }),
    );

    let mut steps = steps.into_iter();
    eframe::run_native(
        "ClipCrop test",
        native_options(),
        Box::new(move |context| {
            Ok(Box::new(Driver {
                app: App::new(context)?,
                current: steps.next(),
                steps,
                step_started: Instant::now(),
                input: VecDeque::new(),
            }))
        }),
    )
    .unwrap();
    // Closing the window stopped the export and removed its file.
    let names = std::fs::read_dir(&dir).unwrap();
    let names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    assert!(target.exists() && !partial.exists(), "{names:?}");
    assert!(!dir.join("cancelled.mkv").exists(), "{names:?}");
    println!("window test: ok");
}
