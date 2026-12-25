# Third-Party Notices

This project (`bettergi-rs`) is licensed under the **GNU General Public License v3.0 only (`GPL-3.0-only`)**. See [`LICENSE`](LICENSE) for the full license text.

The following third-party components and assets are used or distributed with `bettergi-rs`:

## 1. BetterGI Models (`assets/Model/`)
- **Source**: BetterGI (`BetterGI.Assets.Model` NuGet package, upstream `babalae/better-genshin-impact`)
- **License**: GNU General Public License v3.0 (GPLv3)
- **Notice file**: `assets/Model/LICENSE` (packaged as `licenses/BetterGI-Model-LICENSE.txt`)

## 2. PaddleOCR Models (`assets/Model/PaddleOCR/`)
- **Source**: PaddleOCR inference models converted via Paddle2ONNX (`https://github.com/PaddlePaddle/PaddleOCR`, `https://github.com/PaddlePaddle/Paddle2ONNX`)
- **License**: Apache License 2.0 (see `assets/Model/PaddleOCR/README.md`)

## 3. Silero VAD Model (`assets/Model/Vad/silero_vad.onnx`, if packaged)
- **Source**: `https://github.com/snakers4/silero-vad`
- **License**: MIT License
- **Notice file**: `assets/Model/Vad/LICENSE` (packaged as `licenses/Silero-VAD-LICENSE.txt`)

## 4. OpenCV 5.1.0 (`opencv_world510.dll`)
- **Source**: OpenCV 5.1.0 Windows SDK (`vendor/opencv51/opencv`)
- **License**: Apache License 2.0 (with bundled third-party library licenses)
- **Notice files**: `vendor/opencv51/opencv/LICENSE.txt` (packaged as `licenses/OpenCV-LICENSE.txt`) and `vendor/opencv51/opencv/build/etc/licenses/*` (packaged under `licenses/opencv-3rdparty/`)
- **Note**: `opencv_videoio_ffmpeg510_64.dll` is **not** statically imported by `bettergi.exe` / `opencv_world510.dll` and is excluded from the default distribution package.

## 5. ONNX Runtime (`onnxruntime.dll`)
- **Version (current vendor copy)**: `1.32.0.20261112.3.fab30a4` (Microsoft Corporation)
- **Source**: `https://github.com/microsoft/onnxruntime`
- **License**: MIT License

## 6. MiSans Font (`assets/MiSans-Regular.ttf`)
- **Note**: Embedded directly into `bettergi.exe` via `include_bytes!` in `crates/bgi-mask/src/software.rs`.
- **Source**: Xiaomi MiSans font (`https://hyperos.mi.com/font/en/`).
- **Action required before public redistribution**: Verify and include the official MiSans Free Commercial Font License text if required by your distribution channel.

## 7. Rust Crates (`Cargo.lock`)
Major runtime dependencies statically linked into `bettergi.exe` include:
- `slint` / `slint-build` (GPL-3.0-only / Royalty-free / Commercial — compatible with GPL-3.0-only)
- `wry` (Apache-2.0 / MIT; uses system Microsoft Edge WebView2 Runtime)
- `git2` / `libgit2-sys` (MIT / Apache-2.0; libgit2 GPLv2 with Linking Exception)
- `ort` (MIT / Apache-2.0)
- `opencv` (MIT)
- `mimalloc` (MIT)
- `tiny-skia` (BSD-3-Clause)
- `ab_glyph` (Apache-2.0)
- `image` / `zip` / `tokio` / `serde` / `tracing` / `windows` (MIT / Apache-2.0)

Full dependency versions and checksums are locked in [`Cargo.lock`](Cargo.lock).

## 8. System Runtime Prerequisites (Not Bundled by Default)
- **Microsoft Visual C++ 2015–2022 Redistributable (x64)**: Provides `MSVCP140.dll`, `MSVCP140_1.dll`, `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll`, `CONCRT140.dll`. Optionally pass `-IncludeVcRedist` to `scripts/package_dist.ps1`.
- **Windows Media Foundation** (`MFPlat.DLL`, `MF.dll`, `MFReadWrite.dll`): Built into standard Windows 10/11 editions; Windows N/KN editions require the **Media Feature Pack**.
- **Microsoft Edge WebView2 Runtime**: Required only when enabling `HtmlMask` overlay features.
