# Third-party notices

Fin Studio's own source code is released under the MIT License (see `LICENSE`).

## FFmpeg (bundled with the Windows installer)

The Windows installer ships FFmpeg's DLLs (a prebuilt GPL "shared" build from
the BtbN FFmpeg-Builds project) next to the application. That build includes
GPL-licensed components such as x264, so **the FFmpeg DLLs are covered by the
GNU General Public License**, not by the MIT License. If you redistribute the
installer, you must comply with FFmpeg's and x264's license terms, including
making their corresponding source available.

- FFmpeg: https://ffmpeg.org/legal.html
- Builds: https://github.com/BtbN/FFmpeg-Builds

To distribute under purely permissive or LGPL terms, build against an LGPL
FFmpeg (no x264/x265). Software H.264 encoding is then unavailable; the
hardware encoders (NVENC, AMF, QSV) still work.

## DejaVu Sans (bundled font for text sources)

`crates/fin-scenes/assets/DejaVuSans.ttf` is the DejaVu Sans font, derived
from Bitstream Vera. It is free to use, modify and redistribute under the
DejaVu Fonts License (https://dejavu-fonts.github.io/License.html).

## Other dependencies

Rust crates (Tauri, tokio, serde, windows-rs, ffmpeg-next, and others) and
npm packages (Vite, TypeScript, @tauri-apps/*) keep their own licenses, which
are listed in their respective package metadata.
