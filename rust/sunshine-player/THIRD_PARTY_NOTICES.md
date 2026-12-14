# Third-party software

The TernDock Windows player adapts the display, input, media, and Foundation Sunshine support from DeskFerry and uses the Moonlight streaming core from the Moonlight macOS Enhanced fork, based on commit `56ab00679b59d8dd82853c8226a1e36372da79b7`. The core and local changes are kept alongside the stream crate. [Core source and license](https://github.com/skyhua0224/moonlight-common-c/tree/56ab00679b59d8dd82853c8226a1e36372da79b7)

The development media SDK pins Gyan's FFmpeg 8.1.2 full shared build. [FFmpeg distribution](https://github.com/GyanD/codexffmpeg/releases/tag/8.1.2) · [FFmpeg corresponding source](https://github.com/FFmpeg/FFmpeg/tree/n8.1.2)

Windows packages marked `8.1.2-terndock` use shared libraries built from [FFmpeg 8.1.2](https://ffmpeg.org/releases/ffmpeg-8.1.2.tar.xz) with [dav1d 1.5.3](https://download.videolan.org/pub/videolan/dav1d/1.5.3/dav1d-1.5.3.tar.xz) for software AV1 decoding. The build recipe is in `rust/sunshine-player/scripts/build-windows-decoders.sh`. The installer includes both licenses in `FFmpeg-LICENSE.txt`.

Moonlight's native streaming build uses OpenSSL from the configured build environment. [OpenSSL source and license](https://github.com/openssl/openssl/tree/openssl-3.5.2)

The Cargo lockfile records the Rust dependency versions and package checksums. The Windows installer includes `DependencyVersions.json` with the exact versions and hashes of the native DLLs, their sources, and hashes of the accompanying FFmpeg, OpenSSL, and Moonlight Common-C license files. The Moonlight notice includes ENet and NanoRS.
