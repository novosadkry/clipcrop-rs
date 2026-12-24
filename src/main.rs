//! ClipCrop: crop, zoom and trim one video clip.

// A release build opens no console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clip;
mod crop;
mod selection;
mod settings;

#[cfg(target_arch = "wasm32")]
#[path = "web/bridge.rs"]
mod bridge;
// Everything that a browser does in another way.
#[cfg_attr(target_arch = "wasm32", path = "web/export.rs")]
mod export;
#[cfg_attr(target_arch = "wasm32", path = "web/files.rs")]
mod files;
#[cfg_attr(target_arch = "wasm32", path = "web/player.rs")]
mod player;
#[cfg_attr(target_arch = "wasm32", path = "web/probe.rs")]
mod probe;

#[cfg(test)]
mod testing;
#[cfg(test)]
#[allow(dead_code)] // Used by `tests/window.rs`, not by the unit tests.
pub mod window_test;

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

use eframe::egui::{
    self, Align2, Color32, FontId, Key, KeyboardShortcut, Modifiers, Pos2, Rect, RichText, Ui,
    Vec2, pos2, vec2,
};

use self::{
    clip::ClipInfo,
    crop::{Area, Aspect, Crop, Cropper, Handle, View},
    export::{Failure, Saved},
    player::{Controls, Player},
    selection::{Seek, Selection},
    settings::{Container, Job, Resolution, Settings},
};

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);

const ERROR: Color32 = Color32::from_rgb(255, 120, 110);
const ACCENT: Color32 = Color32::from_rgb(90, 170, 255);
/// How close the pointer must be to grab a handle, in points.
const GRAB_DISTANCE: f32 = 10.0;
/// The same for a finger, which covers what it points at.
const TOUCH_GRAB_DISTANCE: f32 = 22.0;
/// Phones go back to the last page if a finger moves in from the edge of the screen. So
/// nothing that is dragged may be closer to it, in points.
const TOUCH_MARGIN: f32 = 28.0;

fn main() -> eframe::Result {
    files::run()
}

/// A line of text under the toolbar.
struct Notice {
    text: String,
    is_error: bool,
}

/// Results of work that does not block the UI.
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
    fn send(&self, message: Message) {
        // The receiver is gone only when the app is closing.
        let _ = self.sender.send(message);
        self.context.request_repaint();
    }
}

struct App {
    player: Player,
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
    /// The export that is running.
    export: Option<files::Running>,
    /// The last export since the clip was opened.
    saved: Option<Saved>,
    /// Whether egui's style is the one for fingers.
    is_touch: bool,
    fingers: files::Fingers,
    /// Whether the user opened the export panel. Only counts where it does not fit
    /// beside everything else.
    wants_export: bool,
}

/// How the interface is arranged.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    /// Everything at once, with the export panel on the right.
    Wide,
    /// For a phone on its side. The controls share one row, and the export panel only
    /// opens on demand.
    Low,
    /// For a phone that is held upright. The export panel takes the place of the controls
    /// at the bottom.
    Narrow,
}

/// How the interface fits the window and what the user points with.
#[derive(Debug, Clone, Copy)]
struct Layout {
    shape: Shape,
    /// The user points with a finger, which needs larger controls.
    is_touch: bool,
}

impl Layout {
    fn new(window: Vec2, is_touch: bool) -> Self {
        // The room that the toolbar and the panels of the wide layout need.
        let least = if is_touch {
            vec2(1000.0, 500.0)
        } else {
            vec2(740.0, 450.0)
        };
        let shape = if window.x >= least.x && window.y >= least.y {
            Shape::Wide
        } else if window.x < 640.0 && window.y >= window.x.min(450.0) {
            Shape::Narrow
        } else {
            Shape::Low
        };
        Self { shape, is_touch }
    }

    fn is_wide(self) -> bool {
        self.shape == Shape::Wide
    }

    /// Moves the buttons of a row closer together where a phone would have no room.
    fn tighten(self, ui: &mut Ui) {
        if !self.is_wide() {
            let spacing = ui.spacing_mut();
            spacing.item_spacing.x = 4.0;
            spacing.button_padding.x = spacing.button_padding.x.min(8.0);
        }
    }

    /// How much larger than for a mouse everything is that ClipCrop draws itself.
    fn scale(self) -> f32 {
        if self.is_touch { 1.5 } else { 1.0 }
    }

    fn grab_distance(self) -> f32 {
        if self.is_touch {
            TOUCH_GRAB_DISTANCE
        } else {
            GRAB_DISTANCE
        }
    }

    /// The room between the edge of the window and handles there.
    fn margin(self, for_mouse: f32) -> f32 {
        if self.is_touch {
            TOUCH_MARGIN
        } else {
            for_mouse
        }
    }
}

/// The open clip and its edits.
struct Loaded {
    info: ClipInfo,
    cropper: Cropper,
    selection: Selection,
    crop_drag: Option<CropDrag>,
    time_drag: Option<TimeDrag>,
    /// When two fingers went down, and whether both did so on the preview.
    pinch: Option<(f64, bool)>,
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
        let player = Player::new(context)?;
        let (sender, messages) = mpsc::channel();
        Ok(Self {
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
            is_touch: false,
            wants_export: false,
            fingers: Default::default(),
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
        files::start_probe(self.opening, path, &self.mailbox);
    }

    fn show_open_dialog(&mut self, frame: &eframe::Frame) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let folder = self.clip.as_ref().and_then(|clip| clip.info.path.parent());
        files::choose_video(folder, frame, &self.mailbox);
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
        files::set_title(
            &self.mailbox.context,
            format!("{} - ClipCrop", file_name(&clip.path)),
        );
        self.saved = None;
        self.wants_export = false;
        self.clip = Some(Loaded {
            cropper: Cropper::new(clip.width, clip.height),
            selection,
            crop_drag: None,
            time_drag: None,
            pinch: None,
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
        files::choose_target(job, frame, &self.mailbox);
    }

    fn start_export(&mut self, job: Job, path: PathBuf) {
        if self.export.is_some() {
            return;
        }
        let running = match files::start_export(job, path, &self.mailbox) {
            Ok(running) => running,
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
        self.export = Some(running);
        // The result shows there, also if the window gets another layout in the meantime.
        self.wants_export = true;
    }

    // Input

    fn shortcuts(&mut self, context: &egui::Context, frame: &eframe::Frame) {
        if context.input_mut(|input| input.consume_shortcut(&OPEN)) {
            self.show_open_dialog(frame);
        }
        files::clipboard_shortcuts(context, &self.mailbox);
        if context.text_edit_focused() {
            return;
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

    // Drawing

    fn toolbar(&mut self, ui: &mut Ui, frame: &eframe::Frame, layout: Layout) {
        let is_exporting = self.export.is_some();
        let is_wide = layout.is_wide();
        ui.horizontal(|ui| {
            layout.tighten(ui);
            ui.add_enabled_ui(!is_exporting, |ui| {
                let mut open = ui.button("Open…");
                if !layout.is_touch {
                    open = open.on_hover_text("Ctrl+O, or drop a file on the window");
                }
                if open.clicked() {
                    self.show_open_dialog(frame);
                }
                // A browser shows files from the clipboard only when Ctrl+V is pressed.
                #[cfg(not(target_arch = "wasm32"))]
                if ui
                    .button("Paste")
                    .on_hover_text("Ctrl+V. Opens a file copied in Explorer")
                    .clicked()
                {
                    files::paste(&self.mailbox);
                }
            });
            // Elsewhere it is in the preview, because here is no room.
            if self.is_opening && is_wide {
                ui.spinner();
            }
            let Some(clip) = &mut self.clip else {
                return;
            };
            if is_wide {
                ui.separator();
            }
            let both: &[_] = &[ViewMode::Edit, ViewMode::Result];
            for (views, label) in [
                (&both[..1], "Edit"),
                (&both[1..], "Result"),
                (both, if is_wide { "Side by side" } else { "Both" }),
            ] {
                ui.selectable_value(&mut self.views, views, label);
            }
            if !is_wide {
                let button = egui::Button::selectable(self.wants_export || is_exporting, "Export");
                if ui.add_enabled(!is_exporting, button).clicked() {
                    self.wants_export = !self.wants_export;
                }
            }
            match layout.shape {
                Shape::Wide => {
                    ui.separator();
                    clip.crop_controls(ui, is_exporting);
                }
                Shape::Low => {
                    ui.add(egui::Separator::default().spacing(8.0));
                    clip.crop_row(ui, is_exporting);
                }
                // They are at the bottom.
                Shape::Narrow => {}
            }
            let hwdec = self.player.controls.playback().hwdec;
            if is_wide && !hwdec.is_empty() {
                decoder_label(ui, &hwdec);
            }
        });
        if let Some(notice) = &self.notice {
            let mut text = RichText::new(&notice.text);
            if notice.is_error {
                text = text.color(ERROR);
            }
            let dismissed = ui
                .horizontal_wrapped(|ui| {
                    let close = if layout.is_touch {
                        ui.button("×")
                    } else {
                        ui.small_button("×")
                    };
                    ui.label(text);
                    close.on_hover_text("Dismiss").clicked()
                })
                .inner;
            if dismissed {
                self.notice = None;
            }
        }
    }

    fn export_panel(&mut self, ui: &mut Ui, frame: &eframe::Frame, layout: Layout) {
        ui.add_space(8.0);
        ui.heading("Export");
        ui.add_space(6.0);
        self.export_settings(ui, layout);
        ui.add_space(10.0);
        if self.export.is_some() {
            self.export_progress(ui, layout);
            ui.add_space(4.0);
            self.cancel_button(ui);
        } else {
            let problem = self.job().and_then(|job| job.problem());
            self.export_button(ui, frame, problem);
            self.saved_export(ui);
        }
    }

    /// The export panel where not all of it fits. The button to export or to cancel is
    /// always in sight, and what matters most comes first in the part that can be scrolled.
    fn short_export_panel(&mut self, ui: &mut Ui, frame: &eframe::Frame, layout: Layout) {
        let is_exporting = self.export.is_some();
        let is_sheet = layout.shape == Shape::Narrow;
        // The rest is for the preview, which keeps some room below a long message.
        let most = (ui.ctx().content_rect().height() * 0.7).min(ui.available_height() - 100.0);
        let mut panel = egui::Panel::bottom("export button").show_separator_line(false);
        if !is_sheet {
            // It is inside of another panel, which has the margins.
            panel = panel.frame(egui::Frame::NONE);
        }
        let button = panel.show(ui, |ui| {
            ui.add_space(4.0);
            if is_exporting {
                self.cancel_button(ui);
            } else {
                // The advice after the first sentence would take the room of the settings.
                let problem = self.job().and_then(|job| job.problem());
                let problem = problem.and_then(|problem| problem.split_inclusive(". ").next());
                self.export_button(ui, frame, problem);
            }
            ui.add_space(6.0);
        });
        let mut content = |ui: &mut Ui| {
            ui.add_space(6.0);
            if is_exporting {
                self.export_progress(ui, layout);
            } else {
                self.saved_export(ui);
                self.export_settings(ui, layout);
            }
            ui.add_space(6.0);
        };
        if is_sheet {
            let most = (most - button.response.rect.height()).max(64.0);
            egui::Panel::bottom("export sheet").show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(most)
                    .min_scrolled_height(most)
                    .show(ui, content)
            });
        } else {
            // egui would take at least 64 points, and cover the button.
            egui::ScrollArea::vertical()
                .min_scrolled_height(0.0)
                .show(ui, &mut content);
        }
    }

    /// What an export would do now.
    fn job(&self) -> Option<Job> {
        self.clip.as_ref().map(|clip| Job {
            clip: clip.info.clone(),
            crop: clip.cropper.crop(),
            start: clip.selection.start,
            end: clip.selection.end,
            settings: self.settings.clone(),
        })
    }

    fn export_settings(&mut self, ui: &mut Ui, layout: Layout) {
        if let Some(job) = self.job() {
            ui.add_enabled_ui(self.export.is_none(), |ui| {
                export_settings(ui, &mut self.settings, &job, layout.is_touch);
            });
        }
    }

    fn export_progress(&mut self, ui: &mut Ui, layout: Layout) {
        let Some(export) = &self.export else {
            return;
        };
        let progress = export.progress();
        let bar = egui::ProgressBar::new(progress.fraction);
        ui.add(bar.show_percentage());
        #[cfg(target_arch = "wasm32")]
        let warning = progress.warning.as_deref();
        #[cfg(not(target_arch = "wasm32"))]
        let warning: Option<&str> = None;
        if layout.is_touch {
            // On a phone on its side hardly more than this can be seen without scrolling.
            if let Some(warning) = warning {
                ui.colored_label(ERROR, warning);
            }
            // Phones stop a page that is hidden.
            ui.weak("Keep this page open until the export is finished.");
        }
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
        if let Some(warning) = warning
            && !layout.is_touch
        {
            ui.colored_label(ERROR, warning);
        }
    }

    fn cancel_button(&self, ui: &mut Ui) {
        if ui.button("Cancel").clicked()
            && let Some(export) = &self.export
        {
            export.cancel();
        }
    }

    fn export_button(&mut self, ui: &mut Ui, frame: &eframe::Frame, problem: Option<&str>) {
        let Some(job) = self.job() else {
            return;
        };
        #[cfg(target_arch = "wasm32")]
        let problem = export::unavailable().or(problem);
        let enabled = problem.is_none() && !self.dialog_open && !self.is_opening;
        let height = ui.spacing().interact_size.y.max(30.0);
        let size = vec2(ui.available_width(), height);
        let button = ui.add_enabled_ui(enabled, |ui| {
            ui.add_sized(size, egui::Button::new("Export…"))
        });
        if button.inner.clicked() {
            self.show_save_dialog(job, frame);
        }
        if let Some(problem) = problem {
            ui.colored_label(ERROR, problem);
        }
    }

    /// Says what became of the last export.
    fn saved_export(&mut self, ui: &mut Ui) {
        let Some(saved) = &self.saved else {
            return;
        };
        ui.add_space(10.0);
        // A page does not learn whether the browser kept the download.
        let done = if cfg!(target_arch = "wasm32") {
            "Finished"
        } else {
            "Saved"
        };
        ui.label(format!("{done} {}", file_name(&saved.path)))
            .on_hover_text(saved.path.display().to_string());
        ui.weak(saved.summary());
        if let Some(warning) = &saved.warning {
            ui.colored_label(ERROR, warning);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if ui.button("Show in folder").clicked()
            && let Err(error) = files::show_in_folder(&saved.path)
        {
            self.show_error(format!("Could not open the folder: {error}"));
        }
        #[cfg(target_arch = "wasm32")]
        if ui
            .button("Download again")
            .on_hover_text(
                "Nothing in your downloads? Allow this site to download files. \
                 The button for it is next to the address.",
            )
            .clicked()
            && let Err(error) = files::download(&saved.path)
        {
            self.show_error(error);
        }
    }

    fn preview(
        &mut self,
        ui: &mut Ui,
        frame: &eframe::Frame,
        texture: egui::TextureId,
        layout: Layout,
    ) {
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, 0.0, Color32::from_gray(12));
        match &mut self.clip {
            Some(clip) => {
                let is_locked = self.export.is_some();
                clip.preview(ui, area, texture, self.views, is_locked, layout);
            }
            None => {
                if layout.is_touch {
                    // There is nothing to drop and no Ctrl key.
                    let button = egui::Button::new(RichText::new("Open a video…").size(20.0));
                    let place = Rect::from_center_size(area.center(), vec2(220.0, 60.0));
                    if !self.is_opening && ui.put(place, button).clicked() {
                        self.show_open_dialog(frame);
                    }
                } else {
                    ui.painter().text(
                        area.center(),
                        Align2::CENTER_CENTER,
                        "Drop a video here, press Ctrl+O to choose one,\n\
                         or copy a file and press Ctrl+V",
                        FontId::proportional(18.0),
                        Color32::GRAY,
                    );
                }
                // The zip of the desktop app has them in a folder.
                #[cfg(target_arch = "wasm32")]
                {
                    let height = if layout.is_touch { 40.0 } else { 20.0 };
                    ui.put(
                        Rect::from_center_size(
                            area.center_bottom() - vec2(0.0, 10.0 + height / 2.0),
                            vec2(area.width(), height),
                        ),
                        egui::Hyperlink::from_label_and_url("Licenses and source", "licenses.html")
                            .open_in_new_tab(true),
                    );
                }
            }
        }
        if self.is_opening && !layout.is_wide() {
            let place = Rect::from_center_size(area.center(), Vec2::splat(40.0));
            ui.put(place, egui::Spinner::new().size(40.0));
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

    /// Adds them one by one, so that a row can continue in the next line.
    fn crop_controls(&mut self, ui: &mut Ui, is_locked: bool) {
        for aspect in Aspect::ALL {
            let button = egui::Button::selectable(self.cropper.aspect() == aspect, aspect.label());
            let is_allowed = self.cropper.allows(aspect);
            let mut button = ui.add_enabled(is_allowed && !is_locked, button);
            if !is_allowed {
                button = button.on_disabled_hover_text("The video is too narrow for this shape.");
            }
            if button.clicked() {
                self.cropper = self.cropper.with_aspect(aspect);
            }
        }
        if ui
            .add_enabled(!is_locked, egui::Button::new("Reset"))
            .on_hover_text("Back to the full frame")
            .clicked()
        {
            self.cropper = self.cropper.reset();
        }
        let Crop { x, y, w, h } = self.cropper.crop();
        ui.add_enabled(!is_locked, egui::Label::new(format!("{w}x{h}")))
            .on_hover_text(format!("Left {x}, top {y}"));
    }

    /// The same in one row that can be scrolled, because the height matters more. A scroll
    /// bar would lie on the buttons and take their clicks, also while it does not show.
    fn crop_row(&mut self, ui: &mut Ui, is_locked: bool) {
        egui::ScrollArea::horizontal()
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .show(ui, |ui| {
                ui.horizontal(|ui| self.crop_controls(ui, is_locked))
            });
    }

    // Preview

    fn preview(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        texture: egui::TextureId,
        views: &[ViewMode],
        is_locked: bool,
        layout: Layout,
    ) {
        let (width, height) = (f64::from(self.info.width), f64::from(self.info.height));
        let frame = Area {
            x: 0.0,
            y: 0.0,
            w: width,
            h: height,
        };
        // Room for the handles of a box at the edge of the frame.
        let margin = vec2(layout.margin(14.0), 14.0);
        let fit = |shown, pane: Rect| View::fit(shown, to_area(pane.shrink2(margin)));
        // A single view gets the whole area as its first part.
        let part = 1.0 / views.len() as f32;
        let beside = area.split_left_right_at_fraction(part);
        let stacked = area.split_top_bottom_at_fraction(part);
        // The frame decides and not the crop, or the views would jump during a drag.
        let is_stacked =
            !layout.is_wide() && fit(frame, stacked.0).scale > fit(frame, beside.0).scale;
        let (first, second) = if is_stacked { stacked } else { beside };
        let panes = views
            .iter()
            .zip([("preview", first), ("second preview", second)]);
        let shown = |crop: Crop, mode| match mode {
            ViewMode::Edit => frame,
            ViewMode::Result => crop.into(),
        };
        // The thumb of a hand that holds a phone rests on the preview. What another finger does
        // somewhere else is then no pinch.
        let fingers = ui.input(|input| input.multi_touch());
        if self.pinch.map(|(time, _)| time) != fingers.map(|fingers| fingers.start_time) {
            // The first finger can have moved here from the seek bar.
            let origin = ui.input(|input| input.pointer.press_origin());
            self.pinch = fingers.map(|fingers| {
                let first = fingers.start_pos;
                let second = fingers.center_pos + (fingers.center_pos - first);
                let is_here = [origin.unwrap_or(first), first, second]
                    .iter()
                    .all(|&finger| area.contains(finger));
                (fingers.start_time, is_here)
            });
        }
        for (&mode, (id, pane)) in panes.clone() {
            let response = ui.interact(pane, egui::Id::unique(id), egui::Sense::drag());
            if !is_locked {
                let view = fit(shown(self.cropper.crop(), mode), pane);
                self.edit_crop(ui, &response, view, mode, layout);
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
                let crop_box = crop_on_screen(crop, view);
                draw_crop_box(ui.painter(), picture, crop_box, layout);
            }
        }
    }

    /// Applies drags, the wheel and two fingers to the crop.
    fn edit_crop(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        view: View,
        mode: ViewMode,
        layout: Layout,
    ) {
        let box_on_screen = crop_on_screen(self.cropper.crop(), view);
        let kind_at = |pointer: Pos2| match mode {
            ViewMode::Result => Some(CropDragKind::Pan),
            ViewMode::Edit => handle_at(box_on_screen, pointer, layout.grab_distance())
                .map(CropDragKind::Resize)
                .or_else(|| {
                    box_on_screen
                        .contains(pointer)
                        .then_some(CropDragKind::Move)
                }),
        };

        if let Some(fingers) = ui.input(|input| input.multi_touch()) {
            // The second one ends the drag of the first. Where that began decides which
            // view they belong to.
            self.crop_drag = None;
            let is_pinch = self.pinch.is_some_and(|(_, is_here)| is_here);
            if is_pinch && response.rect.contains(fingers.start_pos) {
                self.cropper = pinched(self.cropper, view, mode, fingers);
            }
            return;
        }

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

    fn transport(&mut self, ui: &mut Ui, controls: &Controls, is_locked: bool, layout: Layout) {
        let playback = controls.playback();
        let duration = self.info.duration;
        let position = match &self.time_drag {
            Some(drag) if drag.target == TimeTarget::Playhead && drag.time.is_finite() => drag.time,
            _ => playback.position.min(duration),
        };
        let is_playing = !playback.paused;
        if layout.is_wide() {
            ui.horizontal(|ui| {
                self.play_buttons(ui, controls, is_playing, layout);
                ui.monospace(format!("{} / {}", clock(position), clock(duration)));
                ui.separator();
                self.trim_buttons(ui, controls, position, is_locked, true);
                let length = self.selection.length();
                ui.weak(format!("Selected: {}", clock(length)));
            });
            self.seek_bar(ui, controls, position, is_playing, is_locked, layout);
            return;
        }
        let is_low = layout.shape == Shape::Low;
        ui.horizontal(|ui| {
            layout.tighten(ui);
            self.play_buttons(ui, controls, is_playing, layout);
            // As wide as it can get, or it would push the seek bar away under a finger.
            let width = clock(duration).len();
            ui.monospace(format!("{:>width$}", clock(position)));
            self.trim_buttons(ui, controls, position, is_locked, false);
            if is_low {
                self.seek_bar(ui, controls, position, is_playing, is_locked, layout);
            }
        });
        if !is_low {
            self.seek_bar(ui, controls, position, is_playing, is_locked, layout);
        }
    }

    fn play_buttons(&self, ui: &mut Ui, controls: &Controls, is_playing: bool, layout: Layout) {
        // Phones have no arrow keys.
        if layout.is_touch && step_button(ui, false).clicked() {
            controls.step(false, false);
        }
        if play_button(ui, !is_playing, layout).clicked() {
            self.toggle_playback(controls);
        }
        if layout.is_touch && step_button(ui, true).clicked() {
            controls.step(true, false);
        }
    }

    /// The buttons that set the ends of the selection, with their times if there is room.
    fn trim_buttons(
        &mut self,
        ui: &mut Ui,
        controls: &Controls,
        position: f64,
        is_locked: bool,
        has_times: bool,
    ) {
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
            if has_times {
                ui.monospace(clock(time));
            }
        }
    }

    /// With `is_locked`, only the playhead can be dragged.
    fn seek_bar(
        &mut self,
        ui: &mut Ui,
        controls: &Controls,
        position: f64,
        playing: bool,
        is_locked: bool,
        layout: Layout,
    ) {
        let scale = layout.scale();
        let (_, area) = ui.allocate_space(vec2(ui.available_width(), 34.0 * scale));
        let response = ui.interact(area, egui::Id::unique("seek bar"), egui::Sense::drag());
        let duration = self.info.duration;
        // The playhead is dragged in the upper part, the trim handles in the
        // lower one, so that all three can be reached when they meet.
        let margin = layout.margin(10.0);
        let track = Rect::from_min_max(
            area.min + vec2(margin, 8.0 * scale),
            pos2(area.right() - margin, area.top() + 16.0 * scale),
        );
        let to_x = |time: f64| track.left() + track.width() * (time / duration) as f32;
        let to_time = |x: f32| {
            let fraction = f64::from((x - track.left()) / track.width());
            fraction.clamp(0.0, 1.0) * duration
        };

        let target_at = |selection: Selection, pointer: Pos2| {
            let distance = |time| (to_x(time) - pointer.x).abs();
            let (start, end) = (distance(selection.start), distance(selection.end));
            let is_far = start.min(end) > layout.grab_distance();
            if is_locked || pointer.y < track.bottom() || is_far {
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
        // egui sees no drag in a click that is shorter than a frame, but it does if a finger
        // was that fast, because the browser reports a finger twice.
        let clicked = ui.input(|input| {
            let is_click = input.pointer.primary_pressed() && input.pointer.primary_released();
            input.pointer.interact_pos().filter(|_| is_click)
        });
        if let Some(pointer) = clicked
            && self.time_drag.is_none()
            && !response.drag_stopped()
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
                    pos2(x + side * 9.0 * scale, area.bottom()),
                    pos2(x + side * 9.0 * scale, track.bottom() + 6.0 * scale),
                    pos2(x + side * 2.0, track.top()),
                ],
                ACCENT,
                egui::Stroke::NONE,
            ));
        }
        let x = to_x(position);
        painter.line_segment(
            [pos2(x, area.top()), pos2(x, track.bottom() + 4.0 * scale)],
            (2.0, Color32::WHITE),
        );
        let radius = 4.0 * scale;
        painter.circle_filled(pos2(x, area.top() + radius), radius, Color32::WHITE);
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
    fn raw_input_hook(&mut self, _context: &egui::Context, input: &mut egui::RawInput) {
        // While the page is hidden, eframe gives the same events again later.
        if input.viewport().visible() != Some(false) {
            self.fingers.filter(&mut input.events);
        }
    }

    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        // It can change, for example with a mouse on a tablet.
        let is_touch = files::is_touch();
        if is_touch != self.is_touch {
            self.is_touch = is_touch;
            let mut style = egui::Theme::Dark.default_style();
            if is_touch {
                enlarge(&mut style);
            }
            context.set_style_of(egui::Theme::Dark, style);
        }
        while let Ok(message) = self.messages.try_recv() {
            self.handle_message(message);
        }
        self.open(&files::dropped(context));
        if let Some(error) = self.player.controls.take_error() {
            self.show_error(error);
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let texture = self.player.texture_id(frame);
        let context = ui.ctx().clone();
        let mut layout = Layout::new(context.content_rect().size(), self.is_touch);
        if cfg!(not(target_arch = "wasm32")) {
            // Its window cannot get small, but Ctrl and + make everything larger.
            layout.shape = Shape::Wide;
        }
        self.shortcuts(&context, frame);
        if let Err(error) = self.player.render() {
            self.show_error(error);
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui, frame, layout);
            ui.add_space(4.0);
        });
        // The progress of an export and its Cancel button always show.
        let is_locked = self.export.is_some();
        let has_export = layout.is_wide() || self.wants_export || is_locked;
        let is_sheet = has_export && layout.shape == Shape::Narrow;
        if let Some(clip) = &mut self.clip {
            let controls = &self.player.controls;
            if !is_sheet {
                egui::Panel::bottom("transport").show(ui, |ui| {
                    ui.add_space(4.0);
                    if layout.shape == Shape::Narrow {
                        ui.scope(|ui| {
                            layout.tighten(ui);
                            clip.crop_row(ui, is_locked);
                        });
                    }
                    clip.transport(ui, controls, is_locked, layout);
                    ui.add_space(4.0);
                });
            } else {
                // The seek bar is gone, so nobody else would end a drag there.
                if clip.time_drag.take().is_some() {
                    controls.set_loop(clip.selection.start, clip.selection.end);
                }
                // Nothing on the screen could stop it.
                if !controls.playback().paused {
                    controls.set_paused(true);
                }
            }
        }
        if self.clip.is_some() && has_export {
            if is_sheet {
                self.short_export_panel(ui, frame, layout);
            } else {
                egui::Panel::right("export")
                    .resizable(false)
                    .exact_size(if layout.is_touch { 280.0 } else { 250.0 })
                    .show(ui, |ui| {
                        // Large controls need more height than a tablet on its side has.
                        let fits = if layout.is_touch {
                            ui.available_height() > 650.0
                        } else {
                            layout.is_wide() || ui.available_height() > 500.0
                        };
                        if fits {
                            egui::ScrollArea::vertical()
                                .show(ui, |ui| self.export_panel(ui, frame, layout));
                        } else {
                            self.short_export_panel(ui, frame, layout);
                        }
                    });
            }
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.preview(ui, frame, texture, layout));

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
            export.finish();
        }
        self.player.shut_down();
    }
}

/// Adds a slider for fingers. The field for its number is left out, because the keyboard
/// of a phone would cover it.
fn add_slider<T: Copy + Default + Send + Sync + 'static>(
    ui: &mut Ui,
    value: &mut T,
    slider: impl FnOnce(&mut T) -> egui::Slider<'_>,
) {
    ui.spacing_mut().slider_width = 110.0;
    let before = *value;
    let response = ui.add(slider(value).show_value(false));

    // The slider takes every finger that goes down on it, but one that then moves up or down
    // wants to scroll the panel. Has the value from before, and what the finger wants.
    let id = response.id.with("finger");
    if response.drag_started() {
        ui.data_mut(|data| data.insert_temp(id, (before, None::<bool>)));
    }
    let Some((before, mut is_scroll)) = ui.data(|data| data.get_temp::<(T, Option<bool>)>(id))
    else {
        return;
    };
    if is_scroll.is_none()
        && let Some(moved) = ui.input(|input| input.pointer.total_drag_delta())
        && moved.length() > 6.0
    {
        is_scroll = Some(moved.y.abs() > moved.x.abs());
        ui.data_mut(|data| data.insert_temp(id, (before, is_scroll)));
    }
    if is_scroll == Some(true) {
        *value = before;
        let moved = vec2(0.0, ui.input(|input| input.pointer.delta().y));
        ui.scroll_with_delta_animation(moved, egui::style::ScrollAnimation::none());
    }
    if !response.dragged() {
        ui.data_mut(|data| data.remove_temp::<(T, Option<bool>)>(id));
    }
}

/// The controls for everything the user can choose about an export.
fn export_settings(ui: &mut Ui, settings: &mut Settings, job: &Job, is_touch: bool) {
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
                    if !export::offered(option).is_empty() {
                        ui.selectable_value(&mut container, option, option.label());
                    }
                }
            });
            let codecs = export::offered(container);
            if codecs.is_empty() {
                // A browser may not be able to make the one that is chosen at first.
                let mut others = Container::ALL.into_iter();
                container = others
                    .find(|&other| !export::offered(other).is_empty())
                    .unwrap_or(container);
            }
            settings.set_container(container);
            let codecs = export::offered(container);
            if let Some(&first) = codecs.first()
                && !codecs.contains(&settings.codec)
            {
                settings.set_codec(first);
            }
            ui.end_row();

            ui.label("Codec");
            let mut codec = settings.codec;
            choose(ui, "codec", codec.label().to_owned(), &mut |ui| {
                for &option in codecs {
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
                if is_touch {
                    ui.horizontal(|ui| {
                        add_slider(ui, &mut settings.megabytes, |megabytes| {
                            egui::Slider::new(megabytes, 1.0..=2000.0)
                                .logarithmic(true)
                                .max_decimals(1)
                                .clamping(egui::SliderClamping::Edits)
                        });
                        ui.label(format!("{} MB", settings.megabytes));
                    });
                } else {
                    ui.add(
                        egui::DragValue::new(&mut settings.megabytes)
                            .range(0.1..=100_000.0)
                            .speed(0.1)
                            .max_decimals(1)
                            .suffix(" MB"),
                    );
                }
                ui.end_row();
            } else if let Some(range) = codec.quality_range() {
                ui.label("Quality");
                if is_touch {
                    // Fingers get no hover text from a slider.
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            add_slider(ui, &mut settings.quality, |quality| {
                                egui::Slider::new(quality, range)
                            });
                            ui.label(settings.quality.to_string());
                        });
                        ui.weak("Lower is better");
                    });
                } else {
                    ui.spacing_mut().slider_width = 90.0;
                    ui.add(egui::Slider::new(&mut settings.quality, range))
                        .on_hover_text("Lower is better and makes a larger file");
                }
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

/// Moves and scales the crop with two fingers. What was under them stays there: the box in
/// the edit view, the picture in the result view.
fn pinched(cropper: Cropper, view: View, mode: ViewMode, fingers: egui::MultiTouchInfo) -> Cropper {
    let moved = fingers.translation_delta;
    let before = fingers.center_pos - moved;
    let (x, y) = view.to_video(before.x.into(), before.y.into());
    let (dx, dy) = (
        f64::from(moved.x) / view.scale,
        f64::from(moved.y) / view.scale,
    );
    // Two fingers at the same place have no distance to compare with.
    let zoom = f64::from(fingers.zoom_delta);
    let zoom = if zoom.is_normal() { zoom } else { 1.0 };
    match mode {
        ViewMode::Edit => cropper.zoomed(x, y, zoom).moved(dx, dy),
        ViewMode::Result => cropper
            .zoomed(x, y, 1.0 / zoom)
            .moved(-dx / zoom, -dy / zoom),
    }
}

/// Where a handle of the crop box is on the screen.
fn handle_position(crop: Rect, handle: Handle) -> Pos2 {
    crop.center() + crop.size() / 2.0 * vec2(handle.x.into(), handle.y.into())
}

fn handle_at(crop: Rect, pointer: Pos2, grab_distance: f32) -> Option<Handle> {
    // In a small box the handles must leave some room to grab the box itself.
    let reach = grab_distance.min(crop.size().min_elem() / 4.0).max(4.0);
    Handle::ALL.into_iter().find(|&handle| {
        let offset = pointer - handle_position(crop, handle);
        offset.x.abs() <= reach && offset.y.abs() <= reach
    })
}

/// Dims everything outside the crop and draws the box with its handles.
fn draw_crop_box(painter: &egui::Painter, frame: Rect, crop: Rect, layout: Layout) {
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
        let size = Vec2::splat(8.0 * layout.scale());
        let square = Rect::from_center_size(handle_position(crop, handle), size);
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
fn play_button(ui: &mut Ui, paused: bool, layout: Layout) -> egui::Response {
    let hint = if layout.is_touch {
        "Play or pause"
    } else {
        "Space"
    };
    let button = icon_button(ui).on_hover_text(hint);
    let center = button.rect.center();
    let color = ui.visuals().text_color();
    let scale = layout.scale();
    if paused {
        ui.painter().add(egui::Shape::convex_polygon(
            [vec2(-4.0, -6.0), vec2(6.0, 0.0), vec2(-4.0, 6.0)]
                .map(|corner| center + corner * scale)
                .to_vec(),
            color,
            egui::Stroke::NONE,
        ));
    } else {
        for x in [-3.5, 3.5] {
            let size = vec2(3.0, 11.0) * scale;
            let bar = Rect::from_center_size(center + vec2(x * scale, 0.0), size);
            ui.painter().rect_filled(bar, 0.0, color);
        }
    }
    button
}

/// A button for the next or the previous frame, which only fingers need.
fn step_button(ui: &mut Ui, forward: bool) -> egui::Response {
    let (hint, side) = if forward {
        ("One frame forward", 1.0)
    } else {
        ("One frame back", -1.0)
    };
    let button = icon_button(ui).on_hover_text(hint);
    let center = button.rect.center();
    let color = ui.visuals().text_color();
    ui.painter().add(egui::Shape::convex_polygon(
        [vec2(-2.0, -7.0), vec2(8.0, 0.0), vec2(-2.0, 7.0)]
            .map(|corner| center + corner * vec2(side, 1.0))
            .to_vec(),
        color,
        egui::Stroke::NONE,
    ));
    let bar = Rect::from_center_size(center - vec2(7.0 * side, 0.0), vec2(3.0, 14.0));
    ui.painter().rect_filled(bar, 0.0, color);
    button
}

/// A button without a text, to draw on.
fn icon_button(ui: &mut Ui) -> egui::Response {
    let height = ui.spacing().interact_size.y;
    ui.add_sized([height.max(28.0), height], egui::Button::new(""))
}

/// Makes everything large enough for fingers.
fn enlarge(style: &mut egui::Style) {
    for font in style.text_styles.values_mut() {
        font.size *= 1.2;
    }
    let spacing = &mut style.spacing;
    spacing.interact_size = Vec2::splat(40.0);
    spacing.button_padding = vec2(10.0, 4.0);
    spacing.icon_width = 22.0;
    spacing.icon_width_inner = 13.0;
    spacing.icon_spacing = 8.0;
    // Room for more rows of an open list.
    spacing.combo_height = 300.0;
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

/// Shows the decoder at the right end of the row, if there is room. Returns whether it did.
fn decoder_label(ui: &mut Ui, hwdec: &str) -> bool {
    let name = if hwdec == "no" { "software" } else { hwdec };
    let text = egui::WidgetText::from(RichText::new(format!("Decoder: {name}")).weak());
    let text = text.into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    let has_room = text.size().x <= ui.available_width();
    if has_room {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(text);
        });
    }
    has_room
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decoder_label_covers_nothing() {
        for (room, expected) in [(300.0, true), (40.0, false), (0.0, false)] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 100.0))),
                ..Default::default()
            };
            let mut output = egui::Context::default().run_ui(input, |ui| {
                ui.horizontal(|ui| {
                    let used = ui.available_width() - room - ui.spacing().item_spacing.x;
                    ui.allocate_space(vec2(used, 10.0));
                    let left = ui.cursor().left();
                    assert_eq!(decoder_label(ui, "nvdec"), expected, "{room}");
                    let right = ui.max_rect().right();
                    assert!(ui.min_rect().right() <= right.max(left), "{room}");
                });
            });
            // Nothing draws them, and egui insists that somebody does.
            output.textures_delta.clear();
        }
    }

    #[test]
    fn the_layout_follows_the_window() {
        for (width, height, is_touch, expected) in [
            // The smallest window of the desktop app.
            (800.0, 520.0, false, Shape::Wide),
            (739.0, 520.0, false, Shape::Low),
            (500.0, 460.0, false, Shape::Narrow),
            (400.0, 300.0, false, Shape::Low),
            // Phones, and half of the screen of one.
            (320.0, 480.0, true, Shape::Narrow),
            (393.0, 659.0, true, Shape::Narrow),
            (393.0, 330.0, true, Shape::Low),
            (667.0, 325.0, true, Shape::Low),
            (932.0, 380.0, true, Shape::Low),
            // Tablets.
            (820.0, 1106.0, true, Shape::Low),
            (1180.0, 746.0, true, Shape::Wide),
        ] {
            let layout = Layout::new(vec2(width, height), is_touch);
            assert_eq!(layout.shape, expected, "{width}x{height}, {is_touch}");
        }
    }

    #[test]
    fn two_fingers_change_the_crop() {
        let area = |w, h| Area {
            x: 0.0,
            y: 0.0,
            w,
            h,
        };
        // One pixel of the video is half a point on the screen.
        let view = View::fit(area(1000.0, 1000.0), area(500.0, 500.0));
        let cropper = Cropper::new(1000, 1000).zoomed(500.0, 500.0, 0.5);
        let crop = |x, y, w, h| Crop { x, y, w, h };
        assert_eq!(cropper.crop(), crop(250, 250, 500, 500));

        // They were around the middle of the crop, and move by 20 points to the right.
        let fingers = |zoom_delta| egui::MultiTouchInfo {
            start_time: 0.0,
            start_pos: pos2(250.0, 250.0),
            center_pos: pos2(270.0, 250.0),
            num_touches: 2,
            zoom_delta,
            zoom_delta_2d: Vec2::splat(zoom_delta),
            rotation_delta: 0.0,
            translation_delta: vec2(20.0, 0.0),
            force: 0.0,
        };
        let pinched = |mode, zoom| pinched(cropper, view, mode, fingers(zoom)).crop();
        // The box goes along with them.
        assert_eq!(pinched(ViewMode::Edit, 0.6), crop(390, 350, 300, 300));
        assert_eq!(pinched(ViewMode::Edit, 1.6), crop(140, 100, 800, 800));
        // Here the picture does, which is the other way round.
        assert_eq!(pinched(ViewMode::Result, 1.25), crop(268, 300, 400, 400));
        // Fingers at the same place have no distance.
        for zoom in [0.0, f32::NAN, f32::INFINITY] {
            assert_eq!(pinched(ViewMode::Edit, zoom), crop(290, 250, 500, 500));
        }
    }

    #[test]
    fn clock_shows_hours_only_when_needed() {
        assert_eq!(clock(0.0), "0:00.000");
        assert_eq!(clock(62.0045), "1:02.005");
        assert_eq!(clock(59.9999), "1:00.000");
        assert_eq!(clock(3723.5), "1:02:03.500");
    }
}
