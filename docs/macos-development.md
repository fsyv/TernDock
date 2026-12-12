# TernDock macOS 开发与验收

日常开发使用同一份 TernDock 源码。Windows 上可以修改界面、桥接和 Rust 平台代码，执行共享测试，检查 Intel 和 Apple 芯片的依赖及可执行文件。AppKit、WKWebView 和 macOS 应用包的最终验证需要带 Apple SDK 的 Mac。当前构建基线为 macOS 13，通用包同时包含 arm64 和 x86_64。

## 跨平台检查

在仓库根目录使用 Node.js 22 和稳定版 Rust。新环境先安装锁定依赖，已有开发环境可以直接运行检查。

```sh
npm ci --ignore-scripts
npm run build:plugin-runtime-deps
npm run check:rust:macos
npm run test:desktop
npm run build:rust:frontend
```

- [依赖检查](../scripts/check-macos.mjs) 分别解析两个 Darwin 目标的 Cargo.lock，确认包含钥匙串和登录启动支持，并排除 Windows 专用依赖。
- [资源准备](../scripts/prepare-rust-macos-resources.mjs) 校验 Mosh 与 ET 归档的 SHA-256、两种 Mach-O 架构及可执行文件类型。在本机复用已校验的文件前重新比对摘要。
- [macOS 配置](../rust/app/tauri.macos.conf.json) 仅映射两个明确的客户端文件。依赖归档、Windows DLL 和其他平台的文件不会随包分发。
- [桌面测试](../scripts/run-tests.mjs) 包含 WebKit 环境下的桥接模拟、跨端主机配置、更新入口和打包规则。模拟测试无法验证真实的系统弹窗或 AppKit 菜单。

## Mac 原生构建

Mac 端需要 Xcode 命令行工具、可用的 macOS SDK、rustup 和 Node.js 22。使用同一份工作区内容，包含新增的源码、资源脚本和配置。以下版本号仅用于本地验收，发布时跟随上游正式标签。

```sh
xcrun --sdk macosx --show-sdk-path
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npm ci --ignore-scripts
npm run smoke:rust:macos -- v1.2.3
cargo test --locked --manifest-path rust/app/Cargo.toml macos_
npm run pack:rust:macos -- v1.2.3
```

- 启动检查使用当前 Mac 的原生架构和专用标识符 `app.terndock.smoke`。只有主窗口可见且 React 通过 WebView 桥报告就绪才接受成功，进程还须在 90 秒内正常退出。启动检查需要有图形登录会话。
- 正式目录标识符为 `app.terndock.desktop`。默认输出 `release/macos/TernDock_1.2.3_universal.dmg`。需要单架构验证时可追加 `--arch=arm64` 或 `--arch=x64`。
- [打包脚本](../scripts/package-macos.mjs) 先对客户端和应用执行本机临时签名，核对 Info.plist、执行权限、架构和签名，再生成并只读挂载 DMG 复核。其中没有 Developer ID 签名、公证、线上发布或自动更新。
- [macOS 工作流](../.github/workflows/verify-macos.yml) 供手动触发。默认执行原生启动和终端测试，可勾选构建通用测试镜像。工作流没有写入 Releases 的权限，执行前要确保分支含全部对应源码。

## 原生验收清单

| 场景 | 通过条件 |
| --- | --- |
| 窗口与菜单 | 红黄绿按钮不遮挡标签。Cmd+W 关闭当前标签或相应窗口。Cmd+Q 完成退出，Dock 能重新打开主窗口。 |
| 本地终端 | 从 Finder 启动后使用登录 Shell。切换到带中文及空格的目录，新建分屏能继承目录。运行长任务时关闭需确认，点取消后任务仍在。 |
| SSH、SFTP 和凭据 | 保存测试主机，重启后可从钥匙串读取凭据。核对中文命令、文件传输、Mosh 和 ET 实际连接。 |
| RDP 与 VNC | 在两块屏幕间切换，检查鼠标拖拽、截图边界、录制、缩放和恢复。WebView 录制 MP4 时需要 FFmpeg 转换为 WebM，支持 PATH 和两种 Homebrew 默认目录。 |
| 跨端设置 | 在 Mac 上编辑 Windows 保存的多协议主机，再次读回时保留 Sunshine 配置。无法使用的默认协议由用户明确改选，避免误连。 |
| 更新与外部控制 | 当前仅手动查看 Releases。Windows Sunshine 播放器、外部 MCP 和原生自动更新均未在 Mac 开启。 |

测试镜像的架构、签名和启动检查不能替代实际连接和跨设备验收。安装前应在对应架构的 Mac 上确认上述操作。
