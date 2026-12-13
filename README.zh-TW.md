<p align="center"><img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112"></p>

<h1 align="center">TernDock</h1>

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja-JP.md)

TernDock 是以 Rust 和 Tauri 開發的 Windows 與 macOS 遠端連線工作台。你可以在同一個視窗管理 SSH 工作階段、透過 SFTP 傳輸檔案、使用 RDP 或 VNC 連線到遠端桌面，也可以連線到 Sunshine 基地版進行桌面串流。

[下載最新版](https://github.com/fsyv/TernDock/releases/latest) · [回報問題](https://github.com/fsyv/TernDock/issues) · [社群討論](https://github.com/fsyv/TernDock/discussions)

| 平台 | 檔名結尾 |
| --- | --- |
| Windows x64 (AMD64) | `_x64-setup.exe` |
| macOS 13 以上 (Intel) | `_x64.dmg` |
| macOS 13 以上 (Apple Silicon) | `_arm64.dmg` |

**Windows** 支援應用程式內更新，安裝前會驗證更新套件的簽章。開啟 **設定 → 應用程式 → 檢查更新** 查看新版，由你選擇何時安裝。

**macOS** 需手動更新。下載對應晶片的新版 DMG，取代「應用程式」中的 TernDock。應用程式僅使用臨時簽章（ad hoc），未經 Apple 公證。

以 `1.2.3.1` 為例，前三段 `1.2.3` 對應上游正式版，第四段 `1` 是 TernDock 的修訂號。

[建置與發布指南](docs/windows-release.md) · [macOS 開發指南](docs/macos-development.md) · [圖示原始檔](docs/assets/brand/README.md) · [隱私權政策](PRIVACY.md) · [GPL-3.0](LICENSE)

TernDock 衍生自 [Netcatty](https://github.com/binaricat/Netcatty)，沿用原有介面與外掛格式。感謝 [binaricat 與上游貢獻者](https://github.com/binaricat/Netcatty/graphs/contributors)。原版文件及致謝請見上游專案。
