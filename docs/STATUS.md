# Fin Studio v1.0.0 - build status

**Read this first.** The source in this package was written and fixed without
access to a Rust compiler. Compile errors were found by running the GitHub
Actions build (`.github/workflows/release-windows.yml`) and fixing what it
reported, one crate at a time. Progress at the time of packaging:

- `ffmpeg-next` compiles against FFmpeg 8.1 (prebuilt GPL shared build).
- `fin-core` and `fin-hardware` compiled in CI.
- `fin-capture` errors were fixed from the CI log; the later crates
  (audio, encoder, streaming, replay, security, performance, storage,
  hotkeys, recovery, and the Tauri app) had not yet been built when this
  package was made, and received a read-through audit only.
- Nothing has been run on a real Windows machine. Treat recording, audio and
  streaming as untested until a build passes and you try them.
- Linux is not supported. The code is Windows-specific (capture, audio,
  hotkeys, credentials, hardware detection).
- The installer bundles FFmpeg's DLLs (copied in by the workflow). If the
  installed app fails to start, check that the DLLs sit next to the exe.

- Scenes, transitions, studio mode, text sources, the live preview, drag/resize
  and the dockable Studio screen (`fin-scenes` + `ui/src/scenes.ts`) were added
  after the last CI build and have never been compiled. The same is true of
  `fin-youtube` (YouTube login, broadcasts, chat), which has also never been
  run against the real YouTube API. The audio mixer/filters, image stinger and
  floating docks were added in the same unbuilt batch.

Version 1.0.0, author Brail Studio.

# Build status

This was written in a Linux sandbox with no Windows machine, no network
access, and no GPU. Nothing here has been compiled or run. Every file is
real, intentional code against the actual Windows/FFmpeg/RTMP APIs — not
pseudocode — but "written carefully" and "compiles and works on real
hardware" are different claims, and only the first has been checked.

That is the honest gap between this and what the spec asked for. The spec
said build it, run it, and test it; I could do the first. This document is
the map of what the remaining two require.

## Complete and self-contained

These have no platform dependency, are covered by tests that run anywhere,
and should need no rework:

- Quality presets, YouTube profile generation, capability filtering
- Bitrate derivation (resolution, framerate, codec, service caps)
- Encoder selection, including hardware-over-software preference
- Smart defaults from detected hardware
- Instant replay ring buffer, including GOP-boundary eviction
- Reconnect backoff with overflow safety
- Overlay and webcam layout maths, including NV12 even-dimension rounding
- Region clamping
- Fin Adaptive Engine decision rules
- Audio gain, mute, clipping limit, and level metering
- Log redaction (registered secrets and pattern matching)
- Benchmark report computation
- Atomic config persistence with corrupt-file recovery

## Structurally complete, needs compiling against real APIs

The full pipeline exists end to end. What these need is a Windows compiler
against real SDK headers — expect a bounded number of signature fixes, not
a rewrite:

- **`fin-encoder::gpu_surface`** — the D3D11VA hardware-frames-context
  FFI bridge. The trickiest unsafe code here and the most likely to need
  field-layout fixes against your exact FFmpeg version. **Do this first:**
  it's the zero-copy GPU path, and without it the memory and CPU targets
  are not reachable at 1080p60.
- **`fin-streaming::rtmp_client`** — written against `rml_rtmp`'s session
  API from memory. Check `ClientSession` / `ClientSessionResult` variants
  against your pinned version.
- **`fin-hardware`** (audio_devices, cameras, monitors) — COM/WinRT
  interop that may need small signature fixes against `windows` 0.58.
- **`fin-capture::wgc`, `::screenshot`** — the WGC interop factory
  pattern and staging-texture readback.
- **`fin-security::vault`** — `CREDENTIALW` field layout.

## Pipeline fixes made in the Fin Studio pass (still uncompiled)

These were real defects in the original that would have stopped it from
working even after it compiled. All were rewritten from reading the code;
none has been built or run.

- **Frames never reached the encoder.** Capture produced GPU textures only,
  the encoder only read CPU buffers, and a WGC texture is recycled after the
  callback returns. `fin-capture::readback::FrameReader` now copies each frame
  to CPU BGRA inside the callback.
- **Encoder:** private options were built and then discarded (now applied via
  `open_as_with`), BGRA is converted/scaled to NV12 with swscale, PTS comes
  from capture timestamps (not a frame counter), parameter sets go into
  extradata (`GLOBAL_HEADER`).
- **Muxer:** streams had no codec parameters and timestamps were divided by
  1000 instead of rescaled. It now takes the encoders' real parameters and
  rescales 100ns -> stream time base.
- **Stop hang:** the encode loop blocked forever on a static screen; it now
  polls and shuts down promptly.
- **D3D device creation** used `DRIVER_TYPE_UNKNOWN` with no adapter (always
  fails); now `HARDWARE`.
- **Missing `Win32_Security_Credentials`** windows feature (vault wouldn't
  compile). `ffmpeg-next` pinned to `8.0`.
- **Audio** is now real and wired into recording and streaming: swresample
  resampler, clock-driven mixer (works when loopback is silent or only one
  source is enabled), AAC encoder with correct 1024-sample planar framing,
  one audio thread with COM init, live mute/volume, pause support.
- **RTMP/FLV:** H.264 is converted from Annex B to length-prefixed NALs, and
  the AVC and AAC sequence headers are sent on every (re)connect.
- **Instant replay** was never started and wrote 0x0 video; it now starts
  with capture and writes real, rebased clips.
- **Also done:** stateful system CPU sampling, streaming without recording,
  all hotkeys (start/stop recording uses last/primary monitor), `--portable`
  mode, `--cleanup-credentials`, MKV->MP4 remux on stop, config folder renamed
  to `%APPDATA%\FinStudio`, hidden console window in release, app icons.

## Still not done

| What | State |
|---|---|
| GPU zero-copy encode (`gpu_surface`) | Not wired. Every frame takes a CPU readback + swscale. Fine for software x264 and moderate resolutions; expect higher CPU/RAM than the spec's 1080p60 targets. |
| Live bitrate change (`set_bitrate`) | Returns `Unsupported`; adaptive bitrate decisions have nowhere to land. |
| Overlay compositing | Layout maths done and tested; the compositing pass is not written. |
| Webcam frame dimensions | Hardcoded 640x480. |
| SRT publish | Shell only. RTMP is the real path. |
| HEVC/AV1 over RTMP | No enhanced-RTMP sequence headers; H.264 only for streaming. |
| `monitors::friendly_name_for_device` | Falls back to `\\.\DISPLAY1`. |
| Separate audio tracks | Desktop and mic are always mixed into one track. |
| Branded installer wizard | See `installer/README.md`. |

## What to verify on a Windows machine

1. **`cargo check --workspace` first.** Most of the risk is exact API
   surface, which only a real compiler against real headers can catch.
2. **`cargo test -p fin-tests`** — the pure-logic suite should pass
   immediately. If it doesn't, that's a real logic bug, not an environment
   problem.
3. **Encoder verification on your GPU.** The probe genuinely opens each
   encoder, so `verified: false` for something you know works is a real
   signal — usually FFmpeg built without nvcodec/amf/qsv.
4. **RTMP against a real ingest.** Use `test_connection` with your own key
   before any real broadcast.
5. **The installer.** Needs real icons (placeholder icons are included; run
   `cargo tauri icon` for final art) and, for release, a code-signing certificate.

## Suggested order

1. `cargo check --workspace` clean.
2. Software encoding recording to MKV end to end — exercises capture →
   encode → mux with no hardware variables. Fastest path to "it records."
3. Verify audio (desktop + mic) is in sync in a 5-minute recording.
4. One hardware encoder verified and recording.
5. RTMP streaming against a real test ingest.
6. GPU zero-copy path — optimize a working pipeline rather than debugging
   an unverified one.
7. Overlay compositing, then the installer wizard.
