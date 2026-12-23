# ClipCrop: instructions for agents

ClipCrop is a Rust desktop app for cropping, zooming and trimming a video clip, with a libmpv preview and FFmpeg/NVENC export.

Read [SPEC.md](SPEC.md) before writing code. It defines behaviour, architecture, exact FFmpeg commands and milestones. If code and spec disagree, ask or fix the spec in the same commit.

## Status

- M1: implemented. The owner still has to confirm playback on their PC.
- M2: done.
- M3: implemented. The owner still has to run the GPU tests and check the export speed.
- M4: implemented. The owner still has to try the zip on a PC without FFmpeg and mpv.

Update this section when a milestone is done.

## Commands

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                  # no GPU needed
cargo test -- --ignored     # NVIDIA tests, owner's PC only
```

The first three must pass before every commit.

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

The browser speed test is in `web/spike`. To run it, install FFmpeg and `wasm-bindgen-cli` 0.2.130, then:

```
rustup target add wasm32-unknown-unknown
cd web/spike
npm ci
node build.mjs
node test.mjs
```

To check that Windows code compiles from Linux: `rustup target add x86_64-pc-windows-msvc`, then `cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings`.

## What the cloud cannot verify

Cloud machines probably have no NVIDIA GPU and run Linux. You cannot confirm there:

- NVENC, NVDEC or `scale_cuda` output
- Export speed
- Playback, drag and drop, or Ctrl+V on Windows

Never report these as working. In your summary, list what the owner must check on their PC and give the exact command or steps. M1 and M3 are not done until the owner confirms them.

## Rules

- Build only what SPEC.md lists. Its "Not in v1" items are off limits.
- Do not add dependencies beyond the spec's list without asking.
- Keep `crop.rs` and the FFmpeg argument builder pure, so they can be tested without a window, GPU or process.
- Pass FFmpeg arguments as a list. Never build a shell command from a file path.
- Never write to the source video. Export to a partial file, then rename.
- Do not block the UI thread: probing and exporting run on their own threads.
- No `unwrap()` on anything that depends on a user's file, FFmpeg, mpv or the disk. Show the error in the UI.
- `unsafe` only for OpenGL and mpv calls, each with a comment saying why it is sound.
- Generate test clips with FFmpeg's `testsrc2`. Do not commit videos or binaries.

## Easy to get wrong

- `scale_cuda` silently ignores the crop unless `passthrough=0` is set. See "Traps" in SPEC.md.
- Rotated clips must not use the full GPU path. FFmpeg reports success and crops the wrong area.
- `-ss` loses frames in `.ts`, `.m2ts`, `.mpg` and `.flv`, without an error. See trap 3 in SPEC.md.
- Crop coordinates are display pixels, not stored pixels, and must be even.
- eframe must use the `glow` renderer. libmpv's render API cannot draw into wgpu.
- mpv's update callback may only request a repaint.
