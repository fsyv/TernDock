<p align="center"><img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112"></p>

<h1 align="center">TernDock</h1>

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja-JP.md)

TernDock 是用 Rust 和 Tauri 开发的 Windows 和 macOS 远程连接工作台。你可以在同一个窗口管理 SSH 会话、用 SFTP 传输文件，通过 RDP 或 VNC 连接远程桌面，也可以连接 Sunshine 基地版进行桌面串流。

[下载最新版](https://github.com/fsyv/TernDock/releases/latest) · [问题反馈](https://github.com/fsyv/TernDock/issues) · [社区讨论](https://github.com/fsyv/TernDock/discussions)

| 平台 | 文件名后缀 |
| --- | --- |
| Windows x64 (AMD64) | `_x64-setup.exe` |
| macOS 13 及以上 (Intel) | `_x64.dmg` |
| macOS 13 及以上 (Apple Silicon) | `_arm64.dmg` |

**Windows** 支持应用内更新，安装前会验证更新包签名。打开 **设置 → 应用 → 检查更新** 查看新版，由你选择何时安装。

**macOS** 需手动更新。下载对应芯片的新版 DMG，替换「应用程序」中的 TernDock。应用仅使用临时签名（ad hoc），未经 Apple 公证。

以 `1.2.3.1` 为例，前三段 `1.2.3` 对应上游正式版，第四段 `1` 是 TernDock 的修订号。

[构建与发布指南](docs/windows-release.md) · [macOS 开发指南](docs/macos-development.md) · [图标源文件](docs/assets/brand/README.md) · [隐私政策](PRIVACY.md) · [GPL-3.0](LICENSE)

TernDock 源自 [Netcatty](https://github.com/binaricat/Netcatty)，沿用原版界面和插件格式。感谢 [binaricat 和上游贡献者](https://github.com/binaricat/Netcatty/graphs/contributors)。原版文档和致谢见上游项目。
