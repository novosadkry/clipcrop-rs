//! Windows, dialogs, the clipboard and the threads that probe and export. The
//! browser has its own version of this file, `web/files.rs`.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, ViewportCommand};

use super::{
    App, Mailbox, Message,
    export::{self, Control, Progress},
    file_name, probe,
    settings::Job,
};

const PASTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::V);
const COPY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::C);
const CUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::X);

const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "webm", "avi", "m4v", "ts", "m2ts", "mts", "mpg", "mpeg", "wmv", "flv",
    "ogv", "3gp", "gif",
];

/// Shows the window until the user closes it.
pub fn run() -> eframe::Result {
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

pub fn native_options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 520.0]),
        // libmpv's render API cannot draw into wgpu.
        renderer: eframe::Renderer::Glow,
        // Otherwise egui swallows Ctrl+V when the clipboard holds files and no
        // text. `clipboard_shortcuts` handles these keys.
        clipboard_shortcuts: false,
        ..Default::default()
    }
}

/// Runs `work` on its own thread and sends what it returns.
fn spawn(mailbox: &Mailbox, work: impl FnOnce() -> Message + Send + 'static) -> JoinHandle<()> {
    let mailbox = mailbox.clone();
    thread::spawn(move || mailbox.send(work()))
}

/// Keeps other fingers than the first one from acting as the mouse. Here `winit` and egui
/// do that.
#[derive(Default)]
pub struct Fingers;

impl Fingers {
    pub fn filter(&mut self, _events: &mut Vec<egui::Event>) {}
}

/// Whether the user points with a finger. The window is made for a mouse.
pub fn is_touch() -> bool {
    false
}

pub fn set_title(context: &egui::Context, title: String) {
    context.send_viewport_cmd(ViewportCommand::Title(title));
}

// Opening files

/// Asks for a video. `Message::Picked` has the answer.
pub fn choose_video(folder: Option<&Path>, frame: &eframe::Frame, mailbox: &Mailbox) {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Open a video")
        .add_filter("Videos", VIDEO_EXTENSIONS)
        .add_filter("All files", &["*"])
        .set_parent(frame);
    if let Some(folder) = folder {
        dialog = dialog.set_directory(folder);
    }
    spawn(mailbox, move || Message::Picked(dialog.pick_file()));
}

/// Reads the clipboard's file list. `Message::Pasted` has the answer.
pub fn paste(mailbox: &Mailbox) {
    spawn(mailbox, || {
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

/// The files that were just dropped on the window.
pub fn dropped(context: &egui::Context) -> Vec<PathBuf> {
    context.input(|input| {
        let files = input.raw.dropped_files.iter();
        files.map(|file| file.path().to_path_buf()).collect()
    })
}

/// Reads what the app needs to know about a clip. `Message::Probed` has the
/// answer, with the same number.
pub fn start_probe(number: u64, path: PathBuf, mailbox: &Mailbox) {
    spawn(mailbox, move || {
        Message::Probed(number, probe::probe(&path))
    });
}

/// Cut, copy and paste, which eframe leaves to the app. See `native_options`.
pub fn clipboard_shortcuts(context: &egui::Context, mailbox: &Mailbox) {
    let pressed =
        |shortcut: &KeyboardShortcut| context.input_mut(|input| input.consume_shortcut(shortcut));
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
    } else if pressed(&PASTE) {
        paste(mailbox);
    }
}

// Exporting

/// Asks where to save an export. `Message::Target` has the answer.
pub fn choose_target(job: Job, frame: &eframe::Frame, mailbox: &Mailbox) {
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
    spawn(mailbox, move || {
        Message::Target(Box::new(job), dialog.save_file())
    });
}

/// An export that is running.
pub struct Running {
    control: Arc<Control>,
    worker: JoinHandle<()>,
}

impl Running {
    pub fn progress(&self) -> Progress {
        self.control.progress()
    }

    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Cancels the export and waits until it has deleted the partial file.
    pub fn finish(self) {
        self.control.cancel();
        let _ = self.worker.join();
    }
}

/// Exports to the path that the user chose. `Message::Exported` has the result.
pub fn start_export(job: Job, path: PathBuf, mailbox: &Mailbox) -> Result<Running, String> {
    let target = with_extension(path, job.settings.container.extension())?;
    let context = mailbox.context.clone();
    let control = Arc::new(Control::new(move || context.request_repaint()));
    let worker = spawn(mailbox, {
        let control = control.clone();
        move || Message::Exported(export::run(&job, &target, &control))
    });
    Ok(Running { control, worker })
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
pub fn show_in_folder(path: &Path) -> std::io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::super::testing;
    use super::*;

    #[test]
    fn every_offered_kind_of_file_opens() {
        let dir = testing::scratch_dir("extensions");
        for extension in VIDEO_EXTENSIONS {
            // 3GP has no sound at the rate of the tone.
            let clip = testing::Clip::new(352, 288).silent().seconds(0.5);
            let clip = clip.output(&["-r", "25"]);
            let path = clip.create(&dir, &format!("clip.{extension}"));
            let clip = super::super::probe::probe(&path).unwrap();
            assert_eq!((clip.width, clip.height), (352, 288), "{extension}");
        }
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
