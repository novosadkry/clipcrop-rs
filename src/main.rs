//! ClipCrop: crop, zoom and trim one video clip.

// A release build opens no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod player;
mod probe;
#[cfg(test)]
mod testing;
#[cfg(test)]
#[allow(dead_code)] // Used by `tests/window.rs`, not by the unit tests.
pub mod window_test;

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

use eframe::egui::{
    self, Align2, Color32, FontId, Key, KeyboardShortcut, Modifiers, Rect, RichText, Ui,
    ViewportCommand, pos2, vec2,
};

use self::{
    player::{Player, Seek},
    probe::ClipInfo,
};

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const PASTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::V);
const COPY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::C);
const CUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::X);

const ERROR: Color32 = Color32::from_rgb(255, 120, 110);
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "webm", "avi", "m4v", "ts", "m2ts", "mts", "mpg", "mpeg", "wmv", "flv",
    "ogv", "3gp", "gif",
];

fn main() -> eframe::Result {
    let options = native_options();
    let result = eframe::run_native(
        "ClipCrop",
        options,
        Box::new(|context| Ok(Box::new(App::new(context)?))),
    );
    if let Err(error) = &result {
        // Without a window there is nowhere else to show it.
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("ClipCrop")
            .set_description(error.to_string())
            .show();
    }
    result
}

fn native_options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 520.0]),
        // libmpv's render API cannot draw into wgpu.
        renderer: eframe::Renderer::Glow,
        // Otherwise egui swallows Ctrl+V when the clipboard holds files and no
        // text. `App::shortcuts` handles these keys.
        clipboard_shortcuts: false,
        ..Default::default()
    }
}

/// A line of text under the toolbar.
struct Notice {
    text: String,
    is_error: bool,
}

/// Results from other threads.
enum Message {
    /// The user closed the file dialog.
    Picked(Option<PathBuf>),
    /// The clipboard's file list.
    Pasted(Result<Vec<PathBuf>, String>),
    /// A probe finished. Holds the number of the request it answers.
    Probed(u64, Result<ClipInfo, String>),
}

/// Sends messages to the UI thread and wakes it up.
#[derive(Clone)]
struct Mailbox {
    sender: mpsc::Sender<Message>,
    context: egui::Context,
}

impl Mailbox {
    /// Runs `work` on its own thread and sends what it returns.
    fn spawn(&self, work: impl FnOnce() -> Message + Send + 'static) {
        let mailbox = self.clone();
        thread::spawn(move || {
            // The receiver is gone only when the app is closing.
            let _ = mailbox.sender.send(work());
            mailbox.context.request_repaint();
        });
    }
}

struct App {
    player: Player,
    texture: egui::TextureId,
    mailbox: Mailbox,
    messages: mpsc::Receiver<Message>,
    clip: Option<ClipInfo>,
    /// Number of the latest request to open a file. Older ones are ignored.
    opening: u64,
    is_opening: bool,
    dialog_open: bool,
    /// How many dropped or pasted files the latest request left out.
    ignored_files: usize,
    notice: Option<Notice>,
    /// The playhead is being dragged.
    scrub: Option<Scrub>,
}

/// A drag of the playhead.
struct Scrub {
    /// Where the pointer is, in seconds.
    position: f64,
    /// Whether to play on after the drag.
    resume: bool,
}

impl App {
    fn new(context: &eframe::CreationContext<'_>) -> Result<Self, String> {
        context.egui_ctx.set_theme(egui::Theme::Dark);
        let gl = context.gl.clone().ok_or("OpenGL is not available.")?;
        let get_proc_address = context
            .get_proc_address
            .clone()
            .ok_or("OpenGL is not available.")?;
        let egui_ctx = context.egui_ctx.clone();
        let player = Player::new(gl, get_proc_address, move || egui_ctx.request_repaint())?;
        let (sender, messages) = mpsc::channel();
        Ok(Self {
            texture: egui::TextureId::default(),
            player,
            mailbox: Mailbox {
                sender,
                context: context.egui_ctx.clone(),
            },
            messages,
            clip: None,
            opening: 0,
            is_opening: false,
            dialog_open: false,
            ignored_files: 0,
            notice: None,
            scrub: None,
        })
    }

    fn show_error(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            text: text.into(),
            is_error: true,
        });
    }

    // Opening files

    /// Opens the first of these files.
    fn open(&mut self, paths: &[PathBuf]) {
        let Some(path) = paths.first().cloned() else {
            return;
        };
        self.opening += 1;
        self.is_opening = true;
        self.ignored_files = paths.len() - 1;
        self.notice = None;
        let number = self.opening;
        self.mailbox
            .spawn(move || Message::Probed(number, probe::probe(&path)));
    }

    fn show_open_dialog(&mut self, frame: &eframe::Frame) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let mut dialog = rfd::FileDialog::new()
            .set_title("Open a video")
            .add_filter("Videos", VIDEO_EXTENSIONS)
            .add_filter("All files", &["*"])
            .set_parent(frame);
        if let Some(folder) = self.clip.as_ref().and_then(|clip| clip.path.parent()) {
            dialog = dialog.set_directory(folder);
        }
        self.mailbox
            .spawn(move || Message::Picked(dialog.pick_file()));
    }

    fn paste_files(&self) {
        self.mailbox.spawn(|| {
            Message::Pasted(
                arboard::Clipboard::new()
                    .and_then(|mut clipboard| clipboard.get().file_list())
                    .map_err(|error| match error {
                        arboard::Error::ContentNotAvailable => {
                            "The clipboard holds no files. Copy a video file first.".to_owned()
                        }
                        error => format!("Could not read the clipboard: {error}"),
                    }),
            )
        });
    }

    fn handle_message(&mut self, message: Message) {
        match message {
            Message::Picked(path) => {
                self.dialog_open = false;
                self.open(path.as_slice());
            }
            Message::Pasted(Ok(paths)) => self.open(&paths),
            Message::Pasted(Err(error)) => self.show_error(error),
            Message::Probed(number, result) if number == self.opening => {
                self.is_opening = false;
                if let Err(error) = result.and_then(|clip| self.set_clip(clip)) {
                    self.show_error(error);
                }
            }
            Message::Probed(..) => {}
        }
    }

    fn set_clip(&mut self, clip: ClipInfo) -> Result<(), String> {
        self.player.load(&clip.path, clip.width, clip.height)?;
        self.player.controls.set_loop(0.0, clip.duration);
        self.scrub = None;
        if self.ignored_files > 0 {
            self.notice = Some(Notice {
                text: format!(
                    "Opened {}. ClipCrop opens one video at a time, so the other {} ignored.",
                    file_name(&clip.path),
                    match self.ignored_files {
                        1 => "file was".to_owned(),
                        count => format!("{count} files were"),
                    }
                ),
                is_error: false,
            });
        }
        self.mailbox
            .context
            .send_viewport_cmd(ViewportCommand::Title(format!(
                "{} - ClipCrop",
                file_name(&clip.path)
            )));
        self.clip = Some(clip);
        Ok(())
    }

    // Input

    fn shortcuts(&mut self, context: &egui::Context, frame: &eframe::Frame) {
        let pressed = |shortcut: &KeyboardShortcut| {
            context.input_mut(|input| input.consume_shortcut(shortcut))
        };
        if pressed(&OPEN) {
            self.show_open_dialog(frame);
        }
        if context.text_edit_focused() {
            for (shortcut, command) in [
                (COPY, ViewportCommand::RequestCopy),
                (CUT, ViewportCommand::RequestCut),
                (PASTE, ViewportCommand::RequestPaste),
            ] {
                if pressed(&shortcut) {
                    context.send_viewport_cmd(command);
                }
            }
            return;
        }
        if pressed(&PASTE) {
            self.paste_files();
        }
        if self.clip.is_none() {
            return;
        }
        let pressed = |key| context.input_mut(|input| input.consume_key(Modifiers::NONE, key));
        if pressed(Key::Space) {
            self.toggle_playback();
        }
        if pressed(Key::ArrowLeft) {
            self.player.controls.step(false);
        }
        if pressed(Key::ArrowRight) {
            self.player.controls.step(true);
        }
    }

    fn toggle_playback(&mut self) {
        self.player
            .controls
            .set_paused(!self.player.controls.playback().paused);
    }

    fn dropped_files(&mut self, context: &egui::Context) {
        let paths: Vec<PathBuf> = context.input(|input| {
            let files = input.raw.dropped_files.iter();
            files.map(|file| file.path().to_path_buf()).collect()
        });
        self.open(&paths);
    }

    // Drawing

    fn toolbar(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        ui.horizontal(|ui| {
            if ui
                .button("Open…")
                .on_hover_text("Ctrl+O, or drop a file on the window")
                .clicked()
            {
                self.show_open_dialog(frame);
            }
            if ui
                .button("Paste")
                .on_hover_text("Ctrl+V. Opens a file copied in Explorer")
                .clicked()
            {
                self.paste_files();
            }
            if self.is_opening {
                ui.spinner();
            } else if let Some(clip) = &self.clip {
                ui.label(format!("{}x{}", clip.width, clip.height));
                let hwdec = self.player.controls.playback().hwdec;
                if !hwdec.is_empty() {
                    ui.weak(format!("Decoder: {hwdec}"));
                }
            }
        });
        if let Some(notice) = &self.notice {
            let mut text = RichText::new(&notice.text);
            if notice.is_error {
                text = text.color(ERROR);
            }
            let dismissed = ui
                .horizontal_wrapped(|ui| {
                    let clicked = ui.small_button("✖").on_hover_text("Dismiss").clicked();
                    ui.label(text);
                    clicked
                })
                .inner;
            if dismissed {
                self.notice = None;
            }
        }
    }

    fn transport(&mut self, ui: &mut Ui) {
        let Some(duration) = self.clip.as_ref().map(|clip| clip.duration) else {
            return;
        };
        let playback = self.player.controls.playback();
        let position = match &self.scrub {
            Some(scrub) => scrub.position,
            None => playback.position.min(duration),
        };
        ui.horizontal(|ui| {
            if play_button(ui, playback.paused).clicked() {
                self.toggle_playback();
            }
            ui.monospace(format!("{} / {}", clock(position), clock(duration)));
        });

        let (area, bar) = ui.allocate_exact_size(
            vec2(ui.available_width(), 24.0),
            egui::Sense::click_and_drag(),
        );
        let track = area.shrink2(vec2(8.0, 8.0));
        let to_x = |time: f64| track.left() + track.width() * (time / duration) as f32;
        let painter = ui.painter();
        painter.rect_filled(track, 3.0, Color32::from_gray(60));
        painter.line_segment(
            [
                pos2(to_x(position), area.top()),
                pos2(to_x(position), area.bottom()),
            ],
            (2.0, Color32::WHITE),
        );

        if let Some(pointer) = bar.interact_pointer_pos() {
            let fraction = f64::from((pointer.x - track.left()) / track.width());
            let time = fraction.clamp(0.0, 1.0) * duration;
            if bar.drag_started() {
                self.player.controls.set_paused(true);
                self.scrub = Some(Scrub {
                    position: time,
                    resume: !playback.paused,
                });
            }
            if let Some(scrub) = &mut self.scrub
                && scrub.position != time
            {
                scrub.position = time;
                self.player.controls.seek(time, Seek::Keyframe);
            }
            if bar.clicked() {
                self.player.controls.seek(time, Seek::Exact);
            }
        }
        if bar.drag_stopped()
            && let Some(scrub) = self.scrub.take()
        {
            self.player.controls.seek(scrub.position, Seek::Exact);
            self.player.controls.set_paused(!scrub.resume);
        }
    }

    fn preview(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, 0.0, Color32::from_gray(12));
        let Some(clip) = &self.clip else {
            ui.painter().text(
                area.center(),
                Align2::CENTER_CENTER,
                "Drop a video here, press Ctrl+O to choose one,\nor copy a file and press Ctrl+V",
                FontId::proportional(18.0),
                Color32::GRAY,
            );
            return;
        };
        let size = vec2(clip.width as f32, clip.height as f32);
        let scale = (area.width() / size.x).min(area.height() / size.y);
        ui.painter().image(
            self.texture,
            Rect::from_center_size(area.center(), size * scale),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
}

impl eframe::App for App {
    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(message) = self.messages.try_recv() {
            self.handle_message(message);
        }
        self.dropped_files(context);
        if let Some(error) = self.player.controls.take_error() {
            self.show_error(error);
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        if self.texture == egui::TextureId::default() {
            self.texture = frame.register_native_glow_texture(self.player.texture());
        }
        let context = ui.ctx().clone();
        self.shortcuts(&context, frame);
        if let Err(error) = self.player.render() {
            self.show_error(error);
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui, frame);
            ui.add_space(4.0);
        });
        if self.clip.is_some() {
            egui::Panel::bottom("transport").show(ui, |ui| {
                ui.add_space(4.0);
                self.transport(ui);
                ui.add_space(4.0);
            });
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.preview(ui));

        if context.input(|input| !input.raw.hovered_files.is_empty()) {
            let painter = context.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("drop"),
            ));
            let area = context.content_rect();
            painter.rect_filled(area, 0.0, Color32::from_black_alpha(180));
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                "Drop to open",
                FontId::proportional(28.0),
                Color32::WHITE,
            );
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.player.shut_down();
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .display()
        .to_string()
}

/// A play or pause button. Drawn, because egui's fonts have no pause sign.
fn play_button(ui: &mut Ui, paused: bool) -> egui::Response {
    let button = ui
        .add_sized([28.0, 20.0], egui::Button::new(""))
        .on_hover_text("Space");
    let center = button.rect.center();
    let color = ui.visuals().text_color();
    if paused {
        ui.painter().add(egui::Shape::convex_polygon(
            [vec2(-4.0, -6.0), vec2(6.0, 0.0), vec2(-4.0, 6.0)]
                .map(|corner| center + corner)
                .to_vec(),
            color,
            egui::Stroke::NONE,
        ));
    } else {
        for x in [-3.5, 3.5] {
            let bar = Rect::from_center_size(center + vec2(x, 0.0), vec2(3.0, 11.0));
            ui.painter().rect_filled(bar, 0.0, color);
        }
    }
    button
}

/// Formats seconds as `1:02:03.456`, without the hour if there is none.
fn clock(seconds: f64) -> String {
    let milliseconds = (seconds.max(0.0) * 1000.0).round() as u64;
    let (seconds, milliseconds) = (milliseconds / 1000, milliseconds % 1000);
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    match minutes / 60 {
        0 => format!("{minutes}:{seconds:02}.{milliseconds:03}"),
        hours => format!("{hours}:{:02}:{seconds:02}.{milliseconds:03}", minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_shows_hours_only_when_needed() {
        assert_eq!(clock(0.0), "0:00.000");
        assert_eq!(clock(62.0045), "1:02.005");
        assert_eq!(clock(59.9999), "1:00.000");
        assert_eq!(clock(3723.5), "1:02:03.500");
    }
}
