//! The functions of `web/src/engine.ts` that Rust calls. Nothing else imports
//! anything from JavaScript.

use eframe::web_sys;
use wasm_bindgen::{JsCast as _, JsValue, prelude::wasm_bindgen};

#[wasm_bindgen]
extern "C" {
    /// The object that `web/src/main.ts` creates before it starts the app.
    #[wasm_bindgen(js_name = clipcropEngine)]
    pub type Engine;

    /// `wake` asks egui to draw again.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn start(wake: &JsValue);
    /// Covers the page with a message, for good.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn stop(text: &str);

    /// Whether the user points with a finger.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = isTouch)]
    pub fn is_touch() -> bool;

    /// Returns the path under which the file is known from now on.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = addFile)]
    pub fn add_file(file: &web_sys::File) -> String;
    /// Shows a file dialog. Returns a path, or nothing if it was closed.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = chooseFile)]
    pub async fn choose_file() -> JsValue;
    /// The paths of the files that were pasted or opened from Explorer since the last call.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = takeGiven)]
    pub fn take_given() -> Vec<String>;
    /// Returns the `Info` in `web/src/messages.ts` as JSON, or an error.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, catch)]
    pub async fn probe(path: &str) -> Result<JsValue, JsValue>;

    /// Whether `attach_screen` was called.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = hasScreen)]
    pub fn has_screen() -> bool;
    /// Draws pictures into the texture that is bound right now, from now on.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = attachScreen)]
    pub fn attach_screen();
    /// Plays a clip that was probed.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn load(path: &str);
    /// Draws the picture for this refresh of the screen. Returns whether it is new.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn present() -> bool;
    /// Whether the next refresh may need another picture.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = isBusy)]
    pub fn is_busy() -> bool;
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn position() -> f64;
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = isPaused)]
    pub fn is_paused() -> bool;
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = takeError)]
    pub fn take_error() -> Option<String>;
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = setPaused)]
    pub fn set_paused(paused: bool);
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn seek(seconds: f64, exact: bool);
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = setLoop)]
    pub fn set_loop(start: f64, end: f64);
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine)]
    pub fn step(forward: bool, repeat: bool);

    /// Returns the pairs of container and codec that work, as JSON.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = tryEncoders, catch)]
    pub async fn try_encoders() -> Result<JsValue, JsValue>;
    /// Runs one export. Takes an `Order` in `web/src/messages.ts` as JSON and returns the
    /// size of the file and a warning as JSON, or nothing if it was cancelled.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, catch)]
    pub async fn export(order: &str) -> Result<JsValue, JsValue>;
    /// Returns a `Progress` as JSON.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = exportProgress)]
    pub fn export_progress() -> String;
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, js_name = cancelExport)]
    pub fn cancel_export();
    /// Hands the last export to the browser as a download with this name.
    #[wasm_bindgen(static_method_of = Engine, js_class = clipcropEngine, catch)]
    pub fn download(name: &str) -> Result<(), JsValue>;
}

/// The text of a JavaScript error.
pub fn describe(error: &JsValue) -> String {
    let message = error.dyn_ref::<js_sys::Error>().map(js_sys::Error::message);
    message
        .map(String::from)
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}
