//! The page, file dialogs and downloads. The browser's version of `files.rs`.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

use eframe::{
    egui::{self, Event, TouchId, TouchPhase},
    web_sys,
};
use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};

use super::{
    App, Mailbox, Message,
    bridge::{self, Engine},
    export::{self, Progress},
    probe,
    settings::Job,
};

/// The `id` of the canvas in `web/index.html`.
const CANVAS: &str = "clipcrop";
/// The bytes of a clip's name that go into the name of an export. Files have 255.
const MAX_STEM: usize = 230;
const NO_FILES: &str = "The clipboard holds no files. Copy a video file first.";

/// Starts the app in the page's canvas. It runs until the page is closed.
pub fn run() -> eframe::Result {
    // After a panic nothing works any more, but the last picture stays.
    std::panic::set_hook(Box::new(|info| {
        Engine::stop(&format!(
            "ClipCrop stopped working. Reload the page to go on.\n\n{info}"
        ));
    }));
    wasm_bindgen_futures::spawn_local(async {
        if let Err(error) = start().await {
            // Without a canvas there is nowhere else to show it.
            let error = bridge::describe(&error);
            Engine::stop(&format!("ClipCrop could not start: {error}"));
        }
    });
    Ok(())
}

async fn start() -> Result<(), JsValue> {
    let canvas = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(CANVAS))
        .and_then(|element| element.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        .ok_or("The page has no canvas.")?;
    let runner = eframe::WebRunner::new();
    runner
        .start(
            canvas,
            eframe::WebOptions::default(),
            Box::new(|context| {
                let egui = context.egui_ctx.clone();
                let wake = Closure::<dyn Fn()>::new(move || egui.request_repaint());
                Engine::start(&wake.into_js_value());
                let egui = context.egui_ctx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    export::try_encoders().await;
                    egui.request_repaint();
                });
                Ok(Box::new(App::new(context)?))
            }),
        )
        .await?;
    // It lives as long as the page.
    std::mem::forget(runner);
    Ok(())
}

/// Keeps other fingers than the first one from acting as the mouse. eframe reports a press
/// and a release for each of them, but at the place of the first one, which would click
/// there.
#[derive(Default)]
pub struct Fingers {
    down: Vec<TouchId>,
    /// The one that went down when there was no other, until it is lifted.
    first: Option<TouchId>,
}

impl Fingers {
    pub fn filter(&mut self, events: &mut Vec<Event>) {
        let mut at = 0;
        while at < events.len() {
            let Event::Touch { phase, .. } = events[at] else {
                at += 1;
                continue;
            };
            // One event of the page can be about several fingers. eframe reports the mouse
            // first and then each of them.
            let ids: Vec<_> = events[at..]
                .iter()
                .map_while(|event| match event {
                    Event::Touch {
                        id, phase: same, ..
                    } if *same == phase => Some(*id),
                    _ => None,
                })
                .collect();
            let mut next = at + ids.len();
            let mouse = match (phase, &events[..at]) {
                (TouchPhase::Start, [.., Event::PointerButton { pressed: true, .. }]) => 1,
                (
                    TouchPhase::End,
                    [
                        ..,
                        Event::PointerButton { pressed: false, .. },
                        Event::PointerGone,
                    ],
                ) => 2,
                _ => 0,
            };
            let is_first = match phase {
                TouchPhase::Start => {
                    let is_first = self.down.is_empty();
                    if is_first {
                        self.first = ids.first().copied();
                    }
                    self.down.extend(ids);
                    is_first
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    let is_first = self.first.is_some_and(|first| ids.contains(&first));
                    if is_first {
                        self.first = None;
                    }
                    self.down.retain(|id| !ids.contains(id));
                    is_first
                }
                TouchPhase::Move => true,
            };
            if !is_first {
                let mut drop = at - mouse..at;
                if phase == TouchPhase::End && self.first.is_none() {
                    // After the first one is lifted, eframe moves the mouse with another. The
                    // mouse must go when that one is lifted too, or a hover text stays.
                    drop.end = drop.start + mouse.min(1);
                }
                next -= drop.len();
                events.drain(drop);
            }
            at = next;
        }
    }
}

/// Whether the user points with a finger, as on phones and tablets.
pub fn is_touch() -> bool {
    Engine::is_touch()
}

pub fn set_title(_context: &egui::Context, title: String) {
    if let Some(document) = web_sys::window().and_then(|window| window.document()) {
        document.set_title(&title);
    }
}

// Opening files

/// Asks for a video. `Message::Picked` has the answer.
pub fn choose_video(_folder: Option<&Path>, _frame: &eframe::Frame, mailbox: &Mailbox) {
    let mailbox = mailbox.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let path = Engine::choose_file().await.as_string();
        mailbox.send(Message::Picked(path.map(PathBuf::from)));
    });
}

/// The files that were just dropped on the page.
pub fn dropped(context: &egui::Context) -> Vec<PathBuf> {
    let files = context.input(|input| input.raw.dropped_files.clone());
    files
        .iter()
        .filter_map(|file| file.web_file())
        .map(|file| Engine::add_file(file).into())
        .collect()
}

/// Reads what the app needs to know about a clip. `Message::Probed` has the
/// answer, with the same number.
pub fn start_probe(number: u64, path: PathBuf, mailbox: &Mailbox) {
    let mailbox = mailbox.clone();
    wasm_bindgen_futures::spawn_local(async move {
        mailbox.send(Message::Probed(number, probe::probe(&path).await));
    });
}

/// Opens files that were pasted or come from Explorer. The browser hands them out with
/// events of its own, and other keys such as Ctrl+C reach egui through eframe.
pub fn clipboard_shortcuts(context: &egui::Context, mailbox: &Mailbox) {
    let given = Engine::take_given();
    if !given.is_empty() {
        let paths = given.into_iter().map(PathBuf::from).collect();
        mailbox.send(Message::Pasted(Ok(paths)));
        return;
    }
    let is_text = |event: &egui::Event| matches!(event, egui::Event::Paste(_));
    if !context.text_edit_focused() && context.input(|input| input.events.iter().any(is_text)) {
        mailbox.send(Message::Pasted(Err(NO_FILES.to_owned())));
    }
}

// Exporting

/// Chooses a name for the download. `Message::Target` has the answer.
pub fn choose_target(job: Job, _frame: &eframe::Frame, mailbox: &Mailbox) {
    let stem = job.clip.path.file_stem().unwrap_or_default();
    let stem = stem.to_string_lossy();
    // Browsers drop a download with a longer name, without a word.
    let stem = &stem[..stem.floor_char_boundary(MAX_STEM)];
    let name = format!("{stem} crop.{}", job.settings.container.extension());
    mailbox.send(Message::Target(Box::new(job), Some(name.into())));
}

/// An export that is running.
pub struct Running {
    second_try: Rc<Cell<bool>>,
}

impl Running {
    pub fn progress(&self) -> Progress {
        Progress {
            second_try: self.second_try.get(),
            ..serde_json::from_str(&Engine::export_progress()).unwrap_or_default()
        }
    }

    pub fn cancel(&self) {
        Engine::cancel_export();
    }

    /// Cancels the export. The page is closing.
    pub fn finish(self) {
        self.cancel();
    }
}

/// Exports to a file with this name. `Message::Exported` has the result.
pub fn start_export(job: Job, path: PathBuf, mailbox: &Mailbox) -> Result<Running, String> {
    let mailbox = mailbox.clone();
    let second_try = Rc::new(Cell::new(false));
    let running = Running {
        second_try: second_try.clone(),
    };
    wasm_bindgen_futures::spawn_local(async move {
        mailbox.send(Message::Exported(
            export::run(&job, &path, &second_try).await,
        ));
    });
    Ok(running)
}

/// Hands the last export to the browser as a download with this name.
pub fn download(name: &Path) -> Result<(), String> {
    Engine::download(&name.to_string_lossy()).map_err(|error| bridge::describe(&error))
}
