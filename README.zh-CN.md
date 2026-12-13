<p align="center">
  <img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112">
</p>

<h1 align="center">TernDock</h1>

<p align="center">
  <a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja-JP.md">日本語</a>
</p>

感谢 [Netcatty](https://github.com/binaricat/Netcatty) 的作者 [binaricat](https://github.com/binaricat) 和[所有贡献者](https://github.com/binaricat/Netcatty/graphs/contributors)。TernDock 是基于 Netcatty 开发的独立分支，沿用了它的主机管理、终端、文件传输和多标签界面。

TernDock 在此基础上增加了对 [Sunshine 基地版](https://www.alkaidlab.com/) 的支持。你可以在一个窗口里用 SSH 查看服务器日志，用 RDP 操作测试机，再切到 Sunshine 连接游戏电脑。

[下载最新版](https://github.com/fsyv/TernDock/releases/latest) · [查看更新记录](https://github.com/fsyv/TernDock/releases) · [反馈问题](https://github.com/fsyv/TernDock/issues)

## 选择连接方式

TernDock 是运行在 Windows 和 macOS 上的远程连接客户端。你可以把不同用途的主机放在同一个列表里，双击主机打开连接，在标签页之间切换。

| 你想做什么 | 连接方式 |
| --- | --- |
| 登录服务器，分屏运行命令，查看日志 | SSH |
| 在本机和服务器之间上传、下载文件 | SFTP |
| 连接 Windows 办公电脑或测试机 | RDP |
| 连接开了屏幕共享的 Mac 或其他 VNC 主机 | VNC |
| 串流远端桌面，操作图形软件或玩游戏 | Sunshine 基地版 |

## 下载安装

在 [Releases](https://github.com/fsyv/TernDock/releases/latest) 页面的 **Assets** 中，按你手上这台电脑的系统和处理器选择安装包。每个安装包都包含 Sunshine 客户端。

| 本机系统 | 文件名后缀 | 安装方式 |
| --- | --- | --- |
| Windows x64（AMD64） | `_x64-setup.exe` | 运行安装程序 |
| macOS 13 及以上，Apple 芯片 | `_arm64.dmg` | 打开镜像，将 TernDock 拖入「应用程序」 |
| macOS 13 及以上，Intel 处理器 | `_x64.dmg` | 打开镜像，将 TernDock 拖入「应用程序」 |

**Windows** 可在「设置 → 应用 → 检查更新」中升级。应用会验证更新包签名。安装程序目前没有 Windows 发布者证书。

**macOS** 需下载新版 DMG，替换「应用程序」中的旧版。应用使用临时签名，尚未经过 Apple 公证，首次打开时若提示无法验证开发者，请先确认安装包来源和完整性，再参阅 [Apple 的安全打开指南](https://support.apple.com/zh-cn/102445)。

## 第一次连接 Sunshine

**远端电脑**运行 [Sunshine 基地版](https://www.alkaidlab.com/)，**本机**运行 TernDock。请先在远端确认已开启配对，并且应用列表中有「桌面」（Desktop）。

1. 点击「新建主机」，在「端口与凭据」中选择 **Sunshine**。也可以从「新建主机」旁的下拉菜单直接选择「Sunshine 远程桌面」。
2. 填写远端地址和基础端口（默认 `47989`），保存后双击主机。
3. 保持 Sunshine 标签页打开。到远端的基地版管理页，找到最新的 TernDock 配对请求，输入标签页里显示的 PIN。期间可以切到 RDP 标签页或浏览器。
4. 配对成功后回到 Sunshine 标签页。以后双击这台主机即可直接进入桌面。

分辨率和帧率可以在串流工具栏上调整，其他选项在「更多」里。**每台主机单独记住设置**，例如办公电脑用 4K 30 FPS，游戏电脑用 1080p 120 FPS。实际效果取决于主机、客户端和网络。

- **PIN 过期**时，点击「重新配对」，用新 PIN 匹配最新请求。
- **从 RDP 切换后黑屏**时，先断开同一台主机的 RDP 会话，再单独连接 Sunshine，并检查远端正在采集的显示器。
- **多屏与编码**　当前可以在一路串流中切换采集屏幕。暂不支持同一主机的多路独立扩展屏。macOS 客户端目前使用 H.264。

详细说明见 [Windows 串流指南](docs/features/sunshine-windows.md) 和 [macOS 串流指南](docs/features/sunshine-macos.md)。当前适配和测试针对基地版，官方原版 Sunshine 尚未验证。

## 让 Codex 在后台操作测试机

假设你正在本机写代码，硬件接在另一台测试机上。你可以先用 TernDock 连上测试机，再授权 Codex 通过 MCP 查看远端画面、操作测试程序。把 TernDock 最小化后，你仍然可以在本机使用键盘和鼠标。

在「设置 → AI → 外部 MCP」中选择「本次开启」或「始终开启」。本次开启会在完全退出应用后失效。只需要查看画面时，可将连接设为「仅观看」。

[Windows 配置方法](docs/features/desktop-mcp-windows.md) · [macOS 配置方法](docs/features/macos-mcp.md) · [权限与隐私](docs/features/external-mcp-privacy.md)

## 开发与反馈

TernDock 使用 Rust、Tauri 和 React 开发。项目不定期更新，按需同步上游改动。

版本号采用四段格式，例如 `1.2.3.9` 中的 `1.2.3` 对应 Netcatty 上游版本，最后的 `9` 是 TernDock 的修订号。

- **从源码构建**　[Windows 构建与发布](docs/windows-release.md) · [macOS 开发与构建](docs/macos-development.md)
- **报告问题**　请在 [Issues](https://github.com/fsyv/TernDock/issues) 附上系统、TernDock 版本、连接方式和复现步骤。上传截图或日志前请遮盖主机地址、账号、PIN 和密钥。

## 许可与致谢

本项目采用 [GPL-3.0-or-later](LICENSE) 许可证。感谢 Netcatty、Sunshine 基地版和 Moonlight 社区的工作。串流相关代码来源和许可见[第三方软件说明](rust/sunshine-player/THIRD_PARTY_NOTICES.md)。

[隐私政策](PRIVACY.md) · [签名说明](CODE_SIGNING_POLICY.md) · [图标源文件](docs/assets/brand/README.md)
