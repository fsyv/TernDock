<p align="center">
  <img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112">
</p>

<h1 align="center">TernDock</h1>

<p align="center">
  <a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja-JP.md">日本語</a>
</p>

[Netcatty](https://github.com/binaricat/Netcatty) の作者 [binaricat](https://github.com/binaricat) さんと[コントリビューターの皆さん](https://github.com/binaricat/Netcatty/graphs/contributors) に感謝します。TernDock は Netcatty からフォークしたプロジェクトで、ホスト管理、ターミナル、ファイル転送、タブ式の画面構成を引き継いでいます。

TernDock では新たに [Sunshine 基地版](https://www.alkaidlab.com/) によるデスクトップ配信に対応しました。SSH でログを確認し、RDP で Windows デスクトップにアクセスし、Sunshine でゲーム用 PC に接続する作業を、ひとつのウィンドウで切り替えられます。

[最新版をダウンロード](https://github.com/fsyv/TernDock/releases/latest) · [リリース履歴](https://github.com/fsyv/TernDock/releases) · [問題を報告](https://github.com/fsyv/TernDock/issues)

## 接続方法を選ぶ

TernDock は Windows と macOS で動作するリモート接続クライアントです。接続先を一覧に登録し、ホストをダブルクリックして接続します。複数のセッションはタブで切り替えられます。

| 目的 | 接続方法 |
| --- | --- |
| サーバーにログインし、画面を分割してコマンドを実行したりログを確認したりする | SSH |
| 手元の PC とサーバーの間でファイルを転送する | SFTP |
| Windows のリモートデスクトップにアクセスする | RDP |
| 画面共有を有効にした Mac やほかの VNC ホストに接続する | VNC |
| デスクトップをストリーミングしてグラフィックスアプリやゲームを使う | Sunshine 基地版 |

## インストール

[最新リリース](https://github.com/fsyv/TernDock/releases/latest)の **Assets** から、手元の PC の OS とプロセッサーに合うファイルを選んでください。どのインストーラーにも Sunshine クライアントが含まれます。

| 手元の環境 | ファイル名の末尾 | インストール方法 |
| --- | --- | --- |
| Windows x64（AMD64） | `_x64-setup.exe` | インストーラーを実行 |
| macOS 13 以降、Apple シリコン | `_arm64.dmg` | ディスクイメージを開き、TernDock を「アプリケーション」にドラッグ |
| macOS 13 以降、Intel | `_x64.dmg` | ディスクイメージを開き、TernDock を「アプリケーション」にドラッグ |

**Windows** では「設定 → アプリケーション → アップデートを確認」から更新できます。TernDock は更新前にパッケージの署名を検証します。インストーラーには現在、Windows の発行元証明書がありません。

**macOS** では新版の DMG をダウンロードし、「アプリケーション」の旧版を置き換えてください。アプリはアドホック署名のみで、Apple の公証を受けていません。初回起動時に開発元を確認できないと表示された場合は、配布元とファイルの整合性を確認したうえで、[Apple の案内](https://support.apple.com/ja-jp/102445)を参照してください。

## Sunshine に初めて接続する

**接続先の PC** で [Sunshine 基地版](https://www.alkaidlab.com/) を、**手元の PC** で TernDock を起動します。接続先でペアリングが許可されており、アプリの一覧に「Desktop」があることを確認してください。

1. 新規ホスト画面で **Sunshine** タブを選びます。新規ホストボタンの横のメニューから Sunshine のデスクトップ接続を直接選ぶこともできます。
2. 接続先のアドレスとベースポート（既定値は `47989`）を入力し、保存したホストをダブルクリックします。
3. Sunshine タブを開いたまま、接続先の管理画面で最新の TernDock ペアリング要求を探し、タブに表示された PIN を入力します。待機中は RDP タブやブラウザーに切り替えられます。
4. ペアリングが完了したら Sunshine タブに戻ります。次回からはホストをダブルクリックするだけでデスクトップを開けます。

解像度とフレームレートはツールバーで、その他の項目は「その他」から変更できます。**設定はホストごとに保存**されるため、業務用 PC は 4K 30 FPS、ゲーム用 PC は 1080p 120 FPS と使い分けられます。実際の性能は両端の機器とネットワークに左右されます。

- **PIN の有効期限が切れた場合**は、ペアリングをやり直し、最新の要求に新しい PIN を入力してください。
- **RDP から切り替えると画面が真っ黒になる場合**は、同じホストへの RDP 接続を切り、Sunshine だけで接続してキャプチャ対象の画面を確認してください。
- **ディスプレイとコーデック**　ひとつのストリームでキャプチャ対象を切り替えられます。同一ホストからの複数画面の独立配信には未対応です。macOS 版は現在 H.264 を使用します。

詳しくは [Windows 配信ガイド](docs/features/sunshine-windows.md)と [macOS 配信ガイド](docs/features/sunshine-macos.md)をご覧ください。開発とテストは基地版を対象としています。オリジナル版 Sunshine との互換性は未確認です。

## MCP 経由でリモートデスクトップを操作する

アクセスを許可すると、Codex などの MCP 対応クライアントから、TernDock で接続中のリモートデスクトップを表示し、接続先のアプリを操作できます。TernDock を最小化してもリモート操作はバックグラウンドで続き、手元のキーボードとマウスはそのまま使えます。

「設定 → AI → 外部 MCP」で今回のみ有効にするか、常時有効にするかを選びます。今回のみの場合、アプリを完全に終了すると無効になります。画面の確認だけでよい場合は閲覧専用モードを使用してください。

[Windows の設定](docs/features/desktop-mcp-windows.md) · [macOS の設定](docs/features/macos-mcp.md) · [権限とプライバシー](docs/features/external-mcp-privacy.md)

## 開発とフィードバック

TernDock は Rust、Tauri、React で開発しています。更新は不定期で、必要に応じて上流の変更を取り込みます。

バージョン番号 `1.2.3.9` の場合、先頭の `1.2.3` は Netcatty のバージョン、末尾の `9` は TernDock のリビジョンです。

- **ソースからビルド**　[Windows のビルドとリリース](docs/windows-release.md) · [macOS の開発とビルド](docs/macos-development.md)
- **問題を報告**　[Issues](https://github.com/fsyv/TernDock/issues) に OS、TernDock のバージョン、接続方法、再現手順を記載してください。スクリーンショットやログに含まれるアドレス、ユーザー名、PIN、鍵は伏せてください。

## ライセンスと謝辞

TernDock のライセンスは [GPL-3.0-or-later](LICENSE) です。Netcatty、Sunshine 基地版、Moonlight の各コミュニティに感謝します。配信コードの出典とライセンスは[サードパーティーソフトウェアの表記](rust/sunshine-player/THIRD_PARTY_NOTICES.md)をご覧ください。

[プライバシー](PRIVACY.md) · [コード署名](CODE_SIGNING_POLICY.md) · [アイコン素材](docs/assets/brand/README.md)
