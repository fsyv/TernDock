<p align="center"><img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112"></p>

<h1 align="center">TernDock</h1>

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja-JP.md)

TernDock は Rust と Tauri で開発した Windows・macOS 向けのリモート接続ワークスペースです。SSH セッションの管理、SFTP でのファイル転送、RDP や VNC でのリモートデスクトップ接続に加え、Sunshine 基地版のデスクトップストリーミングにも対応しています。

[最新版をダウンロード](https://github.com/fsyv/TernDock/releases/latest) · [問題を報告](https://github.com/fsyv/TernDock/issues) · [ディスカッション](https://github.com/fsyv/TernDock/discussions)

| プラットフォーム | ファイル名の末尾 |
| --- | --- |
| Windows x64 (AMD64) | `_x64-setup.exe` |
| macOS 13 以降 (Intel) | `_x64.dmg` |
| macOS 13 以降 (Apple Silicon) | `_arm64.dmg` |

**Windows** ではアプリ内で更新でき、インストール前に更新パッケージの署名を検証します。**設定 → アプリケーション → アップデートを確認** から、任意のタイミングで更新できます。

**macOS** では手動で更新します。お使いのチップに合った最新版の DMG をダウンロードし、「アプリケーション」内の TernDock を置き換えてください。アプリの署名はアドホック署名のみで、Apple の公証は受けていません。

バージョン `1.2.3.1` の場合、`1.2.3` は上流の安定版、末尾の `1` は TernDock のリビジョンです。

[ビルドとリリース](docs/windows-release.md) · [macOS 開発ガイド](docs/macos-development.md) · [アイコン素材](docs/assets/brand/README.md) · [プライバシー](PRIVACY.md) · [GPL-3.0](LICENSE)

TernDock は [Netcatty](https://github.com/binaricat/Netcatty) をベースに、元のインターフェースとプラグイン形式を引き継いでいます。[binaricat と上流のコントリビューター](https://github.com/binaricat/Netcatty/graphs/contributors) に感謝します。元のドキュメントや謝辞は上流プロジェクトをご覧ください。
