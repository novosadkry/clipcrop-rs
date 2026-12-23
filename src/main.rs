//! ClipCrop: crop, zoom and trim one video clip.

// A release build opens no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod crop;
mod export;
mod player;
mod probe;
#[cfg(test)]
mod testing;
#[cfg(test)]
#[allow(dead_code)] // Used by `tests/window.rs`, not by the unit tests.
pub mod window_test;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
};

use eframe::egui::{
    self, Align2, Color32, FontId, Key, KeyboardShortcut, Modifiers, Pos2, Rect, RichText, Ui,
    ViewportCommand, pos2, vec2,
};

use self::{
    crop::{Area, Aspect, Crop, Cropper, Handle, View},
    export::{Container, Failure, Job, Resolution, Saved, Settings},
    player::{Controls, Player, Seek, Selection},
    probe::ClipInfo,
};

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const PASTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::V);
const COPY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::C);
const CUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::X);

const ERROR: Color32 = Color32::from_rgb(255, 120, 110);
const ACCENT: Color32 = Color32::from_rgb(90, 170, 255);
/// How close the pointer must be to grab a handle, in points.
const GRAB_DISTANCE: f32 = 10.0;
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
    /// The user chose where to save an export, or closed the dialog.
    Target(Box<Job>, Option<PathBuf>),
    Exported(Result<Saved, Failure>),
}

/// Sends messages to the UI thread and wakes it up.
#[derive(Clone)]
struct Mailbox {
    sender: mpsc::Sender<Message>,
    context: egui::Context,
}

impl Mailbox {
    /// Runs `work` on its own thread and sends what it returns.
    fn spawn(&self, work: impl FnOnce() -> Message + Send + 'static) -> JoinHandle<()> {
        let mailbox = self.clone();
        thread::spawn(move || {
            // The receiver is gone only when the app is closing.
            let _ = mailbox.sender.send(work());
            mailbox.context.request_repaint();
        })
    }
}

struct App {
    player: Player,
    texture: egui::TextureId,
    mailbox: Mailbox,
    messages: mpsc::Receiver<Message>,
    clip: Option<Loaded>,
    /// Number of the latest request to open a file. Older ones are ignored.
    opening: u64,
    is_opening: bool,
    dialog_open: bool,
    /// How many dropped or pasted files the latest request left out.
    ignored_files: usize,
    notice: Option<Notice>,
    /// The views in the preview, from left to right.
    views: &'static [ViewMode],
    settings: Settings,
    export: Option<Export>,
    /// The last export since the clip was opened.
    saved: Option<Saved>,
}

/// An export that is running.
struct Export {
    control: Arc<export::Control>,
    worker: JoinHandle<()>,
}

/// The open clip and its edits.
struct Loaded {
    info: ClipInfo,
    cropper: Cropper,
    selection: Selection,
    crop_drag: Option<CropDrag>,
    time_drag: Option<TimeDrag>,
}

#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    /// The full frame with the crop box on it.
    Edit,
    /// Only the crop.
    Result,
}

/// A drag in the preview. Every move is applied to the crop as it was when the
/// drag began.
struct CropDrag {
    start: Cropper,
    origin: Pos2,
    kind: CropDragKind,
}

#[derive(Clone, Copy)]
enum CropDragKind {
    /// Moves the box.
    Move,
    /// Resizes the box.
    Resize(Handle),
    /// Moves the picture under a fixed box.
    Pan,
}

/// A drag in the seek bar.
struct TimeDrag {
    target: TimeTarget,
    /// How far the pointer is from the middle of what it dragged.
    offset: f32,
    /// Where the target is, in seconds.
    time: f64,
    /// Whether to play on after the drag.
    resume: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum TimeTarget {
    Playhead,
    Start,
    End,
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
            views: &[ViewMode::Edit],
            settings: Settings::default(),
            export: None,
            saved: None,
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
        if self.export.is_some() {
            self.show_error("Cancel the export or let it finish before you open another video.");
            return;
        }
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
        if let Some(folder) = self.clip.as_ref().and_then(|clip| clip.info.path.parent()) {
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
            Message::Target(job, path) => {
                self.dialog_open = false;
                if let Some(path) = path {
                    self.start_export(*job, path);
                }
            }
            Message::Exported(result) => {
                self.export = None;
                match result {
                    Ok(saved) => self.saved = Some(saved),
                    Err(Failure::Cancelled) => {}
                    Err(Failure::Error(error)) => self.show_error(error),
                }
            }
        }
    }

    /// Replaces the open clip and starts with no edits.
    fn set_clip(&mut self, clip: ClipInfo) -> Result<(), String> {
        self.player.load(&clip)?;
        let selection = Selection::new(&clip);
        self.player
            .controls
            .set_loop(selection.start, selection.end);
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
        self.saved = None;
        self.clip = Some(Loaded {
            cropper: Cropper::new(clip.width, clip.height),
            selection,
            crop_drag: None,
            time_drag: None,
            info: clip,
        });
        Ok(())
    }

    // Exporting

    fn show_save_dialog(&mut self, job: Job, frame: &eframe::Frame) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let container = job.settings.container;
        let stem = job.clip.path.file_stem().unwrap_or_default().display();
        let mut dialog = rfd::FileDialog::new()
            .set_title("Export")
            .add_filter(container.label(), &[container.extension()])
            .set_file_name(format!("{stem} crop.{}", container.extension()))
            .set_parent(frame);
        if let Some(folder) = job.clip.path.parent() {
            dialog = dialog.set_directory(folder);
        }
        self.mailbox
            .spawn(move || Message::Target(Box::new(job), dialog.save_file()));
    }

    fn start_export(&mut self, job: Job, path: PathBuf) {
        if self.export.is_some() {
            return;
        }
        let target = match with_extension(path, job.settings.container.extension()) {
            Ok(target) => target,
            Err(error) => return self.show_error(error),
        };
        self.notice = None;
        self.saved = None;
        if self.is_opening {
            // It would replace the clip that is being exported.
            self.opening += 1;
            self.is_opening = false;
            self.show_error("The other video was not opened because an export started.");
        }
        let context = self.mailbox.context.clone();
        let control = Arc::new(export::Control::new(move || context.request_repaint()));
        let worker = self.mailbox.spawn({
            let control = control.clone();
            move || Message::Exported(export::run(&job, &target, &control))
        });
        self.export = Some(Export { control, worker });
    }

    // Input

    fn shortcuts(&mut self, context: &egui::Context, frame: &eframe::Frame) {
        let pressed = |shortcut: &KeyboardShortcut| {
            context.input_mut(|input| input.consume_shortcut(shortcut))
        };
        if pressed(&OPEN) {
            self.show_open_dialog(frame);
        }
        // Also copies selected text outside of text fields, such as an error.
        if pressed(&COPY) {
            context.send_viewport_cmd(ViewportCommand::RequestCopy);
        }
        if context.text_edit_focused() {
            for (shortcut, command) in [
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
        let pressed = |key| context.input_mut(|input| input.consume_key(Modifiers::NONE, key));
        let Some(clip) = &mut self.clip else {
            return;
        };
        let controls = &self.player.controls;
        if clip.time_drag.is_some() {
            return;
        }
        // Whether a key arrives only because it is held, or `None` if it does not.
        let held = |wanted| {
            context.input_mut(|input| {
                let is_new = input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == wanted
                    )
                });
                let arrived = input.consume_key(Modifiers::NONE, wanted);
                arrived.then_some(!is_new)
            })
        };
        if held(Key::Space) == Some(false) {
            clip.toggle_playback(controls);
        }
        for (key, forward) in [(Key::ArrowLeft, false), (Key::ArrowRight, true)] {
            if let Some(is_held) = held(key) {
                controls.step(forward, is_held);
            }
        }
        let playhead = controls.playback().position;
        if self.export.is_some() {
            return;
        }
        if pressed(Key::I) {
            clip.select(clip.selection.starting_at(playhead), controls);
        }
        if pressed(Key::O) {
            clip.select(clip.selection.ending_at(playhead), controls);
        }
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
        let is_exporting = self.export.is_some();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!is_exporting, |ui| {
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
            });
            if self.is_opening {
                ui.spinner();
            }
            if let Some(clip) = &mut self.clip {
                ui.separator();
                let both: &[_] = &[ViewMode::Edit, ViewMode::Result];
                for (views, label) in [
                    (&both[..1], "Edit"),
                    (&both[1..], "Result"),
                    (both, "Side by side"),
                ] {
                    ui.selectable_value(&mut self.views, views, label);
                }
                ui.separator();
                ui.add_enabled_ui(!is_exporting, |ui| clip.crop_controls(ui));
                let hwdec = self.player.controls.playback().hwdec;
                if !hwdec.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let name = if hwdec == "no" { "software" } else { &hwdec };
                        ui.weak(format!("Decoder: {name}"));
                    });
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
                    let clicked = ui.small_button("×").on_hover_text("Dismiss").clicked();
                    ui.label(text);
                    clicked
                })
                .inner;
            if dismissed {
                self.notice = None;
            }
        }
    }

    fn export_panel(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let Some(clip) = &self.clip else {
            return;
        };
        ui.add_space(8.0);
        ui.heading("Export");
        ui.add_space(6.0);
        let job = Job {
            clip: clip.info.clone(),
            crop: clip.cropper.crop(),
            start: clip.selection.start,
            end: clip.selection.end,
            settings: self.settings.clone(),
        };
        ui.add_enabled_ui(self.export.is_none(), |ui| {
            export_settings(ui, &mut self.settings, &job);
        });
        ui.add_space(10.0);

        if let Some(export) = &self.export {
            let progress = export.control.progress();
            let bar = egui::ProgressBar::new(progress.fraction);
            ui.add(bar.show_percentage());
            ui.horizontal_wrapped(|ui| {
                if let Some(route) = progress.route {
                    ui.label(route.to_string());
                }
                if let Some(speed) = progress.speed {
                    ui.weak(format!("{speed:.1}x real time"));
                }
            });
            if progress.frames == 0 {
                ui.weak("Starting. This can take a while.");
            }
            if progress.second_try {
                ui.weak("The file was too big. Trying again with a lower bitrate.");
            }
            ui.add_space(4.0);
            if ui.button("Cancel").clicked() {
                export.control.cancel();
            }
            return;
        }

        let problem = job.problem();
        let enabled = problem.is_none() && !self.dialog_open && !self.is_opening;
        let size = vec2(ui.available_width(), 30.0);
        let button = ui.add_enabled_ui(enabled, |ui| {
            ui.add_sized(size, egui::Button::new("Export…"))
        });
        if button.inner.clicked() {
            self.show_save_dialog(job, frame);
        }
        if let Some(problem) = problem {
            ui.colored_label(ERROR, problem);
        }
        if let Some(saved) = &self.saved {
            ui.add_space(10.0);
            ui.label(format!("Saved {}", file_name(&saved.path)))
                .on_hover_text(saved.path.display().to_string());
            let megabytes = saved.bytes as f64 / 1e6;
            ui.weak(format!("{megabytes:.2} MB, made on the {}", saved.route));
            if let Some(warning) = &saved.warning {
                ui.colored_label(ERROR, warning);
            }
            if ui.button("Show in folder").clicked()
                && let Err(error) = show_in_folder(&saved.path)
            {
                self.show_error(format!("Could not open the folder: {error}"));
            }
        }
    }

    fn preview(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, 0.0, Color32::from_gray(12));
        match &mut self.clip {
            Some(clip) => {
                let is_locked = self.export.is_some();
                clip.preview(ui, area, self.texture, self.views, is_locked);
            }
            None => {
                ui.painter().text(
                    area.center(),
                    Align2::CENTER_CENTER,
                    "Drop a video here, press Ctrl+O to choose one,\n\
                     or copy a file and press Ctrl+V",
                    FontId::proportional(18.0),
                    Color32::GRAY,
                );
            }
        }
    }
}

impl Loaded {
    fn toggle_playback(&self, controls: &Controls) {
        let playback = controls.playback();
        if playback.paused && !self.selection.contains(playback.position) {
            controls.seek(self.selection.start, Seek::Exact);
        }
        controls.set_paused(!playback.paused);
    }

    /// Changes the selection and keeps playback inside it.
    fn select(&mut self, selection: Selection, controls: &Controls) {
        self.selection = selection;
        controls.set_loop(selection.start, selection.end);
        let playback = controls.playback();
        if !playback.paused && !selection.contains(playback.position) {
            controls.seek(selection.start, Seek::Exact);
        }
    }

    fn crop_controls(&mut self, ui: &mut Ui) {
        for aspect in Aspect::ALL {
            let button = egui::Button::selectable(self.cropper.aspect() == aspect, aspect.label());
            if ui
                .add_enabled(self.cropper.allows(aspect), button)
                .on_disabled_hover_text("The video is too narrow for this shape.")
                .clicked()
            {
                self.cropper = self.cropper.with_aspect(aspect);
            }
        }
        if ui
            .button("Reset")
            .on_hover_text("Back to the full frame")
            .clicked()
        {
            self.cropper = self.cropper.reset();
        }
        let Crop { x, y, w, h } = self.cropper.crop();
        ui.label(format!("{w}x{h}"))
            .on_hover_text(format!("Left {x}, top {y}"));
    }

    // Preview

    fn preview(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        texture: egui::TextureId,
        views: &[ViewMode],
        is_locked: bool,
    ) {
        // A single view gets the whole area as its left side.
        let (left, right) = area.split_left_right_at_fraction(1.0 / views.len() as f32);
        let panes = views
            .iter()
            .zip([("preview", left), ("second preview", right)]);
        let (width, height) = (f64::from(self.info.width), f64::from(self.info.height));
        let frame = Area {
            x: 0.0,
            y: 0.0,
            w: width,
            h: height,
        };
        let shown = |crop: Crop, mode| match mode {
            ViewMode::Edit => frame,
            ViewMode::Result => crop.into(),
        };
        // Room for the handles of a box at the edge of the frame.
        let fit = |shown, pane: Rect| View::fit(shown, to_area(pane.shrink(14.0)));
        for (&mode, (id, pane)) in panes.clone() {
            let response = ui.interact(pane, egui::Id::unique(id), egui::Sense::drag());
            if !is_locked {
                let view = fit(shown(self.cropper.crop(), mode), pane);
                self.edit_crop(ui, &response, view, mode);
            }
        }
        // Only after all panes, because the drag may belong to any of them.
        if is_locked || ui.ctx().dragged_id().is_none() {
            self.crop_drag = None;
        }

        // The edits above already show in this frame, in every pane.
        let crop = self.cropper.crop();
        for (&mode, (_, pane)) in panes {
            let shown = shown(crop, mode);
            let view = fit(shown, pane);
            let uv = Rect::from_min_size(
                pos2((shown.x / width) as f32, (shown.y / height) as f32),
                vec2((shown.w / width) as f32, (shown.h / height) as f32),
            );
            let picture = to_rect(view.screen);
            ui.painter().image(texture, picture, uv, Color32::WHITE);
            if mode == ViewMode::Edit {
                draw_crop_box(ui.painter(), picture, crop_on_screen(crop, view));
            }
        }
    }

    /// Applies drags and the wheel to the crop.
    fn edit_crop(&mut self, ui: &Ui, response: &egui::Response, view: View, mode: ViewMode) {
        let box_on_screen = crop_on_screen(self.cropper.crop(), view);
        let kind_at = |pointer: Pos2| match mode {
            ViewMode::Result => Some(CropDragKind::Pan),
            ViewMode::Edit => handle_at(box_on_screen, pointer)
                .map(CropDragKind::Resize)
                .or_else(|| {
                    box_on_screen
                        .contains(pointer)
                        .then_some(CropDragKind::Move)
                }),
        };

        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            self.crop_drag = kind_at(origin).map(|kind| CropDrag {
                start: self.cropper,
                origin,
                kind,
            });
        }
        if let (Some(drag), Some(pointer)) = (&self.crop_drag, response.interact_pointer_pos()) {
            let moved = (pointer - drag.origin) / view.scale as f32;
            let (dx, dy) = (f64::from(moved.x), f64::from(moved.y));
            self.cropper = match drag.kind {
                CropDragKind::Move => drag.start.moved(dx, dy),
                CropDragKind::Resize(handle) => drag.start.resized(handle, dx, dy),
                CropDragKind::Pan => drag.start.moved(-dx, -dy),
            };
        }

        let Some(pointer) = response.hover_pos() else {
            return;
        };
        let kind = match &self.crop_drag {
            Some(drag) => Some(drag.kind),
            None => kind_at(pointer),
        };
        if let Some(kind) = kind {
            ui.set_cursor_icon(match kind {
                CropDragKind::Move => egui::CursorIcon::Move,
                CropDragKind::Pan if self.crop_drag.is_some() => egui::CursorIcon::Grabbing,
                CropDragKind::Pan => egui::CursorIcon::Grab,
                CropDragKind::Resize(handle) => match (handle.x, handle.y) {
                    (0, _) => egui::CursorIcon::ResizeVertical,
                    (_, 0) => egui::CursorIcon::ResizeHorizontal,
                    (x, y) if x == y => egui::CursorIcon::ResizeNwSe,
                    _ => egui::CursorIcon::ResizeNeSw,
                },
            });
        }
        // Zooming in the middle of a drag would pull the crop from under it.
        if self.crop_drag.is_some() {
            return;
        }
        // With Ctrl held, or on a touchpad, egui reports the wheel as a zoom.
        let wheel = ui.input(|input| {
            f64::from(input.smooth_scroll_delta().y / 400.0).exp() * f64::from(input.zoom_delta())
        });
        if wheel != 1.0 {
            let (x, y) = view.to_video(pointer.x.into(), pointer.y.into());
            // Rolling up enlarges what is under the cursor: the box in the edit
            // view, the picture in the result view.
            let factor = match mode {
                ViewMode::Edit => wheel,
                ViewMode::Result => 1.0 / wheel,
            };
            self.cropper = self.cropper.zoomed(x, y, factor);
        }
    }

    // Playback

    fn transport(&mut self, ui: &mut Ui, controls: &Controls, is_locked: bool) {
        let playback = controls.playback();
        let duration = self.info.duration;
        let position = match &self.time_drag {
            Some(drag) if drag.target == TimeTarget::Playhead => drag.time,
            _ => playback.position.min(duration),
        };
        ui.horizontal(|ui| {
            if play_button(ui, playback.paused).clicked() {
                self.toggle_playback(controls);
            }
            ui.monospace(format!("{} / {}", clock(position), clock(duration)));
            ui.separator();
            let selection = self.selection;
            for (label, hint, start) in [
                ("In", "I. Starts the selection at the playhead", true),
                ("Out", "O. Ends the selection before the playhead", false),
            ] {
                let button = ui.add_enabled(!is_locked, egui::Button::new(label));
                if button.on_hover_text(hint).clicked() {
                    let selection = if start {
                        selection.starting_at(position)
                    } else {
                        selection.ending_at(position)
                    };
                    self.select(selection, controls);
                }
                let time = if start {
                    selection.start
                } else {
                    selection.end
                };
                ui.monospace(clock(time));
            }
            ui.weak(format!("Selected: {}", clock(selection.length())));
        });
        self.seek_bar(ui, controls, position, !playback.paused, is_locked);
    }

    /// With `is_locked`, only the playhead can be dragged.
    fn seek_bar(
        &mut self,
        ui: &mut Ui,
        controls: &Controls,
        position: f64,
        playing: bool,
        is_locked: bool,
    ) {
        let (_, area) = ui.allocate_space(vec2(ui.available_width(), 34.0));
        let response = ui.interact(area, egui::Id::unique("seek bar"), egui::Sense::drag());
        let duration = self.info.duration;
        // The playhead is dragged in the upper part, the trim handles in the
        // lower one, so that all three can be reached when they meet.
        let track = Rect::from_min_max(
            area.min + vec2(10.0, 8.0),
            pos2(area.right() - 10.0, area.top() + 16.0),
        );
        let to_x = |time: f64| track.left() + track.width() * (time / duration) as f32;
        let to_time = |x: f32| {
            let fraction = f64::from((x - track.left()) / track.width());
            fraction.clamp(0.0, 1.0) * duration
        };

        let target_at = |selection: Selection, pointer: Pos2| {
            let distance = |time| (to_x(time) - pointer.x).abs();
            let (start, end) = (distance(selection.start), distance(selection.end));
            if is_locked || pointer.y < track.bottom() || start.min(end) > GRAB_DISTANCE {
                TimeTarget::Playhead
            } else if start < end || (start == end && pointer.x < to_x(selection.start)) {
                TimeTarget::Start
            } else {
                TimeTarget::End
            }
        };
        if let Some(pointer) = response.hover_pos()
            && target_at(self.selection, pointer) != TimeTarget::Playhead
        {
            ui.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            let target = target_at(self.selection, origin);
            self.time_drag = Some(TimeDrag {
                target,
                offset: match target {
                    TimeTarget::Playhead => 0.0,
                    TimeTarget::Start => origin.x - to_x(self.selection.start),
                    TimeTarget::End => origin.x - to_x(self.selection.end),
                },
                time: f64::NAN,
                resume: playing,
            });
            controls.set_paused(true);
        }
        if let (Some(drag), Some(pointer)) = (&mut self.time_drag, response.interact_pointer_pos())
        {
            let time = to_time(pointer.x - drag.offset);
            if drag.time != time {
                drag.time = time;
                let snapped = self.selection.snap(time);
                match drag.target {
                    TimeTarget::Playhead => {}
                    TimeTarget::Start => self.selection = self.selection.with_start(snapped),
                    TimeTarget::End => self.selection = self.selection.with_end(snapped),
                }
                if !response.drag_stopped() {
                    controls.seek(self.dragged_time(), Seek::Keyframe);
                }
            }
        }
        if response.drag_stopped() && self.time_drag.is_some() {
            controls.set_loop(self.selection.start, self.selection.end);
            let time = self.dragged_time();
            controls.seek(time, Seek::Exact);
            if let Some(drag) = self.time_drag.take() {
                // Playing on from outside of the selection would not loop.
                controls.set_paused(!drag.resume || !self.selection.contains(time));
            }
        }
        // egui sees no drag in a click that is shorter than a frame.
        let clicked = ui.input(|input| {
            let is_click = input.pointer.primary_pressed() && input.pointer.primary_released();
            input.pointer.interact_pos().filter(|_| is_click)
        });
        if let Some(pointer) = clicked
            && self.time_drag.is_none()
            && response.contains_pointer()
            && target_at(self.selection, pointer) == TimeTarget::Playhead
        {
            let time = to_time(pointer.x);
            controls.seek(time, Seek::Exact);
            controls.set_paused(!playing || !self.selection.contains(time));
        }

        let painter = ui.painter();
        let (start, end) = (to_x(self.selection.start), to_x(self.selection.end));
        painter.rect_filled(track, 3.0, Color32::from_gray(60));
        painter.rect_filled(
            Rect::from_x_y_ranges(start..=end, track.y_range()),
            0.0,
            ACCENT.gamma_multiply(0.6),
        );
        for (x, side) in [(start, -1.0), (end, 1.0)] {
            // A flag that points away from the selection.
            painter.add(egui::Shape::convex_polygon(
                vec![
                    pos2(x, track.top()),
                    pos2(x, area.bottom()),
                    pos2(x + side * 9.0, area.bottom()),
                    pos2(x + side * 9.0, track.bottom() + 6.0),
                    pos2(x + side * 2.0, track.top()),
                ],
                ACCENT,
                egui::Stroke::NONE,
            ));
        }
        let x = to_x(position);
        painter.line_segment(
            [pos2(x, area.top()), pos2(x, track.bottom() + 4.0)],
            (2.0, Color32::WHITE),
        );
        painter.circle_filled(pos2(x, area.top() + 4.0), 4.0, Color32::WHITE);
    }

    /// The time to show while something is dragged in the seek bar.
    fn dragged_time(&self) -> f64 {
        match &self.time_drag {
            Some(TimeDrag {
                target: TimeTarget::Playhead,
                time,
                ..
            }) => *time,
            Some(TimeDrag {
                target: TimeTarget::End,
                ..
            }) => self.selection.last_frame(),
            _ => self.selection.start,
        }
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
        if let Some(clip) = &mut self.clip {
            egui::Panel::bottom("transport").show(ui, |ui| {
                ui.add_space(4.0);
                clip.transport(ui, &self.player.controls, self.export.is_some());
                ui.add_space(4.0);
            });
            egui::Panel::right("export")
                .resizable(false)
                .exact_size(250.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| self.export_panel(ui, frame))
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
        if let Some(export) = self.export.take() {
            export.control.cancel();
            // Wait until it has deleted the partial file.
            let _ = export.worker.join();
        }
        self.player.shut_down();
    }
}

/// The controls for everything the user can choose about an export.
fn export_settings(ui: &mut Ui, settings: &mut Settings, job: &Job) {
    let choose = |ui: &mut Ui, id: &str, selected: String, options: &mut dyn FnMut(&mut Ui)| {
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .width(140.0)
            .show_ui(ui, |ui| options(ui));
    };
    egui::Grid::new("export settings")
        .num_columns(2)
        .spacing([10.0, 8.0])
        .show(ui, |ui| {
            ui.label("Format");
            let mut container = settings.container;
            choose(ui, "container", container.label().to_owned(), &mut |ui| {
                for option in Container::ALL {
                    ui.selectable_value(&mut container, option, option.label());
                }
            });
            settings.set_container(container);
            ui.end_row();

            ui.label("Codec");
            let mut codec = settings.codec;
            choose(ui, "codec", codec.label().to_owned(), &mut |ui| {
                for &option in container.codecs() {
                    ui.selectable_value(&mut codec, option, option.label());
                }
            });
            settings.set_codec(codec);
            ui.end_row();

            if codec.has_target_size() {
                ui.label("Aim for");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut settings.limit_size, false, "Quality");
                    ui.selectable_value(&mut settings.limit_size, true, "File size");
                });
                ui.end_row();
            }
            if codec.has_target_size() && settings.limit_size {
                ui.label("At most");
                ui.add(
                    egui::DragValue::new(&mut settings.megabytes)
                        .range(0.1..=100_000.0)
                        .speed(0.1)
                        .max_decimals(1)
                        .suffix(" MB"),
                );
                ui.end_row();
            } else if let Some(range) = codec.quality_range() {
                ui.label("Quality");
                ui.spacing_mut().slider_width = 90.0;
                ui.add(egui::Slider::new(&mut settings.quality, range))
                    .on_hover_text("Lower is better and makes a larger file");
                ui.end_row();
            }

            ui.label("Resolution");
            let name = |resolution| match resolution {
                Resolution::Auto => "Auto".to_owned(),
                Resolution::Height(height) => format!("{height}p"),
                Resolution::Width(width) => format!("{width} px wide"),
            };
            let resolution = &mut settings.resolution;
            choose(ui, "resolution", name(*resolution), &mut |ui| {
                let gif = (container == Container::Gif).then_some(Resolution::Width(480));
                let heights = [2160, 1440, 1080, 720, 480].map(Resolution::Height);
                for option in gif.into_iter().chain([Resolution::Auto]).chain(heights) {
                    ui.selectable_value(resolution, option, name(option));
                }
            });
            ui.end_row();

            ui.label("Frame rate");
            let source = format!("Source ({})", (job.clip.fps * 100.0).round() / 100.0);
            let name = |fps: Option<u32>| fps.map_or(source.clone(), |fps| fps.to_string());
            choose(ui, "fps", name(settings.fps), &mut |ui| {
                for option in [None, Some(60), Some(30), Some(24), Some(15)] {
                    ui.selectable_value(&mut settings.fps, option, name(option));
                }
            });
            ui.end_row();

            if job.clip.has_audio && container != Container::Gif {
                ui.label("Audio");
                ui.checkbox(&mut settings.mute, "Mute");
                ui.end_row();
            }
        });
    let (width, height) = job.output_size();
    ui.add_space(4.0);
    ui.weak(format!("{width}x{height}, {}", clock(job.end - job.start)));
}

/// Makes sure that a path ends in the extension of the container.
fn with_extension(path: PathBuf, extension: &str) -> Result<PathBuf, String> {
    let is_right = path
        .extension()
        .is_some_and(|existing| existing.eq_ignore_ascii_case(extension));
    if is_right {
        return Ok(path);
    }
    let mut path = path.into_os_string();
    path.push(".");
    path.push(extension);
    let path = PathBuf::from(path);
    // The dialog asked about replacing the name without the extension.
    if path.exists() {
        return Err(format!(
            "{} exists already. Export again and choose it, or another name.",
            file_name(&path)
        ));
    }
    Ok(path)
}

/// Opens the system's file manager at a file.
fn show_in_folder(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt as _;
        let mut command = std::process::Command::new("explorer.exe");
        // Explorer has its own rules for quotes. A path cannot contain any.
        let mut argument = std::ffi::OsString::from("/select,\"");
        argument.push(path);
        argument.push("\"");
        command.raw_arg(argument);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(path.parent().unwrap_or(path));
        command
    };
    let mut child = command.spawn()?;
    // Explorer reports failure even when it works, so the result is ignored.
    thread::spawn(move || child.wait());
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .display()
        .to_string()
}

fn to_area(rect: Rect) -> Area {
    Area {
        x: rect.left().into(),
        y: rect.top().into(),
        w: rect.width().into(),
        h: rect.height().into(),
    }
}

fn to_rect(area: Area) -> Rect {
    Rect::from_min_size(
        pos2(area.x as f32, area.y as f32),
        vec2(area.w as f32, area.h as f32),
    )
}

fn crop_on_screen(crop: Crop, view: View) -> Rect {
    let (left, top) = view.to_screen(crop.x.into(), crop.y.into());
    let (right, bottom) = view.to_screen((crop.x + crop.w).into(), (crop.y + crop.h).into());
    Rect::from_min_max(
        pos2(left as f32, top as f32),
        pos2(right as f32, bottom as f32),
    )
}

/// Where a handle of the crop box is on the screen.
fn handle_position(crop: Rect, handle: Handle) -> Pos2 {
    crop.center() + crop.size() / 2.0 * vec2(handle.x.into(), handle.y.into())
}

fn handle_at(crop: Rect, pointer: Pos2) -> Option<Handle> {
    // In a small box the handles must leave some room to grab the box itself.
    let reach = GRAB_DISTANCE.min(crop.size().min_elem() / 4.0).max(4.0);
    Handle::ALL.into_iter().find(|&handle| {
        let offset = pointer - handle_position(crop, handle);
        offset.x.abs() <= reach && offset.y.abs() <= reach
    })
}

/// Dims everything outside the crop and draws the box with its handles.
fn draw_crop_box(painter: &egui::Painter, frame: Rect, crop: Rect) {
    let dim = Color32::from_black_alpha(160);
    for outside in [
        Rect::from_min_max(frame.min, pos2(frame.right(), crop.top())),
        Rect::from_min_max(pos2(frame.left(), crop.bottom()), frame.max),
        Rect::from_min_max(
            pos2(frame.left(), crop.top()),
            pos2(crop.left(), crop.bottom()),
        ),
        Rect::from_min_max(
            pos2(crop.right(), crop.top()),
            pos2(frame.right(), crop.bottom()),
        ),
    ] {
        if outside.is_positive() {
            painter.rect_filled(outside, 0.0, dim);
        }
    }
    painter.rect_stroke(crop, 0.0, (1.5, Color32::WHITE), egui::StrokeKind::Middle);
    for handle in Handle::ALL {
        let square = Rect::from_center_size(handle_position(crop, handle), vec2(8.0, 8.0));
        painter.rect(
            square,
            1.0,
            Color32::WHITE,
            (1.0, Color32::BLACK),
            egui::StrokeKind::Outside,
        );
    }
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

    #[test]
    fn exports_get_the_extension_of_their_container() {
        let dir = testing::scratch_dir("extension");
        let check = |name: &str, expected: &str| {
            assert_eq!(
                with_extension(dir.join(name), "mp4"),
                Ok(dir.join(expected))
            );
        };
        check("a.mp4", "a.mp4");
        check("a.MP4", "a.MP4");
        check("a", "a.mp4");
        check("v1.2", "v1.2.mp4");
        check("a.mkv", "a.mkv.mp4");
        // Replacing a file that the user did not choose.
        std::fs::write(dir.join("b.mp4"), "").unwrap();
        check("b.mp4", "b.mp4");
        assert!(with_extension(dir.join("b"), "mp4").is_err());
    }
}
