# ClipCrop specification

ClipCrop is a Windows desktop app for cropping, zooming and trimming one video clip, with a live preview and fast NVIDIA export.

Facts marked **measured** were run on 2026-12-22 on an RTX 5070 Ti (driver 621.40) with FFmpeg n9.1-55. Facts marked **unverified** need checking by whoever implements them.

## 1. Scope

In v1:

- Open one video at a time. Opening another replaces it.
- Crop, zoom, aspect presets, trim.
- Live preview of the edited result.
- Export to MP4, MKV, MOV, WebM or GIF.
- NVIDIA acceleration, with a CPU fallback on any other PC.

Not in v1: timeline, batch queue, animated zoom, audio track picker, volume, lossless trim, rotate/flip, copying the result to the clipboard, a Linux release. Do not add these or build hooks for them.

Linux must compile and pass tests, because cloud agents run there. It is not shipped.

## 2. Behaviour

### Opening

- Drag and drop a file, a file dialog (Ctrl+O), or Ctrl+V after copying a file in Explorer.
- Several files dropped at once: open the first and say the rest were ignored.
- A file without a video stream shows an error and leaves the current clip open.
- egui turns Ctrl+V into a text paste and drops it when the clipboard holds only files. So eframe's `clipboard_shortcuts` is off: Ctrl+V arrives as a normal key and reads the clipboard's file list, and a focused text field gets the usual cut, copy and paste. A Paste button does the same as Ctrl+V.

### Crop and zoom

There is one crop rectangle for the whole clip. Zoom is the same rectangle, not a second transform.

- Coordinates are display pixels: after rotation metadata and pixel aspect ratio are applied.
- `x`, `y`, `w`, `h` are even integers and always inside the frame. Minimum size is 16x16.
- Aspect lock: Free, Source, 16:9, 9:16, 1:1, 4:5. Even rounding may move the ratio by up to 2 px.
- Reset returns to the full frame.

Two views edit the same rectangle:

| | Edit view | Result view |
|---|---|---|
| Shows | Full frame, outside of the crop dimmed | Only the crop, filling the preview |
| Drag | Moves the box; handles resize it | Pans |
| Wheel | Scales the box around the cursor | Zooms at the cursor |

Wheel zoom keeps the current aspect ratio. The preview updates on the next frame, also while playing. Result view shows exact framing; it does not simulate compression.

### Trim and playback

- Seek bar with in and out handles. `I` and `O` set them at the playhead, Space plays or pauses, the arrow keys step one frame.
- In is inclusive, out is exclusive. The selection is at least one frame long.
- Playback loops inside the selection.
- While the playhead is dragged, seek to keyframes. On release, seek exactly.

### Export settings

| Container | Video codecs | Audio |
|---|---|---|
| MP4 (default) | H.264 (default), HEVC, AV1 | AAC 192k |
| MKV | H.264, HEVC, AV1, VP9 | AAC 192k |
| MOV | H.264, HEVC, ProRes | AAC 192k; PCM with ProRes |
| WebM | AV1, VP9 | Opus 128k |
| GIF | GIF | none |

Only valid combinations are selectable.

- **Quality**: a slider passed directly as `-cq` or `-crf`. Starting defaults: H.264 21, HEVC 24, AV1 30, VP9 31. Hidden for ProRes and GIF.
- **Target size** in MB (1 MB = 1,000,000 bytes) replaces the quality slider. Only for H.264, HEVC and AV1.
- **Resolution**: Auto, or a height of 2160, 1440, 1080, 720 or 480 with the width following the crop's aspect ratio. Auto is the source size when the crop has the source's aspect ratio (a zoom), otherwise the crop size. GIF defaults to 480 px wide. For a zoom, the width follows the source's aspect ratio, because even rounding moves the crop's.
- **FPS**: Source, 60, 30, 24, 15. GIF defaults to 15 and never exceeds 50: it stores a frame's length in 1/100 s, and players slow down a frame that lasts only 1/100 s.
- **Audio**: the first audio track, with a mute switch.

While exporting, show progress, speed, whether the GPU or CPU path is in use, and a Cancel button. Afterwards, offer "Show in folder". Editing is locked during an export.

## 3. Architecture

One binary crate.

| File | Job |
|---|---|
| `main.rs` | eframe app, UI, input |
| `crop.rs` | Crop rectangle maths. Pure, no UI types |
| `player.rs` | libmpv handle, rendering, seek, loop |
| `probe.rs` | `ffprobe` JSON into a `ClipInfo` |
| `export.rs` | Builds FFmpeg arguments (pure) and runs the process |

Dependencies, with versions current on 2026-12-22: `eframe` 0.38.1 (feature `glow`, without `wgpu`), `libmpv2` 7.0.1, `rfd` 0.18.0, `arboard` 3.7.0 (clipboard file list), `serde`, `serde_json`. Use `eframe::glow` for OpenGL calls. Ask before adding others.

### Preview

- libmpv renders through its OpenGL render API into a framebuffer texture at the source's display size. egui draws that texture. Result view is the same texture with the crop as its UV rectangle, so an edit never touches the decoder.
- mpv options: `vo=libmpv`, `hwdec=nvdec,auto-copy`, `keep-open=yes`, `config=no`, `terminal=no`, `aid=1`. Loop with `ab-loop-a` and `ab-loop-b`.
- More options so that the preview shows what an export contains: `sid=no`, `osd-level=0`, `autoload-files=no`, `load-scripts=no`, `ytdl=no`, and `keepaspect=no` because the texture already has the right shape. `video-timing-offset=0` stops mpv from blocking the UI thread until a frame is due.
- `scale`, `cscale` and `dscale` are `bilinear`. mpv 0.37's default scalers draw black frames at random with Mesa's software renderer, in plain mpv too. The texture has the clip's size, so only chroma is scaled.
- `nvdec` matters here: mpv's header says direct Windows decoding needs ANGLE, but its CUDA/OpenGL interop only asks for desktop OpenGL 2.1 or newer. **Unverified** inside eframe; confirm that the `hwdec-current` property reads `nvdec`.
- mpv seeks past the keyframe it needs in MPEG transport and program streams and in FLV, like FFmpeg (trap 3 below). For these files set `hr-seek-demuxer-offset` to 11.
- mpv's update callback must only request a repaint. It must not call mpv.
- The thread that renders must not call mpv's client API either, or both can wait for each other (see "Threading" in mpv's `render.h`). One thread sends commands and another reads events.
- `RenderContext` borrows the `Mpv` handle. There is one player for the life of the process, so leaking the handle is fine.
- mpv changes OpenGL state. Render before egui paints, and rebind what egui expects.

### Export process

- Runs `ffmpeg` as a child process with `-nostdin -progress pipe:1 -nostats`, without a console window on Windows. Pass arguments as a list, never through a shell.
- Find `ffmpeg` and `ffprobe` next to the executable, then in the `CLIPCROP_FFMPEG_DIR` folder, then on `PATH`. The GPU path needs FFmpeg 8.0 or newer; skip it on older versions. The other paths need 5.1. Development builds have no version number, so compare libavutil's, which is 60 in FFmpeg 8.0.
- Write to `<name>.partial.<ext>` in the target folder and rename on success. Delete the partial file on cancel or failure, and when the app is closed during an export. If only the rename fails, for example because a player has the old file open, keep the finished file and say where it is.
- Refuse a target that is the source file (compare canonical paths), also when the partial file would be the source. Delete an old partial file before starting, because it could be a link to the source.
- On failure show the last lines of FFmpeg's stderr.

## 4. Export rules

### Choosing a path

| Path | Decode | Crop and scale | Encode |
|---|---|---|---|
| Full GPU | NVDEC | `crop,scale_cuda` | NVENC |
| Mixed | NVDEC | CPU filters | NVENC |
| CPU | software | CPU filters | libx264, libx265, libsvtav1 |

VP9, ProRes and GIF always use the CPU path, since NVENC has no such encoders.

Start on **Full GPU** unless one of these applies:

- The clip has rotation metadata, non-square pixels or interlacing, or needs HDR to SDR conversion: start on **Mixed**.
- The output is smaller than the NVENC minimum: start on **CPU**. Use these limits (**measured**, nearest passing size tried): H.264 146x50, HEVC 130x34, AV1 130x66.

If FFmpeg fails before producing any frame, try the next path. If it fails later, report the error. Do not probe for NVIDIA hardware up front; without it the first attempt fails at once and falls through.

### Traps that exit with code 0

All of them produce a wrong video with no error, so fallback cannot catch them.

1. **`scale_cuda` ignores the crop when the output size equals the source size**, which is every Auto zoom. Always pass `passthrough=0`. **Measured** similarity to the CPU result for a 4x zoom: 0.28 without it, 0.96 with it.
2. **Rotated clips on the full GPU path are cropped in unrotated coordinates** and keep their rotation tag. This is why they start on Mixed.

3. **In MPEG transport and program streams (`.ts`, `.m2ts`, `.mpg`) and in FLV, `-ss` may land after the keyframe it needs**, and everything up to the next one is missing. **Measured** with a keyframe every 2 s: exports started up to 2 s late. Seek 11 s further back, which is more than x264's default distance between keyframes, and cut with filters (see "Commands").

Also always pass `interp_algo=bicubic`. The default picks a poor scaler after a crop (0.88 against 0.96).

### Commands

`-ss` goes before `-i`, with `-t` as the duration. This is accurate to the frame when re-encoding (**measured**: 2 s at 60 fps gave 120 frames), if the times are right:

- The selection snaps to the clip's own frames. The first one is often not at 0, because the audio starts a little earlier.
- mpv shows the first frame that starts at most 5 ms before the time it seeks to. So pass `-ss` 5 ms early, or 0.4 frames if that is less, and the export starts with the frame in the preview.
- FFmpeg counts `-t` from the first frame it finds, not from `-ss`. So it is the end minus that frame's time, less 2 ms or 0.4 frames for rounded timestamps.
- Leave `-ss` out at the start of the clip. FLV loses its first frames when seeking to 0.

Full GPU:

```
ffmpeg -y -nostdin -progress pipe:1 -nostats
  -hwaccel cuda -hwaccel_output_format cuda -ss IN -t DURATION -i SRC
  -map 0:v:0 -map 0:a:0?
  -vf "crop=W:H:X:Y,scale_cuda=OW:OH:interp_algo=bicubic:passthrough=0:format=yuv420p,setsar=1"
  -fps_mode vfr
  -c:v h264_nvenc -preset p5 -rc vbr -cq 21 -b:v 0
  -c:a aac -b:a 192k -movflags +faststart OUT
```

- Mixed: drop `-hwaccel_output_format cuda` and use `crop=W:H:X:Y,scale=OW:OH:flags=bicubic,setsar=1`. FFmpeg then applies rotation before the crop.
- CPU: also drop `-hwaccel cuda` and use the software encoder with `-crf`.
- FPS: put `fps=N` between the crop and the scale. It works on GPU frames (**measured**).
- Non-square pixels: scale to square pixels before the crop, then `setsar=1`.
- `setsar=1` after the scaler: when even rounding changes the aspect ratio, scalers make the pixels slightly oblong.
- `-fps_mode vfr`: older versions repeat frames to fill gaps in an MP4.
- `-map 0:v:N`: cover art can come before the video.
- `format=yuv420p` is for H.264 and VP9. On the full GPU path leave it out for HEVC and AV1 so 10-bit stays 10-bit. On the other paths give them `format=yuv420p|yuv420p10le|p010le`, which also keeps 10-bit; without it an RGB source, such as a GIF, becomes HEVC that few players can open (**measured** with FFmpeg 6.1).
- CPU encoders: `libsvtav1 -preset 8`, `libvpx-vp9 -b:v 0 -row-mt 1 -cpu-used 3`, `prores_ks -profile:v 3 -vendor apl0` with `format=yuv422p10le` and `pcm_s16le` audio. The others use their defaults.
- Opus: add `-af aformat=channel_layouts=7.1|5.1|stereo|mono`. The encoder refuses other layouts, such as the `5.1(side)` of AC-3.
- HEVC in MP4 or MOV: add `-tag:v hvc1`.
- Mute: `-an` in place of the audio options.
- Files from trap 3: `-copyts -ss IN-11 -i SRC`, no `-t`, and `trim=start=S:end=E,setpts=PTS-(S)/TB` before the crop, with the same as `atrim` and `asetpts` for audio. S and E are IN and OUT, both 5 ms early, plus the timestamp the file starts at.

GIF:

```
-vf "crop=W:H:X:Y,fps=15,scale=OW:OH:flags=lanczos,setsar=1,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer" -an
```

### HDR

HEVC and AV1 keep HDR. **Measured** for HEVC: 10-bit, PQ and BT.2020 tags survive the full GPU path. Mastering metadata and AV1 are **unverified**.

Other codecs convert to SDR on the Mixed or CPU path. After the crop and scale (ProRes ends with its own format):

```
zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p
```

### Target size

```
video_bps = target_bytes * 8 * 0.97 / duration - audio_bps
```

- Audio is 128k here. Pass `-b:v V -maxrate V -bufsize V`, and `-multipass fullres` with NVENC. libsvtav1 gets only `-b:v V`, because it refuses a `maxrate` that equals the bitrate.
- Keep `maxrate` equal to the bitrate. **Measured** for a 2,000,000 byte target: 1,907,831 bytes, but 2,113,871 with `maxrate` at 1.5x.
- If the file is still too big, retry once with the bitrate scaled by `target / actual * 0.97`. If that also misses, keep the file and tell the user.
- Below 100 kbps for video, block the export and suggest a shorter trim.

### Speed

**Measured**, 4K60 source, 1080p crop, times real time:

| Path | H.264 | HEVC | AV1 |
|---|---|---|---|
| Full GPU, FFmpeg 9.1 | 8.2 | 7.5 | 7.8 |
| Mixed, FFmpeg from 2023 | 4.8 | | |
| libx264 medium, FFmpeg from 2023 | 3.4 | | |

Quality was not matched between rows. The first GPU export took 12 s instead of 2.4 s, probably one-time setup, so do not treat a slow start as a hang.

Target: at least 5x for H.264 on the full GPU path on this PC.

## 5. Release

- License: GPL-3.0-or-later, so GPL builds of FFmpeg and mpv can be bundled.
- A Windows x64 zip with `clipcrop.exe`, `ffmpeg.exe`, `ffprobe.exe`, `libmpv-2.dll`, the licenses, and links to the matching FFmpeg and mpv sources. `scripts/package-windows.ps1` builds it.
- The C runtime is linked statically, because a fresh Windows has no `vcruntime140.dll`.
- `libmpv-2.dll` needs `vulkan-1.dll`, which graphics drivers install. Without one the app does not start, but it could not draw without a graphics driver either. **Unverified** on graphics cards too old for Vulkan.
- FFmpeg: BtbN `win64-gpl-9.1` build. libmpv: `mpv-dev-x86_64` from `zhongfly/mpv-winbuild` or `shinchiro/mpv-winbuild-cmake`.
- Pin versions and SHA-256 sums in one fetch script. BtbN's `latest` files are replaced regularly, so pin a dated build that will stay available.
- `libmpv2-sys` links a library named `mpv`, so MSVC needs `mpv.lib`. The import library in the mpv-dev archive has the same short format as MSVC's own, so the fetch script only renames it.
- The fetch script takes libmpv from SourceForge, where shinchiro's builds stay for more than a year. BtbN keeps the last build of each month for two years and other builds for 14 days.

## 6. Milestones

Finish and commit each before starting the next.

### M1: Playback (riskiest)

- Project, license, fetch script, building on Linux and Windows.
- Window that opens a video by all three methods and plays it with sound through libmpv.
- **Done when:** the checks pass on both systems, a Linux test loads a generated clip under a virtual display and reads back a non-black frame, and on the owner's PC a 4K60 clip plays smoothly with `hwdec-current` = `nvdec`.
- If libmpv cannot render inside eframe, stop and report. Do not write a custom player.

### M2: Editing

- Crop, zoom, aspect presets, both views, trim, looping.
- **Done when:** unit tests cover clamping, even rounding, aspect locks, zoom at the cursor, and conversion between screen and video coordinates.

### M3: Export

- Every format, the three paths, progress, cancel, target size.
- **Done when:**
  - Argument tests cover each container and codec pair, path choice, and both traps above.
  - CPU exports of generated clips have the right size, duration and codec, and match a reference crop.
  - Cancel leaves no partial file, and the source file cannot be overwritten.
  - The GPU tests pass on the owner's PC.

### M4: Release

- A script builds the zip.
- **Done when:** the zip runs on a Windows PC without FFmpeg or mpv installed.

## 7. GPU tests

Marked `#[ignore]` and run on the owner's PC with `cargo test -- --ignored`. They generate their own clips and compare each full GPU export with the same export on the CPU using FFmpeg's `ssim` filter. Require at least 0.95 (**measured** correct results: 0.96 to 0.999; wrong ones: 0.28 to 0.75).

- 1:1 crop
- 2x and 4x zoom with the output at source size (trap 1)
- 9:16 crop, scaled up and down
- Rotated clip (trap 2)
- HEVC HDR clip keeps its 10-bit format and colour tags
- Output below the NVENC minimum falls back to the CPU
- Target size is not exceeded
- Trims and frame rates, in an MP4 and in a transport stream (trap 3)
