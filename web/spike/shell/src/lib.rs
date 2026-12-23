//! Throwaway shell for milestone W0: the app's crop box over a playing video, by
//! two routes. The crop maths is the desktop app's own `crop.rs`.
//!
//! Path A uploads each frame into an egui texture. Path B leaves a hole in egui's
//! canvas, and a worker draws the video on a canvas below it.

#[allow(dead_code)]
#[path = "../../../../src/crop.rs"]
mod crop;

use std::sync::Arc;

use eframe::{
    egui::{self, Color32, Pos2, Rect, Ui, pos2, vec2},
    glow::{self, HasContext as _},
};
use wasm_bindgen::prelude::*;

use crop::{Area, Aspect, Crop, Cropper, Handle, View};

const GRAB_DISTANCE: f32 = 10.0;
const ACCENT: Color32 = Color32::from_rgb(90, 170, 255);

#[wasm_bindgen]
extern "C" {
    /// The object in `playback.js`.
    #[wasm_bindgen(js_name = spikeEngine)]
    type Engine;

    /// Called first in every egui frame. Picks the video frame to show.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine, js_name = beginFrame)]
    fn begin_frame();
    /// Uploads the picked frame into the texture that is bound, if it is new.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn upload();
    /// Called when egui has drawn everything.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine, js_name = endFrame)]
    fn end_frame();
    /// Where path B draws: 8 numbers for each view, the place on the canvas in
    /// pixels and the part of the video from 0 to 1.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn views(rects: &[f32]);
    /// Changes whenever a clip starts to play.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn run() -> u32;
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn playing() -> bool;
    /// 0 while no clip is open.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine, js_name = videoWidth)]
    fn video_width() -> u32;
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine, js_name = videoHeight)]
    fn video_height() -> u32;
    /// Seconds.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn position() -> f64;
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn duration() -> f64;
    /// `A` or `B`.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn path() -> String;
    /// What the shell does by itself: 0 nothing, 1 drags the crop in the edit
    /// view, 2 zooms in the result view.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn autopilot() -> u32;
    /// The crop, for the automatic test.
    #[wasm_bindgen(static_method_of = Engine, js_class = spikeEngine)]
    fn report(x: u32, y: u32, w: u32, h: u32, preview: &[f32]);
}

#[wasm_bindgen]
pub async fn start(canvas: web_sys::HtmlCanvasElement) -> Result<(), JsValue> {
    let runner = eframe::WebRunner::new();
    runner
        .start(
            canvas,
            eframe::WebOptions::default(),
            Box::new(|context| Ok(Box::new(Shell::new(context)))),
        )
        .await?;
    // It lives as long as the page.
    std::mem::forget(runner);
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    Edit,
    Result,
}

struct Shell {
    texture: egui::TextureHandle,
    run: u32,
    size: (u32, u32),
    cropper: Cropper,
    drag: Option<Drag>,
    views: &'static [ViewMode],
    quality: u32,
    mute: bool,
}

struct Drag {
    start: Cropper,
    origin: Pos2,
    kind: DragKind,
}

#[derive(Clone, Copy)]
enum DragKind {
    Move,
    Resize(Handle),
    Pan,
}

impl Shell {
    fn new(context: &eframe::CreationContext<'_>) -> Self {
        context.egui_ctx.set_theme(egui::Theme::Dark);
        // Filters like the desktop app's texture. JS replaces the content and
        // rebuilds the mipmaps.
        let options = egui::TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..egui::TextureOptions::LINEAR
        };
        let black = egui::ColorImage::filled([1, 1], Color32::BLACK);
        Self {
            texture: context.egui_ctx.load_texture("video", black, options),
            run: 0,
            size: (0, 0),
            cropper: Cropper::new(16, 16),
            drag: None,
            views: &[ViewMode::Edit],
            quality: 21,
            mute: false,
        }
    }

    fn follow_autopilot(&mut self) {
        let (w, h) = (f64::from(self.size.0), f64::from(self.size.1));
        let phase = Engine::position() * std::f64::consts::TAU / 2.5;
        let half = Cropper::new(self.size.0, self.size.1).zoomed(w / 2.0, h / 2.0, 0.5);
        match Engine::autopilot() {
            1 => {
                self.views = &[ViewMode::Edit];
                self.cropper = half.moved(phase.cos() * w * 0.2, phase.sin() * h * 0.2);
            }
            2 => {
                self.views = &[ViewMode::Result];
                self.cropper = half
                    .zoomed(w / 2.0, h / 2.0, 1.0 + 0.4 * phase.sin())
                    .moved(phase.cos() * w * 0.1, 0.0);
            }
            _ => {}
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let both: &[_] = &[ViewMode::Edit, ViewMode::Result];
            for (views, label) in [
                (&both[..1], "Edit"),
                (&both[1..], "Result"),
                (both, "Side by side"),
            ] {
                ui.selectable_value(&mut self.views, views, label);
            }
            ui.separator();
            for aspect in Aspect::ALL {
                if ui
                    .selectable_label(self.cropper.aspect() == aspect, aspect.label())
                    .clicked()
                {
                    self.cropper = self.cropper.with_aspect(aspect);
                }
            }
            if ui.button("Reset").clicked() {
                self.cropper = self.cropper.reset();
            }
            let Crop { w, h, .. } = self.cropper.crop();
            ui.label(format!("{w}x{h}"));
            ui.separator();
            ui.weak(format!("Path {}. Esc goes back.", Engine::path()));
        });
    }

    /// About as many widgets as the real app has, so that egui has as much to do.
    fn export_panel(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        ui.heading("Export");
        egui::Grid::new("settings").num_columns(2).show(ui, |ui| {
            for (label, value) in [
                ("Format", "MP4"),
                ("Codec", "H.264"),
                ("Resolution", "Auto"),
                ("Frame rate", "Source (60)"),
            ] {
                ui.label(label);
                egui::ComboBox::from_id_salt(label)
                    .selected_text(value)
                    .show_ui(ui, |ui| ui.label("Only for show"));
                ui.end_row();
            }
            ui.label("Quality");
            ui.add(egui::Slider::new(&mut self.quality, 1..=51));
            ui.end_row();
            ui.label("Audio");
            ui.checkbox(&mut self.mute, "Mute");
            ui.end_row();
        });
        let _ = ui.button("Export…");
        ui.weak("This panel does nothing here.");
    }

    fn transport(&self, ui: &mut Ui) {
        let (position, duration) = (Engine::position(), Engine::duration().max(0.001));
        ui.monospace(format!("{position:.3} / {duration:.3}"));
        let (_, area) = ui.allocate_space(vec2(ui.available_width(), 24.0));
        let track = area.shrink2(vec2(10.0, 8.0));
        ui.painter()
            .rect_filled(track, 3.0, ACCENT.gamma_multiply(0.6));
        let x = track.left() + track.width() * (position / duration) as f32;
        ui.painter().line_segment(
            [pos2(x, area.top()), pos2(x, area.bottom())],
            (2.0, Color32::WHITE),
        );
    }

    fn preview(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, 0.0, Color32::from_gray(12));
        let (width, height) = (f64::from(self.size.0), f64::from(self.size.1));
        if width == 0.0 {
            return;
        }
        let is_path_a = Engine::path() == "A";
        if is_path_a {
            // Runs before the picture is drawn below, in the same frame.
            let id = self.texture.id();
            ui.painter().add(egui::PaintCallback {
                rect: area,
                callback: Arc::new(egui_glow::CallbackFn::new(move |_, painter| {
                    let texture = painter.texture(id);
                    // SAFETY: Only binds a texture that this painter owns, in its
                    // own context, which is current.
                    unsafe { painter.gl().bind_texture(glow::TEXTURE_2D, texture) };
                    Engine::upload();
                })),
            });
        }

        let (left, right) = area.split_left_right_at_fraction(1.0 / self.views.len() as f32);
        let panes = self.views.iter().zip([("left", left), ("right", right)]);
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
        let fit = |shown, pane: Rect| View::fit(shown, to_area(pane.shrink(14.0)));
        for (&mode, (id, pane)) in panes.clone() {
            let response = ui.interact(pane, egui::Id::unique(id), egui::Sense::drag());
            let view = fit(shown(self.cropper.crop(), mode), pane);
            self.edit_crop(ui, &response, view, mode);
        }
        if ui.ctx().dragged_id().is_none() {
            self.drag = None;
        }

        let crop = self.cropper.crop();
        let scale = ui.ctx().pixels_per_point();
        let mut rects = Vec::new();
        for (&mode, (_, pane)) in panes {
            let shown = shown(crop, mode);
            let view = fit(shown, pane);
            let uv = Rect::from_min_size(
                pos2((shown.x / width) as f32, (shown.y / height) as f32),
                vec2((shown.w / width) as f32, (shown.h / height) as f32),
            );
            let picture = to_rect(view.screen);
            if is_path_a {
                ui.painter()
                    .image(self.texture.id(), picture, uv, Color32::WHITE);
            } else {
                ui.painter().add(egui::Shape::Clear(picture));
            }
            for value in [
                picture.left(),
                picture.top(),
                picture.width(),
                picture.height(),
            ] {
                rects.push(value * scale);
            }
            rects.extend([uv.left(), uv.top(), uv.width(), uv.height()]);
            if mode == ViewMode::Edit {
                draw_crop_box(ui.painter(), picture, crop_on_screen(crop, view));
            }
        }
        Engine::views(&rects);
        Engine::report(crop.x, crop.y, crop.w, crop.h, &rects);
    }

    fn edit_crop(&mut self, ui: &Ui, response: &egui::Response, view: View, mode: ViewMode) {
        let box_on_screen = crop_on_screen(self.cropper.crop(), view);
        let kind_at = |pointer: Pos2| match mode {
            ViewMode::Result => Some(DragKind::Pan),
            ViewMode::Edit => handle_at(box_on_screen, pointer)
                .map(DragKind::Resize)
                .or_else(|| box_on_screen.contains(pointer).then_some(DragKind::Move)),
        };
        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            self.drag = kind_at(origin).map(|kind| Drag {
                start: self.cropper,
                origin,
                kind,
            });
        }
        if let (Some(drag), Some(pointer)) = (&self.drag, response.interact_pointer_pos()) {
            let moved = (pointer - drag.origin) / view.scale as f32;
            let (dx, dy) = (f64::from(moved.x), f64::from(moved.y));
            self.cropper = match drag.kind {
                DragKind::Move => drag.start.moved(dx, dy),
                DragKind::Resize(handle) => drag.start.resized(handle, dx, dy),
                DragKind::Pan => drag.start.moved(-dx, -dy),
            };
        }
        let Some(pointer) = response.hover_pos() else {
            return;
        };
        if self.drag.is_some() {
            return;
        }
        let wheel = ui.input(|input| {
            f64::from(input.smooth_scroll_delta().y / 400.0).exp() * f64::from(input.zoom_delta())
        });
        if wheel != 1.0 {
            let (x, y) = view.to_video(pointer.x.into(), pointer.y.into());
            let factor = match mode {
                ViewMode::Edit => wheel,
                ViewMode::Result => 1.0 / wheel,
            };
            self.cropper = self.cropper.zoomed(x, y, factor);
        }
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        Engine::begin_frame();
        let size = (Engine::video_width(), Engine::video_height());
        if Engine::run() != self.run && size.0 > 0 {
            self.run = Engine::run();
            self.size = size;
            self.cropper = Cropper::new(size.0, size.1);
            self.views = &[ViewMode::Edit];
        }
        self.follow_autopilot();

        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("transport").show(ui, |ui| self.transport(ui));
        egui::Panel::right("export")
            .resizable(false)
            .exact_size(250.0)
            .show(ui, |ui| self.export_panel(ui));
        egui::CentralPanel::no_frame().show(ui, |ui| self.preview(ui));

        // The last thing that is painted.
        let context = ui.ctx().clone();
        context
            .layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("end"),
            ))
            .add(egui::PaintCallback {
                rect: context.content_rect(),
                callback: Arc::new(egui_glow::CallbackFn::new(|_, _| Engine::end_frame())),
            });
        if Engine::playing() {
            // The worst case: egui repaints with every refresh of the screen.
            context.request_repaint();
        } else {
            // Often enough to notice the next clip. More would slow the export:
            // https://issues.chromium.org/issues/414491381
            context.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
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

fn handle_position(crop: Rect, handle: Handle) -> Pos2 {
    crop.center() + crop.size() / 2.0 * vec2(handle.x.into(), handle.y.into())
}

fn handle_at(crop: Rect, pointer: Pos2) -> Option<Handle> {
    let reach = GRAB_DISTANCE.min(crop.size().min_elem() / 4.0).max(4.0);
    Handle::ALL.into_iter().find(|&handle| {
        let offset = pointer - handle_position(crop, handle);
        offset.x.abs() <= reach && offset.y.abs() <= reach
    })
}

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
