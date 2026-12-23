//! Plays a clip with the browser's own decoders. The browser's version of
//! `player.rs`. The player itself is `web/src/player.ts`.

use std::sync::Arc;

use eframe::{
    egui::{self, Color32, ColorImage, LayerId, Rect, TextureFilter, TextureOptions, vec2},
    egui_glow,
    glow::{self, HasContext as _},
};

use super::{bridge::Engine, clip::ClipInfo, selection::Seek};

/// What the player last reported.
#[derive(Debug, Clone)]
pub struct Playback {
    /// Seconds from the start of the clip.
    pub position: f64,
    pub paused: bool,
    /// Browsers do not tell which decoder they use, so this is always empty.
    pub hwdec: String,
}

/// Sends requests to the player and knows what it last reported.
pub struct Controls;

impl Controls {
    pub fn playback(&self) -> Playback {
        Playback {
            position: Engine::position(),
            paused: Engine::is_paused(),
            hwdec: String::new(),
        }
    }

    /// Returns an error once, so that dismissing it is final.
    pub fn take_error(&self) -> Option<String> {
        Engine::take_error()
    }

    pub fn set_paused(&self, paused: bool) {
        Engine::set_paused(paused);
    }

    pub fn seek(&self, seconds: f64, precision: Seek) {
        Engine::seek(seconds, precision == Seek::Exact);
    }

    /// Loops between two times. `end` is exclusive.
    pub fn set_loop(&self, start: f64, end: f64) {
        Engine::set_loop(start, end);
    }

    /// Shows the next or previous frame and pauses. `repeat` is for a held key.
    pub fn step(&self, forward: bool, repeat: bool) {
        Engine::step(forward, repeat);
    }
}

/// The one player of the page.
pub struct Player {
    pub controls: Controls,
    context: egui::Context,
    texture: egui::TextureHandle,
}

impl Player {
    pub fn new(context: &eframe::CreationContext<'_>) -> Result<Self, String> {
        // As on the desktop, the preview can be much smaller than the video.
        let options = TextureOptions {
            mipmap_mode: Some(TextureFilter::Linear),
            ..TextureOptions::LINEAR
        };
        let black = ColorImage::filled([1, 1], Color32::BLACK);
        Ok(Self {
            controls: Controls,
            context: context.egui_ctx.clone(),
            texture: context.egui_ctx.load_texture("video", black, options),
        })
    }

    /// The texture that holds the current frame, top row first.
    pub fn texture_id(&mut self, _frame: &mut eframe::Frame) -> egui::TextureId {
        self.texture.id()
    }

    /// Replaces the clip and plays it.
    pub fn load(&mut self, clip: &ClipInfo) -> Result<(), String> {
        let most = self.context.input(|input| input.max_texture_side);
        if clip.stored_size.0.max(clip.stored_size.1) as usize > most {
            return Err(format!(
                "{} is too large for this graphics card, which shows at most {most} pixels.",
                super::file_name(&clip.path)
            ));
        }
        Engine::load(&clip.path.to_string_lossy());
        Ok(())
    }

    /// Draws a new frame into the texture if there is one. Returns whether it drew.
    pub fn render(&mut self) -> Result<bool, String> {
        if !Engine::has_screen() {
            self.hand_over_texture();
        }
        let drew = Engine::present();
        if Engine::is_busy() {
            self.context.request_repaint();
        }
        Ok(drew)
    }

    /// egui creates the texture when it paints. After that, JavaScript can take it.
    fn hand_over_texture(&self) {
        let texture = self.texture.id();
        let take = move |_: egui::PaintCallbackInfo, painter: &egui_glow::Painter| {
            let Some(texture) = painter.texture(texture) else {
                return;
            };
            // SAFETY: egui created the texture in this context, and it is not deleted
            // before `Player` is dropped.
            unsafe {
                painter.gl().bind_texture(glow::TEXTURE_2D, Some(texture));
            }
            Engine::attach_screen();
        };
        let painter = self.context.layer_painter(LayerId::background());
        painter.add(egui::PaintCallback {
            rect: Rect::from_min_size(egui::Pos2::ZERO, vec2(1.0, 1.0)),
            callback: Arc::new(egui_glow::CallbackFn::new(take)),
        });
        // Something may wait for it.
        self.context.request_repaint();
    }

    pub fn shut_down(&mut self) {}
}
