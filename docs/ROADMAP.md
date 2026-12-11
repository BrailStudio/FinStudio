# Fin Studio roadmap (requested features)

Items 1, 2 and 3 are implemented but unbuilt; item 4 is mostly not started. They are listed in the order that keeps
each step independently buildable, so every step can be checked by the
GitHub Actions build before the next one starts.

## 1. YouTube account login, broadcast manager, live chat - IMPLEMENTED (unbuilt)

New crate `fin-youtube`, app commands in `src-tauri/src/youtube.rs`, and the
**YouTube** and **Live chat** panels on the Studio screen. Written but never
compiled or run, and never tested against the real YouTube API.

- **Login:** Google OAuth for installed apps (system browser, local
  loopback redirect, PKCE). The refresh token is kept in the Windows
  Credential Manager.
- **You must create the OAuth client yourself:** Google Cloud Console ->
  new project -> enable "YouTube Data API v3" -> OAuth consent screen
  (External, add yourself as a test user) -> Credentials -> OAuth client ID,
  type "Desktop app". Paste the client ID and secret into the YouTube panel.
  Fin Studio cannot ship its own. For public distribution Google requires
  app verification.
- **Channel:** live streaming must be enabled on the channel
  (youtube.com/features); new channels can wait up to 24 hours.
- **Broadcast manager:** list, create, delete; "Use for stream" binds a
  reusable RTMP stream and fills a "YouTube (Fin Studio)" stream profile with
  the ingest address and key; Test / Go live / End transitions.
- **Live chat:** read and send, polled every few seconds. Quota: the API
  allows 10,000 units per day by default and chat polling spends them
  steadily, so long sessions can run out of quota.

## 2. Scenes and scene transitions - IMPLEMENTED (unbuilt)

Written but never compiled or run (see `STATUS.md`). New crate `fin-scenes`
plus the Studio screen (squares icon on the home screen).

- Scenes with ordered sources: display, window, image, text, solid colour.
  Visibility, opacity, stacking order, letterboxing.
- Live preview picture, with drag-to-move and drag-corner-to-resize for the
  selected scene's sources.
- CPU compositor (bilinear scaling, alpha blending).
- Transitions: cut, fade, slide (4 directions), wipe (4 directions).
- Studio mode with a separate "next" preview and "Transition to live".
- Scene switching works while previewing, with no recording needed.
- Opt-in: with "Use scenes" off (default) recording and streaming capture
  the screen directly, exactly as before.

Not included yet: webcam sources (the existing webcam capture is a stub with
a fixed 640x480 size), stinger transitions, per-scene hotkeys, text styling
beyond size and colour, cropping.

## 3. Docks and live control panel - IMPLEMENTED (unbuilt)

The Studio screen is a set of panels (preview, live controls, scenes,
sources, transition, stats). Show/hide them with the chips on top and drag a
panel header onto another to reorder; the layout is remembered. The live
controls panel has record, go-live and mute buttons. Not yet: floating or
resizable panels, saved layout presets, an audio mixer panel, a chat panel.

## 4. Other OBS-style extras

Done (unbuilt):
- **Markers:** the "Add marker" button writes `<recording>.markers.txt`
  with timestamps; pauses are not subtracted.
- **Audio mixer panel:** per-track level meters (live while recording or
  streaming), volume, mute, and optional **noise gate** and **compressor**
  (off by default). Filters run before the mix.
- **Stinger transition (image):** a PNG (transparent works best) fades in
  over the scene switch, which happens at the midpoint. This is an image
  stinger, not a video stinger.
- **Floating docks:** the float button on a panel header pulls it out; drag
  its header to move it and drag the corner to resize it. Positions are
  remembered.

Not done:
- **Webcam sources:** the existing webcam capture is an unfinished stub (fixed
  640x480, wrong pixel format) and the camera list only has names, not the
  device ids needed to open one. It needs a Media Foundation rewrite that
  should be written against a working build.
- **Virtual camera:** needs a Windows virtual-camera media source (a COM
  component registered with the system). Not something to write without a
  compiler and a Windows machine to test on; a faulty one can disturb other
  camera apps.
- **Video stingers** (a video file with transparency), scene
  collections/profiles, multi-destination streaming, recording split.
