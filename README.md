<p align="center">
  <img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112">
</p>

<h1 align="center">TernDock</h1>

<p align="center">
  <a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja-JP.md">日本語</a>
</p>

Thank you to [binaricat](https://github.com/binaricat) and [everyone who contributed](https://github.com/binaricat/Netcatty/graphs/contributors) to [Netcatty](https://github.com/binaricat/Netcatty). TernDock is a fork of Netcatty and builds on its host manager, terminal, file transfers and tabbed interface.

TernDock adds desktop streaming with [Sunshine 基地版](https://www.alkaidlab.com/). You can check server logs over SSH, use RDP to run a test on another machine and switch to a gaming PC over Sunshine, all in one window.

[Download TernDock](https://github.com/fsyv/TernDock/releases/latest) · [Release notes](https://github.com/fsyv/TernDock/releases) · [Report a problem](https://github.com/fsyv/TernDock/issues)

## Choose a connection

TernDock runs on Windows and macOS. Save your hosts in one list, double-click a host to connect and switch between sessions using tabs.

| What you want to do | Use |
| --- | --- |
| Run commands, split terminals or follow logs | SSH |
| Upload and download files | SFTP |
| Work on a Windows desktop or test machine | RDP |
| Connect to a Mac with Screen Sharing enabled or another VNC host | VNC |
| Stream a desktop for graphics work or gaming | Sunshine 基地版 |

## Install

Open **Assets** on the [latest release](https://github.com/fsyv/TernDock/releases/latest). Choose the installer for the computer you are using. All three include the Sunshine client.

| Your computer | Filename ends in | Installation |
| --- | --- | --- |
| Windows x64 (AMD64) | `_x64-setup.exe` | Run the installer |
| macOS 13 or later, Apple Silicon | `_arm64.dmg` | Open the image and drag TernDock into Applications |
| macOS 13 or later, Intel | `_x64.dmg` | Open the image and drag TernDock into Applications |

**Windows** checks for updates under **Settings → Application → Check for updates**. TernDock verifies the update signature before installing. The installer currently has no Authenticode publisher certificate.

**macOS** updates are manual. Download the new DMG and replace TernDock in Applications. The app has an ad hoc signature and has not been notarized by Apple. If macOS cannot verify the developer on first launch, check the download source and file integrity before following [Apple’s guidance](https://support.apple.com/en-us/102445).

## Stream your first desktop

Run [Sunshine 基地版](https://www.alkaidlab.com/) on the **remote PC** and TernDock on **your computer**. On the remote PC, enable pairing and make sure the application list includes **Desktop**.

1. Click **New Host** and select the **Sunshine** tab, or choose **Sunshine desktop** from the menu next to **New Host**.
2. Enter the remote address and base port (default `47989`). Save the host and double-click it.
3. Leave the Sunshine tab open. On the host's Sunshine management page, find the newest TernDock request and enter the PIN shown in the tab. You can switch to an RDP tab or a browser while pairing.
4. Return to the Sunshine tab after pairing. Next time, double-click the saved host to open its desktop directly.

Change resolution and frame rate in the stream toolbar. Find the other settings under **More**. **Each host keeps its own settings**, so a work PC can use 4K at 30 FPS while a gaming PC uses 1080p at 120 FPS. Actual performance depends on both devices and the network.

- **Expired PIN** — Start pairing again and use the new PIN with the latest request.
- **Black screen after RDP** — Disconnect RDP on that host, connect with Sunshine alone and check which display the host is capturing.
- **Displays and codecs** — You can switch the display captured by one stream. Multiple independent streams from one host are not supported yet. The macOS client currently uses H.264.

See the [Windows streaming guide](docs/features/sunshine-windows.md) and [macOS streaming guide](docs/features/sunshine-macos.md). Development and testing target Sunshine 基地版. Compatibility with upstream Sunshine is unverified.

## Let Codex use a test machine in the background

If your hardware is attached to a separate test PC, connect to it in TernDock first. You can then authorize Codex to read the remote screen and operate the test application through MCP. TernDock can stay minimized while you keep using your local mouse and keyboard.

Under **Settings → AI → External MCP**, enable it for the current run or keep it enabled across restarts. Temporary access ends when you quit the app completely. Use view-only mode when remote input is unnecessary.

[Windows setup](docs/features/desktop-mcp-windows.md) · [macOS setup](docs/features/macos-mcp.md) · [Permissions and privacy](docs/features/external-mcp-privacy.md)

## Development and feedback

TernDock is built with Rust, Tauri and React. The project receives occasional updates, including upstream changes as needed.

In a version like `1.2.3.9`, the first three numbers track Netcatty `1.2.3` and the last number is TernDock revision `9`.

- **Build from source** — [Windows builds and releases](docs/windows-release.md) · [macOS development](docs/macos-development.md)
- **Report a problem** — Include your OS, TernDock version, connection type and reproduction steps in an [issue](https://github.com/fsyv/TernDock/issues). Redact host addresses, usernames, PINs and keys from screenshots and logs.

## License and credits

TernDock is licensed under [GPL-3.0-or-later](LICENSE). Thanks to the Netcatty, Sunshine 基地版 and Moonlight communities. See the [third-party notices](rust/sunshine-player/THIRD_PARTY_NOTICES.md) for streaming code sources and licenses.

[Privacy](PRIVACY.md) · [Code signing](CODE_SIGNING_POLICY.md) · [Artwork](docs/assets/brand/README.md)
