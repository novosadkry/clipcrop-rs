# ClipCrop specification

ClipCrop is a Windows desktop app for cropping, zooming and trimming one video clip, with a live preview and fast NVIDIA export. A smaller web version for everyday clips is described in section 8. Everything before that section is about the desktop app.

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

The web version is a companion. The desktop app stays the full version.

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
- A handle moves only its own side. Even rounding must not move the opposite one, so a locked shape may stop 2 px before the edge of the frame.
- If the file itself says that a part of the stored picture must not be shown (container crop), that part does not exist for the user: the frame is what is left.

Two views edit the same rectangle. They are shown one at a time or side by side, with the Edit view on the left:

| | Edit view | Result view |
|---|---|---|
| Shows | Full frame, outside of the crop dimmed | Only the crop, filling the preview |
| Drag | Moves the box; handles resize it | Pans |
| Wheel | Scales the box around the cursor | Zooms at the cursor |

Wheel zoom keeps the current aspect ratio. The preview updates on the next frame, also while playing. Result view shows exact framing; it does not simulate compression.

### Trim and playback

- Seek bar with in and out handles. `I` and `O` set them at the playhead, Space plays or pauses, the arrow keys step one frame.
- In is inclusive, out is exclusive. The selection is at least one frame long.
- `I` after the out point moves the out point to the end of the clip, and `O` before the in point moves the in point to its start. Dragged handles stop at each other instead.
- Playback loops inside the selection. Steps may leave it.
- While the playhead is dragged, seek to keyframes. On release, seek exactly, and play on only if the playhead is inside the selection.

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
- Transparent parts of a clip become black, in the preview and in every format except GIF.

While exporting, show progress, speed, whether the GPU or CPU path is in use, and a Cancel button. Afterwards, offer "Show in folder". Editing is locked during an export. A video that is still opening when an export starts is not opened.

## 3. Architecture

One binary crate for both the desktop and the browser.

| File | Job |
|---|---|
| `main.rs` | eframe app, UI, input. Shared |
| `crop.rs` | Crop rectangle maths. Pure, no UI types. Shared |
| `selection.rs` | The selected part of the clip. Pure, shared |
| `settings.rs` | Export settings, sizes and bitrates. Pure, shared |
| `clip.rs` | `ClipInfo`. Shared |
| `player.rs` | libmpv handle, rendering, seek, loop |
| `probe.rs` | `ffprobe` JSON into a `ClipInfo` |
| `export.rs` | Builds FFmpeg arguments (pure) and runs the process |
| `files.rs` | Window, dialogs, clipboard, threads |

The last four are for the desktop. The browser has its own in `src/web`, with the same names and with every function that `main.rs` calls in both. `main.rs` picks one set by the target. Shared code never waits: `files` starts a probe or an export, and a `Message` brings the result.

Dependencies, with versions current on 2026-12-22:

- Shared: `eframe` 0.38.1 (feature `glow`, without `wgpu`), `serde`, `serde_json`. Use `eframe::glow` for OpenGL calls.
- Desktop only: `libmpv2` 7.0.1, `rfd` 0.18.0, `arboard` 3.7.0 (clipboard file list), and eframe's `system_fonts`, so that file names in other scripts such as Chinese, Japanese and Arabic are readable in messages.
- Browser only: see section 8.

Ask before adding others.

### Preview

- libmpv renders through its OpenGL render API into a framebuffer texture at the source's display size. egui draws that texture. Result view is the same texture with the crop as its UV rectangle, so an edit never touches the decoder.
- mpv options: `vo=libmpv`, `hwdec=nvdec,auto-copy`, `keep-open=yes`, `config=no`, `terminal=no`. Loop with `ab-loop-a` and `ab-loop-b`.
- More options so that the preview shows what an export contains: `sid=no`, `osd-level=0`, `autoload-files=no`, `load-scripts=no`, `ytdl=no`, `ordered-chapters=no`, and `keepaspect=no` because the texture already has the right shape. `video-timing-offset=0` stops mpv from blocking the UI thread until a frame is due.
- `access-references=no`: see "Prepared files" below.
- Options for one file, as `loadfile` arguments: `vid` and `aid=1`, because mpv would prefer tracks that the file marks as default, and `video-crop` for a container crop, which mpv applies by itself only in Matroska. For VP8 and VP9 with transparency also `vd=libvpx` or `vd=libvpx-vp9`, because FFmpeg's own decoders drop it, and `hwdec=no`, because mpv ignores `vd` when it decodes on the GPU. mpv 0.38 added an index argument to `loadfile`, so try that form first and then the old one.
- `audio-fallback-to-null=yes`: without a sound device mpv turns the audio track off. From then on it ignores `vid` and `aid` for the next file if that has other tracks.
- Black behind transparent pictures is `background=color`, or `alpha=blend` before mpv 0.38.
- `scale`, `cscale` and `dscale` are `bilinear`. mpv 0.37's default scalers draw black frames at random with Mesa's software renderer, in plain mpv too. The texture has the clip's size, so only chroma is scaled.
- `nvdec` matters here: mpv's header says direct Windows decoding needs ANGLE, but its CUDA/OpenGL interop only asks for desktop OpenGL 2.1 or newer. **Unverified** inside eframe; confirm that the `hwdec-current` property reads `nvdec`.
- mpv seeks past the keyframe it needs in MPEG transport and program streams and in FLV, like FFmpeg (trap 3 below). For these files set `hr-seek-demuxer-offset` to 11.
- `ab-loop-b` is 5 ms before the out point, or 0.4 frames if that is less. A frame after that is the one at the out point with its time rounded, and an export leaves it out too. But it is never before the second frame: with nothing but a frame at 0 in the loop, mpv takes the clip for a still picture and seeks wrongly until the file is opened again. ffprobe reads the time of the second frame, because the first one may stay for long.
- mpv plays to do a `frame-step`, so `ab-loop-b` must be off for it. Setting `pause` to true drops the steps that are still queued. Do that before a step out of playback too: mpv refuses steps while a clip loads, and would play on.
- Wait with a step until the last seek or step back is done. Before that mpv drops it, and after a dropped `frame-step` it plays on. A seek during a `frame-step` has the same effect, so set `pause` first.
- Two steps need an exact seek instead. For mpv 0.38 and newer the clip is over at `ab-loop-b`, also after that is off, until the next seek. So the first step forward from inside the loop seeks to 6 ms after the frame, which shows the next one. At the end of a clip with sound mpv's time is that of the sound, so `frame-back-step` finds the last frame again. Seek to the frame before it instead.
- ffprobe reads the times of the first two and the last two frames. The average frame rate does not give them when pictures last longer or shorter, and Matroska does not say where a stream ends. `-read_intervals 99999%` reads from the last keyframe on, which takes 20 to 50 ms. Leave out packets with the flag `D`: they are not shown.
- With sound, mpv's time is about 0.2 s too early after an exact seek to a picture that stays past the end of the loop or clip. Use the target of the seek then, but only if it is more than 6 ms later: the picture may start a little before it.
- `demuxer-mkv-probe-start-time=no`: otherwise mpv counts a Matroska file from its first cluster, and FFmpeg does not. The preview would be a frame or more off from the export. With the option mpv uses the times in the file, so add the start time that ffprobe reports to every time sent to mpv, and subtract it from every time mpv reports.
- An exact seek shows the first frame that starts at most 5 ms before its target, an export starts at most 0.4 frames before the in point. Above 80 fps these differ, so seek 5 ms minus 0.4 frames later.
- If mpv is paused just as a loop starts again, it does not finish the jump and drops a step. Seek to the same place then, and step after that.
- `playback-restart` also comes after loading a clip. It ends a seek only if a `seek` event came before it.
- These events do not say which seek they belong to. So send the next seek only after the `seek` event of the last one. Otherwise the end of the first seek is taken for that of the second: the playhead jumps back, and a step after that is lost.
- mpv's update callback must only request a repaint. It must not call mpv.
- The thread that renders must not call mpv's client API either, or both can wait for each other (see "Threading" in mpv's `render.h`). One thread sends commands and another reads events.
- libmpv2 7.0.1 frees the update callback before mpv stops calling it. Replace it with one that does nothing before dropping the `RenderContext`.
- `RenderContext` borrows the `Mpv` handle. There is one player for the life of the process, so leaking the handle is fine.
- mpv changes OpenGL state. Render before egui paints, and rebind what egui expects.

### Prepared files

FFmpeg and mpv go by the content of a file, not by its name. A `clip.mp4` can be a list of other files (DASH, HLS, `concat`, mpv's EDL), and both programs would open what it names as soon as the clip is opened: a private file, a server that then knows the user's address, or on Windows a network path such as `\\server\share`, which may give away the hash of the user's password. **Measured** with FFmpeg 9.1 and mpv 0.42: a DASH and an EDL list opened other local files, and mpv called a web server.

- Every `ffmpeg` and `ffprobe` that reads the user's file gets `INPUT_OPTIONS` from `probe.rs` before `-i`. They hold two lists. FFmpeg checks them before it lets a format or a decoder at the file.
- `FORMATS`, for `-format_whitelist`. Never add `dash`, `hls`, `concat`, `imf`, `image2` or `sdp`.
- `DECODERS`, for `-codec_whitelist`: what cameras, phones, screen recorders, editors and the web use. FFmpeg 9.1 has about 550 decoders, many for old games, and an error in any of them can let a prepared file run code. libmpv decodes inside ClipCrop's own process, so there it matters most. ffprobe refuses a clip if any of its tracks needs a decoder that is not on the list, also a subtitle track, and the message names the codec. To allow one, add its name from `ffmpeg -decoders`. **Measured** with FFmpeg 9.1 and mpv 0.42: files with 70 usual codecs open.
- mpv gets `access-references=no`. It also turns off playlists, archives and CUE files, which ClipCrop does not need.
- mpv gets both lists too, through `demuxer-lavf-o`, `vd-lavc-o` and `ad-lavc-o`. ffprobe has refused a bad file before that, but mpv finds out the format in its own way, with its own copy of FFmpeg. `access-references=no` alone did not stop a `concat` list.
- The lists do not help against errors in the decoders that everybody needs, such as H.264. Only newer versions of FFmpeg and libmpv do. Look for them in `scripts/fetch-windows.ps1` before every release.

### Export process

- Runs `ffmpeg` as a child process with `-nostdin -progress pipe:1 -nostats`, without a console window on Windows. Pass arguments as a list, never through a shell.
- Find `ffmpeg` and `ffprobe` next to the executable, then in the `CLIPCROP_FFMPEG_DIR` folder, then on `PATH`. The GPU path needs FFmpeg 8.0 or newer; skip it on older versions. The other paths need 5.1. Development builds have no version number, so compare libavutil's, which is 60 in FFmpeg 8.0.
- Write to `<name>.partial.<ext>` in the target folder and rename on success. Delete the partial file on cancel or failure, and when the app is closed during an export. If only the rename fails, for example because a player has the old file open, keep the finished file and say where it is.
- Refuse a target that is the source file (compare canonical paths, and on Windows ignore upper and lower case), also when the partial file would be the source. Delete an old partial file before starting, because it could be a link to the source.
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

- The clip has rotation metadata, non-square pixels, interlacing, a container crop, RGB colours or transparency, or needs HDR to SDR conversion: start on **Mixed**.
- The output is smaller than the NVENC minimum: start on **CPU**. Use these limits (**measured**, nearest passing size tried): H.264 146x50, HEVC 130x34, AV1 130x66.

If FFmpeg fails before producing any frame, try the next path. If it fails later, report the error. Do not probe for NVIDIA hardware up front; without it the first attempt fails at once and falls through.

### Traps that exit with code 0

All of them produce a wrong video with no error, so fallback cannot catch them.

1. **`scale_cuda` ignores the crop when the output size equals the source size**, which is every Auto zoom. Always pass `passthrough=0`. **Measured** similarity to the CPU result for a 4x zoom: 0.28 without it, 0.96 with it.
2. **Rotated clips on the full GPU path are cropped in unrotated coordinates** and keep their rotation tag. This is why they start on Mixed.

3. **In MPEG transport and program streams (`.ts`, `.m2ts`, `.mpg`) and in FLV, `-ss` may land after the keyframe it needs**, and everything up to the next one is missing. **Measured** with a keyframe every 2 s: exports started up to 2 s late. Seek 11 s further back, which is more than x264's default distance between keyframes, and cut with filters (see "Commands").
4. **In AVI, FFmpeg gets every time wrong by the same amount when the video has B-frames**, and seeks to the wrong frame. **Measured**: exports were 1 to 2 frames off. For these files decode from the start of the clip and count from the first frame.

Also always pass `interp_algo=bicubic`. The default picks a poor scaler after a crop (0.88 against 0.96).

### Commands

`-ss` goes before `-i`, and `trim=end=LENGTH` and `atrim=end=LENGTH` end the export. Do not use `-t`: it counts from the first frame after `-ss`, which can come much later in a clip with pauses. FFmpeg stops reading just as early with the filters. This is accurate to the frame if the times are right:

- The selection snaps to the clip's own frames. The first one is often not at 0, because the audio starts a little earlier.
- mpv shows the first frame that starts at most 5 ms before the time it seeks to. So move both ends of the selection 5 ms back, or 0.4 frames if that is less, and the export has the frames of the preview.
- Leave `-ss` out at the start of the clip. FLV loses its first frames when seeking to 0.
- FFmpeg 6.1 starts the clock of a Matroska file at its first timestamp when that is negative; later versions start it at 0. Add the difference.

Full GPU:

```
ffmpeg -y -nostdin -v error -progress pipe:1 -nostats
  -format_whitelist FORMATS -codec_whitelist DECODERS
  -hwaccel cuda -hwaccel_output_format cuda -ss IN -i SRC
  -map 0:v:0 -map 0:a:0? -map_chapters -1 -map_metadata -1
  -vf "trim=end=LENGTH,EVEN,crop=W:H:X:Y,scale_cuda=OW:OH:interp_algo=bicubic:passthrough=0:format=yuv420p,setsar=1"
  -fps_mode vfr -enc_time_base TICK
  -bsf:v "setts=pts=PTS:dts=LAST_DTS:duration=DURATION_TO_END"
  -c:v h264_nvenc -preset p5 -rc vbr -cq 21 -b:v 0
  -af atrim=end=LENGTH -c:a aac -aac_coder fast -b:a 192k -movflags +faststart OUT
```

- Mixed: drop `-hwaccel_output_format cuda` and use `crop=W:H:X:Y,scale=OW:OH:flags=bicubic,setsar=1`. FFmpeg then applies rotation before the crop.
- CPU: also drop `-hwaccel cuda` and use the software encoder with `-crf`.
- FPS: put `fps=N,trim=end=LENGTH` between the crop and the scale. `fps` works on GPU frames (**measured**). It repeats the last frame for as long as that lasted in the source, hence the second `trim`. Its end is never before the end of the first new frame, or a single selected frame would be lost.
- `-enc_time_base`: FFmpeg rounds times to the length of an average frame and drops frames that fall together. **Measured**: 234 of 390 frames left from a screen recording. Use a tick of `1 / (fps * max(2, floor(400 / fps)))` seconds instead. That is 2.5 to 3.75 ms, or half a frame above 200 fps, which is short enough for a variable frame rate.
- `EVEN`, only with the source's own frame rate and not for a GIF: `settb=AVTB,setpts=(round(STARTPTS*TB/TICK)+round((PTS-STARTPTS)*TB/TICK))*TICK/TB`. Matroska and FLV round times to 1 ms. Counted from the first frame they are up to 1 ms off, so the tick has to be longer than 2 ms, and all frames of a clip with a constant frame rate land on the right one. `-enc_time_base` alone counts from 0. **Measured**: a 30 fps clip then had steps of 32, 33 and 35 ms.
- `setts`: the last frame ends with the selection, also if it lasted longer in the source. In MKV and WebM `LAST_DTS` is `DTS` and `DURATION_TO_END` is `min(DURATION\,LENGTH/TB-PTS)`, called `OWN` below. Without `pts=PTS` the filter would replace the display times.
- `setts` for MP4 and MOV: these add up durations in the order of the file, where the last packet may be a B-frame that is shown earlier. **Measured**: 0.5 s left of 1.5 s. So the last packet gets the time that is left: `LATE` is `max(DTS\,PTS-STARTPTS+STARTDTS)`, `LAST_DTS` is `if(eq(NEXT_PTS\,NOPTS)\,LATE\,DTS)`, and `DURATION_TO_END` is `0*st(0\,max(ld(0)\,min(PTS+DURATION\,LENGTH/TB)))+if(eq(NEXT_PTS\,NOPTS)\,max(OWN\,ld(0)-STARTPTS+STARTDTS-LATE)\,OWN)`. `LATE` matters when there is a pause near the start or the end of the selection. **Measured** without it: 4.4 s instead of 5.8 s, and a file header that says 7.0 s instead of 5.05 s, which a browser follows.
- `-map_chapters -1`: chapters of the source would not fit the selection.
- `-map_metadata -1`: the tags of a phone's video can say where it was filmed and with what. Nobody expects them in a clip that is cropped to be shared. The web version leaves them out too.
- Non-square pixels: scale to square pixels before the crop, then `setsar=1`.
- `setsar=1` after the scaler: when even rounding changes the aspect ratio, scalers make the pixels slightly oblong.
- `-fps_mode vfr`: older versions repeat frames to fill gaps in an MP4.
- `-map 0:v:N`: cover art can come before the video.
- `format=yuv420p` is for H.264 and VP9. On the full GPU path leave it out for HEVC and AV1 so 10-bit stays 10-bit. On the other paths give them `format=yuv420p|yuv420p10le|p010le`, which also keeps 10-bit; without it an RGB source, such as a GIF, becomes HEVC that few players can open (**measured** with FFmpeg 6.1).
- CPU encoders: `libsvtav1 -preset 8`, `libvpx-vp9 -b:v 0 -row-mt 1 -cpu-used 3`, `prores_ks -profile:v 3 -vendor apl0` with `format=yuv422p10le` and `pcm_s16le` audio. The others use their defaults.
- Opus: add `aformat=channel_layouts=7.1|5.1|stereo|mono` after `atrim`. The encoder refuses other layouts, such as the `5.1(side)` of AC-3.
- `-aac_coder fast`: the default coder of FFmpeg 9.1 never finishes some mono sounds with silent gaps. **Measured** at 192k with 48 kHz and at 128k with 32 kHz. `twoloop` can hang too.
- AAC takes `mono`, `stereo`, `2.1`, `3.0`, `4.0`, `quad`, `5.1`, `5.1(side)` and `7.1(wide)` as they are. For anything else add the same `aformat` as for Opus. The encoder refuses a single left channel, for example. For `downmix`, which is stereo with surround sound mixed in, name only `stereo` in that filter, or FFmpeg makes it mono.
- VP8 and VP9 with transparency (`alpha_mode` is 1 in the stream's tags): `-c:v libvpx` or `-c:v libvpx-vp9` before `-i` and no `-hwaccel`, because the other decoders drop it.
- HEVC in MP4 or MOV: add `-tag:v hvc1`.
- Mute: `-an` in place of the audio options.
- Files from trap 3: `-copyts -ss IN-11 -i SRC` and `trim=start=S:end=E,setpts=PTS-(S)/TB` in place of the first `trim`, with the same as `atrim` and `asetpts` for audio. S and E are the ends of the selection plus the timestamp the file starts at.
- Files from trap 4: no `-ss`, and `setpts=PTS-STARTPTS` before those filters.

GIF:

```
-vf "trim=end=LENGTH,crop=W:H:X:Y,fps=15,trim=end=LENGTH,scale=OW:OH:flags=lanczos,setsar=1,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer" -an
```

With the source's own frame rate, `settb=1/100,select='isnan(prev_selected_pts)+gte(pts-prev_selected_pts,2)'` takes the place of `fps`: a clip with a low average rate can still have frames that follow too fast for a GIF. It compares times in hundredths of a second, because the file rounds to these. In `setts`, `DURATION_TO_END` is `max(0.02/TB\,OWN)`, so that the last frame is not too short either.

### Colours

Players guess the colour matrix of a file that does not name one from its size: BT.709 from 1280 px wide or 577 px high, otherwise BT.601. FFmpeg always takes BT.601 when it converts such a file to RGB.

- A clip without a matrix gets `setparams=colorspace=` with the guess for the **stored** size of the source, before container crop, pixel aspect and rotation, if it becomes a GIF, has transparency, or if the guess for the export's size is another one. **Measured**: a green of 30, 174, 62 became 42, 196, 65 in a GIF without it.
- A YUV clip that names the matrix `gbr` counts as one without, and always gets the guess. Players ignore that name, and AV1 and VP9 encoders refuse it.
- RGB sources: add `:out_color_matrix=bt709:out_range=tv` to `scale` and `setparams=colorspace=bt709` after it.
- Transparency: `format=gbrap|gbrap10le|gbrap12le,premultiply=inplace=1` before the scale puts the picture on black.

### HDR

HEVC and AV1 keep HDR. **Measured** for HEVC: 10-bit, PQ and BT.2020 tags survive the full GPU path. Mastering metadata and AV1 are **unverified**.

Other codecs convert to SDR on the Mixed or CPU path. `zscale` refuses a clip that does not name its primaries or matrix, so fill in BT.2020 with `setparams` before the crop. For a clip stored as RGB fill in only the primaries. After the crop and scale (ProRes ends with its own format):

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
- Never ask for more than 100 Mbit/s. A large target for a short clip gives bitrates that encoders refuse.

### Speed

**Measured**, 4K60 source, 1080p crop, times real time:

| Path | H.264 | HEVC | AV1 |
|---|---|---|---|
| Full GPU, FFmpeg 9.1 | 8.2 | 7.5 | 7.8 |
| Mixed, FFmpeg from 2023 | 4.8 | | |
| libx264 medium, FFmpeg from 2023 | 3.4 | | |

Quality was not matched between rows. The first GPU export took 12 s instead of 2.4 s, probably one-time setup, so do not treat a slow start as a hang.

Target: at least 5x for H.264 on the full GPU path on this PC.

### Known limits

- In a clip with a variable frame rate, a dragged handle snaps to the average frame rate. While the out handle is dragged, the preview can be one frame off. The export has the frames that `I`, `O` and the seek bar show. The selection cannot be shorter than an average frame.
- If only the first picture is selected, or a part of it, the preview also shows the second one. With sound it plays on past the out point until then, and the playhead stays at the start meanwhile.
- On a picture that stays for long, the right arrow key takes as long as the picture does, because mpv plays up to the next one.
- Matroska does not say how long a frame lasts. If a pause crosses the out point, the video track ends with the last new frame, and players hold it until the audio ends.
- AV1 from the CPU does not say how long a frame lasts either. If a pause crosses the out point, the video ends an average frame after the last new one, in MP4 too.
- Matroska files that play parts of other files (ordered chapters) are shown as the plain file.

## 5. Release

- License: GPL-3.0-or-later, so GPL builds of FFmpeg and mpv can be bundled.
- A Windows x64 zip with `clipcrop.exe`, `ffmpeg.exe`, `ffprobe.exe`, `libmpv-2.dll`, the licenses, and links to the matching FFmpeg and mpv sources. `scripts/package-windows.ps1` builds it.
- `checks.yml` checks formatting and lints, runs the tests on Linux and Windows and those of the web version, builds the zip and starts the program from it. It runs for pull requests and on `master`, and publishes nothing.
- To release, push a tag `v` plus the version in `Cargo.toml`. `release.yml` runs the same checks, then attaches the zip to a GitHub release and publishes the web version, so both always have the same version. The zip is always called `ClipCrop-windows-x64.zip` there, because the README links to `releases/latest/download`.
- Cargo does not check what comes out of a cache. So the job that builds the zip has none for Cargo, and the one of the web version is not used again after a change in `package-lock.json`.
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
  - Argument tests cover each container and codec pair, path choice, and the traps above.
  - CPU exports of generated clips have the right size, duration and codec, and match a reference crop.
  - Cancel leaves no partial file, and the source file cannot be overwritten.
  - The GPU tests pass on the owner's PC.

### M4: Release

- A script builds the zip, and a version tag releases it.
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

## 8. Web version

The same interface, compiled to WebAssembly, for clips that do not need the desktop app. No install and no upload: a video never leaves the device. GitHub Pages hosts it. For other servers there is a `Dockerfile`, which builds the site and serves it with Caddy.

### What it does

Same layout, shortcuts, crop box, both views, trim and loop as on the desktop. Phones, tablets and small windows get another layout, see below.

| | Chrome, Edge | Firefox 164+ | Safari (untested) |
|---|---|---|---|
| Open by dialog, drop, Ctrl+V | yes | yes | expected |
| Edit, play, export | yes | yes, slower; HDR is too pale | expected |
| HEVC clips | with a suitable GPU | not on Windows | expected |
| Quality slider | constant quality | mapped to a bitrate | mapped to a bitrate |
| Install as an app, "Open with" in Explorer | yes | no | no |

Exports: MP4, WebM, MKV and GIF. A codec is offered only after a real test encode.

Left to the desktop app, and the web app says so:

- Input: AVI, FLV, MPG, WMV, GIF and OGV files; MPEG-2 and ProRes video. With AC-3 or DTS sound the clip opens, but a notice says that preview and export are silent.
- Output: MOV and ProRes, HDR and 10-bit. It is always 8-bit SDR.
- "Show in folder", the names of decoder and GPU or CPU path, and the Paste button. Ctrl+V works.

### Phones, tablets and small windows

No real phone or tablet has run it yet, so everything here about their browsers is **unverified**. It comes from their release notes and source code of December 2026.

| | Expected |
|---|---|
| Android: Chrome 113+, Samsung Internet 23+ | everything, HEVC and the speed depend on the device |
| Android: Firefox | nothing, it has no WebCodecs |
| iPhone, iPad: every browser, from iOS 26 on | everything, but AV1 clips only on devices with a decoder for them, and no export in a private tab |
| iPhone, iPad: iOS 17 and 18 | preview and export are silent |

`Layout` in `main.rs` chooses the arrangement from the size of the window in points. The desktop app always uses the first one.

| | When | What is different |
|---|---|---|
| Wide | from 740x450, with a finger from 1000x500 | nothing |
| Narrow, a phone held upright | less than 640 wide, and at least 450 high or higher than wide | crop buttons, playback buttons and seek bar are below one another at the bottom. The export panel takes their place and pauses playback |
| Low, a phone on its side | everything else | crop buttons are in the toolbar, playback buttons and seek bar in one row. The export panel is on the right |

- Outside of the wide layout, the button "Export" opens and closes the export panel. During an export it is always open. Where the panel is short, also in the wide layout with a finger, the button to export or to cancel stays in sight below the part that can be scrolled, and the settings make room for the progress.
- "Side by side" is called "Both" there. The views are below one another if that makes the picture larger.
- The crop buttons are one row that can be scrolled. The times of the in and out points, the length of the clip and that of the selection are left out. The export panel shows the length of the export.

With a finger (`pointer: coarse`, so not on a PC with a touchscreen and a mouse):

- Controls are at least 40 points high, handles can be missed by 22, and nothing that is dragged sits in the outer 28 points at the left and the right, where phones have gestures of their own.
- Buttons for one frame back and forward stand for the arrow keys. The start screen has a large button in place of the text about dropping files.
- Two fingers zoom and move at the same time: the box in the Edit view, the picture in the Result view. Both have to begin in the preview, because a thumb that holds the phone rests there too. The second one ends the drag of the first. Taps of a second finger do nothing while the first one is down.
- Nothing needs the keyboard, which would cover the panel: the quality and the size of the file only have sliders, the latter from 1 to 2000 MB. A finger that moves up or down on them scrolls the panel.

What phones need from the page:

- eframe takes the first finger for a mouse. `engine.ts` keeps the pointer events of other fingers from it, or a drag would jump there, and `files::Fingers` drops the clicks that eframe makes of their touches. If the system takes a finger away (`touchcancel`), `engine.ts` turns that into the end of a touch that has moved away, or the drag would go on with the next one.
- Safari opens the file dialog only in the `touchend` after egui's click, so `chooseFile` waits for it. The field for it is in the page, because Safari can forget one that is not.
- The first tap turns on the sound, in Safari perhaps after each opened clip again. `navigator.audioSession` keeps the ringer switch of an iPhone from muting it.
- The screen stays on during an export (`navigator.wakeLock`), and a line asks to keep the page open. Phones stop a page that is hidden, and may close it without a question. When it goes on, waiting begins to count again: `patience.ts` counts only seconds in which the page runs.
- Encoders of some Android phones cut the picture to a multiple of 16 without an error. The test encode compares the size and refuses such an encoder.

### Saving

An export goes to the browser's private storage and then arrives as a normal download. The stored copy is deleted when the next export starts or the app starts again, and mostly already when the tab is closed. A Web Lock per file keeps a second tab from deleting a running export.

- Until then "Download again" repeats the download. A page does not learn what became of one: Chrome asks before the second download without a click in between, and never again if the user says no. So the app says "Finished" and not "Saved".
- No file name in the private storage is used twice, and a file stays for at least 10 s after its download began. Chrome copies the file, and shows a copy that was cut off as complete.
- All Pages sites of one owner share private storage, caches and locks. So every name starts with ClipCrop's own prefix, and the app deletes nothing without it. But another site of the same owner can read an export for as long as it is stored, and change what is stored for offline use. The first is why closing the tab deletes the export. That is not certain: it fails if the whole browser is closed, or within 10 s after the download began, and in Firefox it failed in up to half of the tests, because the page ends too early. Only a domain of its own prevents both.
- A large export needs its space twice, once in the private storage and once as the download. Firefox limits that storage to about 10 GB, and a private window has little or none. Browsers do not tell how much room there is, and Chrome's `estimate()` makes a number up. So the worker makes the file twice as large as it will be, for a moment, and the app warns if that fails: at the start if there is a target size, otherwise after 5 % and each time that doubles.
- The browser asks before it closes the page during an export. The page's title shows the progress, which also keeps browsers on a PC from unloading the page in the background.

Never use `showSaveFilePicker`, the browser's "Save as". It empties an existing file the moment it is picked, so choosing the source clip by mistake would destroy it.

### Architecture

- `src/web/*.rs` are thin calls into TypeScript in `web/src`, which uses Mediabunny and WebCodecs. `src/web/bridge.rs` has the only `wasm-bindgen` imports. A `File` stays in JavaScript behind a virtual path. Dropped ones come from egui (`DroppedFile::web_file`), so JavaScript has no drop listener.
- The video is an egui texture with mipmaps. A paint callback before the picture binds it, and JavaScript uploads the `VideoFrame` on the same WebGL context, rebuilds the mipmaps and resets every `pixelStorei` setting. So the crop box cannot drift from the picture.
- If that drops frames: a worker draws on a plain canvas under egui's canvas, and egui clears a hole with `Shape::Clear`. Not `egui::EmbeddedView`, which would take the crop drags and the wheel away from egui.
- One frame rule for preview and export, as in `cut()` in `export.rs`: from in - t up to before out - t, where t is 5 ms, or 0.4 frames if that is less. Mediabunny's `getSample` rounds the other way.
- The first video track that is not cover art, and the first audio track in the order of the file. Mediabunny's `getPrimary...` calls choose differently.
- A worker exports: decode, crop and scale in a WebGL2 shader, encode, mux. Not Mediabunny's `Conversion`, which scales on a 2D canvas. Nothing there depends on `requestAnimationFrame`, so a covered window cannot stall it.
- No threads in WebAssembly, because GitHub Pages cannot send the headers they need.
- Repaint only while something moves. **Measured** in the cloud's Chromium, without a graphics card: repainting all the time slowed an export from 1.66x to 0.36x real time.
- Mediabunny picks H.264 level 4.0 for 1080p at any frame rate, so name the full codec string. Its `quality` option, and `quantizer` next to `bitrate`, fall back to a bitrate without saying so. `quantizer` alone fails instead. Firefox accepts a constant quality but ignores it.
- MKV rounds times to 1 ms, so take the frame rate from the average distance of frames.

### Playback

The rules are those of the desktop player in section 2. What is different in a browser:

- **Pictures.** `media.worker.ts` decodes. The page asks for at most 6 pictures at a time and shows the last one that is due. Those for the next round of a loop are prepared 3 s before it begins. If they are not ready then, picture and sound wait together, so very short loops of clips that are slow to decode have a small break.
- **Sound.** The worker decodes it second by second and puts every packet where its time in the file says, because browsers count samples and do not notice gaps. Times that jump by up to 30 ms count as rounded, as in recordings of a browser. The page plays pieces of 0.25 s, prepared 1 s ahead. What is heard is the clock for the pictures.
- **No sound device, or a late one.** After 0.5 s the pictures go on with the page's clock, and the sound joins them later without a break. Browsers allow no sound before the first click, tap or key.
- **Trouble with a decoder.** If the graphics card fails, the software decoder takes over at the same picture. Without one, as for HEVC, the graphics card gets a second try. Damaged parts are left out up to the next keyframe, and then the graphics card goes on. None of this needs the user.
- **Odd clips.** Rotated, mirrored, cropped, transparent and HDR clips, those with oblong pixels, and pictures of another size than the first one are drawn into a canvas first. All others go to the graphics card as they are. Mediabunny does not report the crop and the exact pixel shape of a file, or sound in a transport stream that it does not know, so `container.ts` reads them.
- **A hidden page** pauses.
- **Firefox.** It draws a clip that names no colours, and a transparent one, in its own way. `clip.ts` corrects both.
- **Workers in Firefox.** **Measured** with nothing else going on: it can lock up for good when a worker starts another one, in version 162 once in 2 to 60 starts and in 164 once in 1000 to 4000. Both libraries from Mediabunny do that, for transparent clips and for AAC. So `inline.ts` runs their scripts in the same thread there.

Limits of the playback:

- A seek in a clip with few keyframes takes as long as decoding from the keyframe before it.
- Pictures that an MP4's edit list cuts off at the end are shown.
- Interlaced clips play without deinterlacing and without a notice.
- Times of the sound that jump by more than 30 ms are heard as short breaks.

### Export

Playback pauses, and `export.worker.ts` makes the file. The page starts a worker for each export and stops it to cancel.

- **Pictures.** The selected ones, each at its own time as in section 4. The first one is shown from the very beginning, also if it comes later. A new frame rate works like FFmpeg's `fps` filter. If nothing new starts in the selection, the picture that is on the screen there is exported.
- **Crop and scale.** `render.ts` does it in a WebGL2 shader, with the same weights as FFmpeg's `scale=flags=bicubic`, and as `flags=lanczos` for a GIF. Clips that the preview draws into a canvas first take the same way here.
- **Colours.** The shader makes BT.709 with limited range, and every file is marked as that. A browser's own conversion depends on the PC: **measured**, Chromium makes full range without a graphics card and limited range with one, and squeezes pictures whose width is 2 more than a multiple of 4. HDR gets its normal range from the browser's 2D canvas, which is up to 26 of 255 darker than the desktop's below 200 cd/m2.
- **Encoder.** In this order: graphics card with constant quality, graphics card with a bitrate, software with constant quality, software with a bitrate. Each one has to encode four pictures first, twice if it claims constant quality, because some browsers accept a quality and ignore it. If one fails later, the export begins again with the next one, and the panel says so. HEVC has no software encoder in any browser. `levels.ts` names the codec string, because browsers write a wrong level into the file.
- **Quality.** The slider has the values of `-cq` and `-crf`. For H.264 and HEVC the quantizer is 5 more, for AV1 and VP9 four times the value. This was **measured** with x264 and software encoders. How close NVENC comes to the desktop app in a browser is **unverified**.
- **Bitrate in place of a quality.** H.264 in software knows no quality. So 12 pictures at each of three places are encoded without a limit first, and the bitrate follows from their size. **Measured** on four clips: usually within 1 dB of x264, at most 2.3 dB below.
- **Bitrates in Chromium.** For encoders of Windows it calculates with 32 bits, so `withoutOverflow` lowers a bitrate that would not fit: by 10 % at most, or to 64 Mbit/s at 60 fps if it is higher. Its own H.264 encoder counts 60 fps at most and gets a lower bitrate for more. Some graphics cards name 30 fps as their limit and can do more. They are told 30 fps and get as many bits for each picture.
- **Pauses.** With a target size, clips that leave out pictures get the average rate of the selection. The encoder is told that all pictures are equally long, because libaom shares the bits by their length: **measured** on a clip with bursts and pauses at four bitrates, it used 36 to 42 % of the bitrate before and 96 to 120 % after that.
- **Keyframes** are 4 s apart.
- **Sound.** AAC with 44100 Hz if the clip has that, otherwise with 48000 Hz. 192 kbit/s, 96 kbit/s for one channel, 128 kbit/s with a target size. Clips with more channels are mixed down to two. The browser's encoder has to pass a test, otherwise the one of `@mediabunny/aac-encoder` is loaded. That one can hang with other bitrates, so an export stops with a message after 20 s without progress.
- **MP4.** The unit of time is 1/360000 s, in which all usual frame rates are exact. The index is written at the end. The download gets it at the front, without a copy of the file.
- **MKV and WebM.** Times are rounded to 1 ms. WebM has Opus with 48000 Hz and 128 kbit/s.
- **GIF.** The clip is read twice, because one palette has to fit all pictures. `gif.ts` chooses 255 colours by how different they look, dithers in the same pattern as the desktop, and stores only what changed. Colours that the palette nearly has get no dither. A picture that comes too soon for a GIF is shown a little later, and left out only if the next one is due by then. `gifenc` compresses. **Measured** on six clips: 0.75 to 1.0 of the size of the desktop's GIF, and at least as similar to the source.
- **Target size.** The bitrate comes from the size, as in section 4. If the file is too large, there is a second try with a lower bitrate than the encoder really got, and a warning if that is not enough. AV1 files of Firefox shrink less than in proportion, so there the second try goes further down. Browsers limit how coarse a picture can get, so a very small size for a large picture is not reached.

Limits of the export:

- Firefox before version 164 stores H.264 with wrong times. There the app refuses H.264 and asks for an update. The other formats work, but small clips that name no colours get slightly wrong ones. Version 162 also stopped answering twice in about 250 openings of a clip, for a reason that is unknown. Version 164 never did.
- Firefox has no constant quality. **Measured**, its AV1 files get up to twice as large as the bitrate says, so an export with a target size often needs the second try. That one can stay a third below the size.
- Firefox does not convert the colours of HDR clips, so they are too pale in the preview and in exports. The app says so.
- The colours are always BT.709, also if the clip has others.
- `npm run test:owner` tests exports in the installed Chrome and Edge, and `npm run test:firefox` runs all tests in the installed Firefox.

### Installation, offline use and new versions

- `sw.ts` is a service worker. It stores every file of the site when the app was started once, and answers from there from then on. So nothing is loaded from the network later, and an open page never misses a file that a new version has replaced.
- `offline.mjs` writes the list of files with a hash of each into it, as the last step of the build. If a file does not fit, the new version is not kept. While GitHub publishes, old and new files can be mixed.
- A new version is loaded in the background. A bar above the app offers a restart. It takes over then, or when all pages of the app were closed, but not during an export or while another tab is open. The bar also comes if the old version cannot start, or nobody would get the version that repairs it.
- The caches begin with `clipcrop-`, and the app deletes no others.
- Each file is checked against its hash whenever `sw.ts` hands it out, not only when it is stored. Any script on the origin can change what is stored. **Measured** without the check: code from one bad release, or from another site of the same owner, stayed in the app through all later versions.
- `policy.ts` is the site's `Content-Security-Policy`. With it no code in a worker, which has the video, can send something to another site, also not a library. The `Caddyfile` sends it with every file. GitHub Pages cannot, so there it only works from the second start on, when `sw.ts` adds it. A `meta` tag would not reach the workers.
- **If a bad version was ever published:** a repaired one is enough, unless the bad one registered another file as service worker for the same folder. Then publish a script under exactly that name that deletes the caches with our prefix and unregisters itself.
- **Before the site moves or closes:** installed apps would keep the last version for good, and nobody would be told. So publish a last version some weeks earlier whose `sw.js` calls `skipWaiting()`, deletes these caches and unregisters itself.
- Installed in Chrome or Edge, the app is offered under "Open with" in Explorer for MP4, M4V, MOV, MKV, WebM, TS, MTS and M2TS. Each file gets its own window.
- `licenses.html` has the licenses and the sources of everything that the site serves. The start screen links to it. The build fails if a library has no license.

Dependencies:

- npm, exact versions: `mediabunny` 1.66.8 and `@mediabunny/aac-encoder` 1.66.8 (MPL-2.0; the second contains LGPL code from FFmpeg, for browsers without an AAC encoder), `gifenc` 1.0.3 (MIT).
- npm, development only: `vite`, `typescript`, `@playwright/test`.
- Rust: `wasm-bindgen`, `wasm-bindgen-futures`, `js-sys`, `web-sys`. The tool `wasm-bindgen-cli` must have the version of `wasm-bindgen` in `Cargo.lock`, 0.2.130. `checks.yml` and `Dockerfile` name it too.

### Milestones

Finish and commit each before starting the next.

- **W0, speed test.** Built to measure 4K60 playback and export on the owner's PC. The owner skipped the measurement on 2026-12-23, and work goes on with the egui texture. So the real speed in browsers is **unverified**. The test is in the history, up to commit d06c9fd in `web/spike`.
- **W1, split the desktop code.** Shared code runs in both, and the browser's modules return errors. *Done when* every test still has its name and assertions and passes, clippy passes for `wasm32-unknown-unknown`, and the owner has run the GPU tests and checked playback.
- **W2, playback and editing** in Chrome and Edge. *Done when* browser tests hit the exact numbered frame after seeks, steps and loops, for B-frames, variable frame rate, MKV and TS; rotated, mirrored, oblong-pixel, container-cropped and transparent clips, and clips with two sound tracks, show the right picture and track or are refused with a message; shortcuts work before the first click; and the owner confirms smooth playback with sound, and opening by dialog, drop and Ctrl+V.
- **W3, MP4 export** in Chrome and Edge. *Done when* exports have exactly the selected frames, match an FFmpeg reference crop at SSIM 0.95, keep the colours of untagged and HDR clips close to section 4, and leave the source's checksum unchanged and nothing behind after a cancel or a closed tab; too little storage and closing the page are met with a warning; and the owner has run the export tests in installed Chrome and Edge, including HEVC and a file above 4 GB.
- **W4, WebM, MKV, GIF and target size.** *Done when* every offered pair is checked with ffprobe, GIFs pass the desktop's tests for similarity and frame times, a target size is met or the user is told, and the owner has repeated the export tests.
- **W5, Firefox, and Safari as far as possible.** H.264 export needs Firefox 164, which fixes two bugs, and older versions are asked to update. *Done when* the tests of W2 to W4 pass in Firefox, apart from the limits above, on the owner's PC where the cloud's Firefox lacks codecs. Safari is labelled untested.
- **W6, install and publish.** Also a page with the licences and links to the sources of everything the site serves, and a part about the web version in the README. *Done when* both exist, the app starts and exports offline from a subfolder, a new version replaces the old one after one restart and never during an export, no request leaves the site, and the owner has opened a clip from Explorer.
- **W7, phones and tablets.** *Done when* a clip can be opened, cropped, trimmed and exported with fingers in the size of a phone, upright and on its side, in Chromium's touch emulation; the wide layout is unchanged; and the owner has done the same on an Android phone and an iPhone, with sound and with an export that takes longer than the screen stays on.
