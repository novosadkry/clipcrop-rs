# ClipCrop: instructions for agents

ClipCrop is a Rust desktop app for cropping, zooming and trimming a video clip, with a libmpv preview and FFmpeg/NVENC export. A web version with the same interface is in `web`, see section 8 of the spec.

Read [SPEC.md](SPEC.md) before writing code. It defines behaviour, architecture, exact FFmpeg commands and milestones. If code and spec disagree, ask or fix the spec in the same commit.

## Status

- M1: implemented. The owner still has to confirm playback on their PC.
- M2: done.
- M3: implemented. The GPU tests pass on the owner's PC (commit 88d683a). The owner still has to check the export speed.
- M4: implemented. The owner still has to try the zip on a PC without FFmpeg and mpv.
- W0: skipped by the owner. The speed in browsers was never measured on a real PC.
- W1: implemented. The GPU tests and the window test pass on the owner's PC (commit 88d683a). The owner still has to check playback. That was not done before the split, so if it fails, compare with commit d06c9fd.
- W2: implemented. The owner still has to check smooth playback with sound, and opening by dialog, drop and Ctrl+V, in Chrome or Edge on their PC. Also one interlaced and one HDR clip.
- W3: implemented. The owner still has to run `npm run test:owner` on their PC, compare size and look of an export with the desktop app, and try an export above 4 GB.
- W4: implemented. The owner still has to run `npm run test:owner` again, and look at a GIF of a real clip in a browser, a chat program and the Windows photo app.
- W5: implemented. The tests pass in the nightly build of Firefox 164 in the cloud. The owner still has to check playback with sound, pasting a file and an export in Firefox on their PC. Safari is untested.
- W6: implemented. The owner still has to install the app from Chrome or Edge, open a clip from Explorer with it, and start it without a network.
- W7: implemented. The touch tests pass in Chromium's emulation. The owner still has to try it on an Android phone and an iPhone: open a clip, sound after the first tap (on the iPhone also with the ringer switched off), drag the handles, zoom with two fingers, and export a clip for longer than the screen stays on.

Update this section when a milestone is done.

## Commands

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                  # no GPU needed
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo test -- --ignored     # NVIDIA tests, owner's PC only
```

The first four must pass before every commit. The fourth checks the web version and needs `rustup target add wasm32-unknown-unknown`.

Linux needs libmpv headers, FFmpeg, Mesa software OpenGL and a virtual display. On Ubuntu, start with:

```
sudo apt-get install -y libmpv-dev ffmpeg xvfb libgl1-mesa-dri libxkbcommon-x11-0
```

Run tests that open a window with `xvfb-run -a cargo test`. Correct this list if it is incomplete.

Windows needs FFmpeg and libmpv in `vendor`. `cargo run` and `cargo test` find them there through `scripts\with-vendor.cmd`:

```
powershell -ExecutionPolicy Bypass -File scripts\fetch-windows.ps1
```

`cargo test --test window -- --ignored` runs the window test on Windows. It needs a graphics driver.

`scripts\package-windows.ps1` builds the release zip in `target\package`.

`checks.yml` runs the checks above and the tests of the web version on GitHub, for pull requests and on `master`. A push to another branch without a pull request is not tested there, so run the checks yourself. Nothing is published from `master`.

`release.yml` runs for a tag such as `v0.1.0`, which must match the version in `Cargo.toml`. It runs the same checks, and then publishes the Windows zip as a GitHub release and `web/dist` on https://novosadkry.github.io/clipcrop-rs/. Both become public. Never push a tag without asking the owner.

The web version is in `web`. It needs Node.js, FFmpeg, `rustup target add wasm32-unknown-unknown` and `cargo install wasm-bindgen-cli --version 0.2.130 --locked`:

```
cd web
npm ci
npm run dev          # quick build, then a server that shows changes at once
npm run build        # what gets published, in web/dist
npm test             # needs web/dist
```

The tests play clips in real time in Chromium, which draws without a graphics card. Next to a heavy build they fail. `npx playwright install chromium` gets the browser, unless the cloud has one.

On Windows, `npm run test:owner` runs the export tests in the installed Chrome and Edge, with the graphics card. It needs `npm run build` before it, and FFmpeg from `vendor`:

```
cd web
..\scripts\with-vendor.cmd npm run test:owner
```

`npm run test:firefox` runs all tests in Firefox. It needs version 164 and a sound device. Until 164 is released, that is Firefox Nightly:

```
$env:FIREFOX = "C:\Program Files\Firefox Nightly\firefox.exe"
..\scripts\with-vendor.cmd npm run test:firefox
```

To check that Windows code compiles from Linux: `rustup target add x86_64-pc-windows-msvc`, then `cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings`.

## What the cloud cannot verify

Cloud machines probably have no NVIDIA GPU and run Linux. You cannot confirm there:

- NVENC, NVDEC or `scale_cuda` output
- Export speed
- Playback, drag and drop, or Ctrl+V on Windows
- The web version's speed, sound, hardware codecs or installation in a real browser
- Anything on a real phone or tablet, or in Safari

Never report these as working. In your summary, list what the owner must check on their PC and give the exact command or steps. M1, M3 and W1 to W7 are not done until the owner confirms them.

## Rules

- Build only what SPEC.md lists. Its "Not in v1" items are off limits.
- Do not add dependencies beyond the spec's list without asking.
- Keep `crop.rs` and the FFmpeg argument builder pure, so they can be tested without a window, GPU or process.
- Pass FFmpeg arguments as a list. Never build a shell command from a file path.
- Never write to the source video. Export to a partial file, then rename.
- Do not block the UI thread: probing and exporting run on their own threads.
- `main.rs`, `crop.rs`, `selection.rs`, `settings.rs` and `clip.rs` also run in the browser. What differs goes into `files`, `player`, `probe` or `export`, which exist twice: in `src` and in `src/web`. Both have every function that `main.rs` calls without a `cfg`.
- No `unwrap()` on anything that depends on a user's file, FFmpeg, mpv or the disk. Show the error in the UI.
- `unsafe` only for OpenGL and mpv calls, each with a comment saying why it is sound.
- Generate test clips with FFmpeg's `testsrc2`. Do not commit videos or binaries.

## Easy to get wrong

- `scale_cuda` silently ignores the crop unless `passthrough=0` is set. See "Traps" in SPEC.md.
- Rotated clips must not use the full GPU path. FFmpeg reports success and crops the wrong area.
- `-ss` loses frames in `.ts`, `.m2ts`, `.mpg` and `.flv`, without an error. See trap 3 in SPEC.md.
- Every `ffmpeg` or `ffprobe` command that reads the user's file needs `INPUT_OPTIONS`. Without them a prepared `clip.mp4` can open other files and network addresses. See "Prepared files" in SPEC.md. If a clip is refused because of its codec, add the decoder to `DECODERS`, do not remove the option.
- Crop coordinates are display pixels, not stored pixels, and must be even.
- eframe must use the `glow` renderer. libmpv's render API cannot draw into wgpu.
- mpv's update callback may only request a repaint.
- A finger reaches egui twice, as a pointer and as a touch, and `pointerup` comes before `touchend`. Run `touch.spec.ts` after every change to `engine.ts`, the seek bar or the crop box.
- In the browser never call `showSaveFilePicker`: it empties the file that the user picks, which can be the source.
- In the browser never give a canvas to `VideoEncoder`. Its colours, and with some widths its size, depend on the PC. `render.ts` makes I420.
- `std::thread::spawn` and `Instant::now` compile for the browser and panic there.
