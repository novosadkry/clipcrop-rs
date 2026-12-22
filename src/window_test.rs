//! Drives the real app in a real window. `tests/window.rs` runs it.
//!
//! On Linux it needs a display: run `xvfb-run -a cargo test` where there is
//! none. On Windows it needs a graphics driver, so it only runs with
//! `cargo test --test window -- --ignored`.

use std::time::{Duration, Instant};

use eframe::glow::{self, HasContext as _};

use super::{
    testing::{Clip, scratch_dir},
    *,
};

/// One step of the script. Runs after every frame until it returns `true`.
type Step = Box<dyn FnMut(&mut App, &glow::Context) -> bool>;

struct Driver {
    app: App,
    steps: std::vec::IntoIter<(&'static str, Step)>,
    current: Option<(&'static str, Step)>,
    step_started: Instant,
}

impl eframe::App for Driver {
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
        if step(&mut self.app, frame.gl().unwrap()) {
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
fn pixel(app: &App, gl: &glow::Context, x: f64, y: f64) -> [u8; 3] {
    let clip = app.clip.as_ref().unwrap();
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
            Some(app.player.texture()),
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

    step("open two files", {
        let paths = [two_colours.clone(), text.clone()];
        Box::new(move |app, _| {
            app.open(&paths);
            true
        })
    });
    step(
        "the first one is drawn, top row first",
        Box::new(|app, gl| {
            app.player.controls.playback().loaded
                && is_close(pixel(app, gl, 0.5, 0.25), [254, 0, 0])
                && is_close(pixel(app, gl, 0.5, 0.75), [0, 0, 254])
        }),
    );
    step(
        "the second file is reported as ignored",
        Box::new(|app, _| {
            let notice = app.notice.as_ref().unwrap();
            assert!(!notice.is_error && notice.text.contains("ignored"));
            true
        }),
    );
    step(
        "it plays",
        Box::new(|app, _| app.player.controls.playback().position > 0.2),
    );
    step(
        "open a file without video",
        Box::new(move |app, _| {
            app.open(std::slice::from_ref(&text));
            true
        }),
    );
    step(
        "the error is shown and the clip stays open",
        Box::new(move |app, _| {
            let Some(notice) = &app.notice else {
                return false;
            };
            assert!(notice.is_error && notice.text.contains("notes.txt"));
            assert_eq!(app.clip.as_ref().unwrap().path, two_colours);
            true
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
            }))
        }),
    )
    .unwrap();
    println!("window test: ok");
}
