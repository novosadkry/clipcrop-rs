//! The page, file dialogs and downloads. The browser's version of `files.rs`.

use std::path::{Path, PathBuf};

use eframe::{
    egui,
    wasm_bindgen::{JsCast as _, JsValue},
    web_sys,
};

use super::{App, Mailbox, Message, export::Progress, probe, settings::Job};

/// The `id` of the canvas in `web/index.html`.
const CANVAS: &str = "clipcrop";
const NOT_YET: &str = "ClipCrop cannot do that in a browser yet.";

/// Starts the app in the page's canvas. It runs until the page is closed.
pub fn run() -> eframe::Result {
    wasm_bindgen_futures::spawn_local(async {
        let Some(document) = web_sys::window().and_then(|window| window.document()) else {
            return;
        };
        if let Err(error) = start(&document).await
            && let Some(body) = document.body()
        {
            // Without a canvas there is nowhere else to show it.
            let error = error.as_string().unwrap_or_else(|| format!("{error:?}"));
            body.set_text_content(Some(&format!("ClipCrop could not start: {error}")));
        }
    });
    Ok(())
}

async fn start(document: &web_sys::Document) -> Result<(), JsValue> {
    let canvas = document
        .get_element_by_id(CANVAS)
        .and_then(|element| element.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        .ok_or("The page has no canvas.")?;
    let runner = eframe::WebRunner::new();
    runner
        .start(
            canvas,
            eframe::WebOptions::default(),
            Box::new(|context| Ok(Box::new(App::new(context)?))),
        )
        .await?;
    // It lives as long as the page.
    std::mem::forget(runner);
    Ok(())
}

pub fn set_title(_context: &egui::Context, title: String) {
    if let Some(document) = web_sys::window().and_then(|window| window.document()) {
        document.set_title(&title);
    }
}

// Opening files

/// Asks for a video. `Message::Picked` has the answer.
pub fn choose_video(_folder: Option<&Path>, _frame: &eframe::Frame, mailbox: &Mailbox) {
    mailbox.send(Message::Picked(None));
    mailbox.send(Message::Pasted(Err(NOT_YET.to_owned())));
}

/// The files that were just dropped on the page.
pub fn dropped(context: &egui::Context) -> Vec<PathBuf> {
    context.input(|input| {
        let files = input.raw.dropped_files.iter();
        files.map(|file| file.path().to_path_buf()).collect()
    })
}

/// Reads what the app needs to know about a clip. `Message::Probed` has the
/// answer, with the same number.
pub fn start_probe(number: u64, path: PathBuf, mailbox: &Mailbox) {
    let mailbox = mailbox.clone();
    wasm_bindgen_futures::spawn_local(async move {
        mailbox.send(Message::Probed(number, probe::probe(&path).await));
    });
}

/// Nothing to do: the browser turns these keys into events of their own, which
/// eframe passes on.
pub fn clipboard_shortcuts(_context: &egui::Context, _mailbox: &Mailbox) {}

// Exporting

/// Chooses a name for the download. `Message::Target` has the answer.
pub fn choose_target(job: Job, _frame: &eframe::Frame, mailbox: &Mailbox) {
    let stem = job.clip.path.file_stem().unwrap_or_default().display();
    let name = format!("{stem} crop.{}", job.settings.container.extension());
    mailbox.send(Message::Target(Box::new(job), Some(name.into())));
}

/// An export that is running.
pub struct Running;

impl Running {
    pub fn progress(&self) -> Progress {
        Progress::default()
    }

    pub fn cancel(&self) {}

    /// Cancels the export. The page is closing.
    pub fn finish(self) {}
}

/// Exports to a file with this name. `Message::Exported` has the result.
pub fn start_export(_job: Job, _path: PathBuf, _mailbox: &Mailbox) -> Result<Running, String> {
    Err(NOT_YET.to_owned())
}
