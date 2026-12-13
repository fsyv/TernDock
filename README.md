<p align="center"><img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112"></p>

<h1 align="center">TernDock</h1>

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja-JP.md)

TernDock is a Rust and Tauri workspace for Windows and macOS. Manage SSH sessions, transfer files with SFTP, connect to remote desktops over RDP or VNC, and stream a desktop from Sunshine 基地版.

[Download the latest release](https://github.com/fsyv/TernDock/releases/latest) · [Report a problem](https://github.com/fsyv/TernDock/issues) · [Discuss](https://github.com/fsyv/TernDock/discussions)

| Platform | Filename ending |
| --- | --- |
| Windows x64 (AMD64) | `_x64-setup.exe` |
| macOS 13 or later (Intel) | `_x64.dmg` |
| macOS 13 or later (Apple Silicon) | `_arm64.dmg` |

**Windows** verifies the signature of in-app updates. Choose **Settings → Application → Check for updates** to check for a new version and install it when ready.

**macOS** uses manual updates. Download the new DMG for your chip and replace TernDock in Applications. The app has an ad hoc signature only and has not been notarized by Apple.

In `1.2.3.1`, `1.2.3` is the upstream stable release and the final `1` is the TernDock revision.

[Build and release guide](docs/windows-release.md) · [macOS guide](docs/macos-development.md) · [Artwork](docs/assets/brand/README.md) · [Privacy](PRIVACY.md) · [GPL-3.0](LICENSE)

TernDock is based on [Netcatty](https://github.com/binaricat/Netcatty) by [binaricat and the upstream contributors](https://github.com/binaricat/Netcatty/graphs/contributors). The original interface and plugin format are retained. Visit the upstream project for its documentation and acknowledgements.
