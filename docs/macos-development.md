# TernDock macOS 开发与验收

日常开发使用同一份 TernDock 源码。Windows 上可以修改界面、桥接和 Rust 平台代码，执行共享测试，检查 Intel 和 Apple 芯片的依赖及可执行文件。AppKit、WKWebView 和 macOS 应用包的最终验证需要带 Apple SDK 的 Mac。当前构建基线为 macOS 13，通用包同时包含 arm64 和 x86_64。

本指南覆盖源码审查、原生构建与安装。配对流程及编解码限制见 [Sunshine](features/sunshine-macos.md)，后台控制和授权流程见 [外部 MCP](features/macos-mcp.md)。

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

Mac 端需要 Xcode 命令行工具、可用的 macOS SDK、rustup、Node.js 22 和 CMake。安装 Homebrew 的 node@22 后将其 bin 目录放在 PATH 前面。FFmpeg 用于录像转换和媒体测试。可用 `brew install node@22 cmake ffmpeg` 补齐缺少的工具。打包脚本自动准备 Mosh、ET 和静态 libcrypto，首次构建需要网络、Perl 和 make。仅启动时可用原生 Rust 目标。构建 Universal 包必须备齐两个目标。

```sh
xcrun --sdk macosx --show-sdk-path
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npm ci --ignore-scripts
npm run build:plugin-runtime-deps
npm run smoke:rust:macos -- v1.2.3.11
target="$(rustc -vV | awk '/^host:/ { print $2 }')"
node scripts/check-macos-mcp.mjs "rust/app/target/$target/debug/bundle/macos/TernDock.app" --smoke
cargo test --locked --target "$target" --manifest-path rust/app/Cargo.toml
npm run pack:rust:macos -- v1.2.3.11
```

- 启动检查使用当前 Mac 的原生架构和专用标识符 `app.terndock.smoke`。只有主窗口可见且 React 通过 WebView 桥报告就绪才接受成功，进程还须在 90 秒内正常退出。启动检查需要有图形登录会话。先退出相同标识的交互测试副本，否则单实例插件只会唤起已有窗口，启动检查收不到新进程的就绪信号。
- 正式目录标识符为 `app.terndock.desktop`。默认输出 `release/macos/TernDock_1.2.3.11_universal.dmg`。需要单架构验证时可追加 `--arch=arm64` 或 `--arch=x64`。
- [打包脚本](../scripts/package-macos.mjs) 先对客户端和应用执行本机临时签名，核对 Info.plist、执行权限、架构和签名，再生成并只读挂载 DMG 复核。其中没有 Developer ID 签名、公证、线上发布或自动更新。
- 本地临时签名随构建变化。升级后若系统询问 TernDock 能否读取 `app.terndock.credentials`，请先核对请求来源并在系统弹窗中授权。等待钥匙串时主机列表可能暂时显示 0 条。此时不要重建、导入或清空主机。先完成系统授权，再核对主机和已配对设备。
- [macOS 工作流](../.github/workflows/verify-macos.yml) 供手动触发。默认执行原生启动和终端测试，可勾选构建通用测试镜像。工作流没有写入 Releases 的权限，执行前要确保分支含全部对应源码。

### 版本与可重现构建

- [共享版本解析](../scripts/release-version.mjs) 接受四段 `vX.Y.Z.R`。前三段跟随上游，修订号从 1 开始。历史三段标签用于本地构建时补 1。Windows 继续使用四段版本，Tauri 内部使用 `X.Y.Z+R`。本地命令不会创建 Git 标签。
- [Short version](https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleshortversionstring) 使用 `X.Y.Z`。[Build version](https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleversion) 在本地包采用 `X.Y.(Z × 65536 + R)`，保留版本顺序。例子 `1.2.3.5` 对应 `1.2.3` 和 `1.2.196613`。打包脚本在签名前修正 Tauri 的短版本。此规则用于本地包，未经过 App Store Connect 验证。
- 直接执行 Cargo 前可用 `node scripts/prepare-macos-openssl.mjs arm64 x86_64` 预热两个静态库。源码摘要、缓存库摘要和架构均会校验。显式指定 `DESKFERRY_OPENSSL_ROOT_ARM64` 或 `DESKFERRY_OPENSSL_ROOT_X86_64` 时由开发者负责来源可信。切勿把 Homebrew 路径或当前机器的动态库打进安装包。
- 两个平台共用主机模型、版本解析、RFB 消息、RDP 视口与 Sunshine 协议。同步上游时保留 Rust 的目标依赖边界、macOS 通知与钥匙串、AppKit 窗口事件和 Windows 播放器分支。对 Windows 实机复测安装、播放器启动、跨屏坐标及 MCP 拒绝路径。升级 Tauri 后复查签名前版本覆盖逻辑及两个 Cargo.lock。

### RDP 首次连接与恢复

如果显示 RDCleanPath 103，先核对地址、端口和 Mac 系统设置中「隐私与安全性 → 本地网络」的 TernDock 授权。这个错误发生在拨号阶段，不能据此判定密码错误。若提示其他用户已连接，先确认谁在使用 Windows 桌面，避免互相切断会话。

Mac 重启 TernDock 后，恢复的 RDP 和 Sunshine 标签保持断开，手动点「重新连接」才开始会话。正常双击主机直接发起连接。Windows 的恢复逻辑不变。VNC 的隐藏标签保留暂停机制，后台读屏只请求一次完整刷新，等待当前视口的新像素绘制完成。若超时、断线或切屏，调用方应重新读屏，避免重放刚完成的输入。

### WKWebView 与远程剪贴板

RDP 和 VNC 在画布聚焦、组合输入框聚焦或主机请求同步时使用应用的原生剪贴板桥。原生读取被拒绝时不要回退到 DOM 读取。在 WKWebView 中，自动调用 `navigator.clipboard.readText()` 可能把主线程留在 `requestDOMPasteAccess` 弹出的粘贴菜单内，表现为标签和审批窗口一起无响应。复测时反复切换标签、点击远端画布，检查不会弹出菜单，并确认关闭同步、仅观看和后台标签都不会自动发送剪贴板内容。

Sunshine 无头主机的连接条件及黑屏排查见 [macOS 串流说明](features/sunshine-macos.md)。验收临时虚拟屏时记录主机是否实际返回虚拟屏、能否读到有内容的帧以及连接是否需要 RDP。无物理屏的主机也可能列出一个逻辑显示器。先对照基地版输出和实际采集源，再执行[帧检查与重连隔离测试](features/macos-mcp.md)。避免把性能面板中的帧率当成显示器验证。

### macOS 原生剪贴板崩溃回归

在 RDP 开启同步并切换全屏时，隔离版曾发生一次 `EXC_BAD_ACCESS`。崩溃线程从 Tokio 的 `clipboard::read_text` 进入 `NSPasteboardItem.stringForType:`，最终在 AppKit 更新类型缓存时退出。报告能定位访问路径，不能证明全屏本身是原因。

- 通过 [剪贴板桥](../rust/app/src/clipboard.rs) 和 [AppKit 封装](../rust/macos-login/src/pasteboard.rs) 在主线程访问系统剪贴板。文字直接读取整块剪贴板，读取中所有者更换则丢弃此次结果。不要在会话锁内同步调度主线程。图片解码、PNG 编码、文件元数据和传输留在工作线程。
- Sunshine 只保留文本摘要。点击画面建立基线时不发送本机现有内容。失焦后重新建立基线，禁用同步或仅观看时禁止发送。
- `npm run smoke:rust:macos -- v1.2.3.11` 在主窗口挂载后，从四个后台线程分别执行 128 轮写入、读回、清空和空值检查。测试使用独立的命名剪贴板，结束时释放。该探测不触碰用户的通用剪贴板，不能替代真实跨应用复制。
- 真机重测时打开 RDP 剪贴板面板，核对同步状态。切到全屏再恢复，切换应用和标签，测试本地输入法及后台读屏。核对前后进程号、画面内容和 `~/Library/Logs/DiagnosticReports/terndock-*.ips`。重新打开后标签恢复不代表原进程没有退出。

### macOS 输入回归

在 RDP 和 VNC 启用本地输入法，点击窗口中央和右下角，在 Retina 缩放与滚动后重复中文选词。检查候选框跟随最近点击、首字没有丢失、空格选词没有额外空格、取消后没有残留文字。在 Mac 打开 Command 到 Ctrl 映射，用 Cmd+C 再松开 Command，直接打字。即使系统省略字母键抬起事件，远端也应释放该键，仍按住的 Shift 不应提前释放。用真实输入法验收，MCP 文本输入无法覆盖系统候选框。

### 本轮验证记录

基线为 `63e80e9b8`，测试构建沿用 `1.2.3.11`。Mac mini M4 Pro 运行 macOS 27.2.1。以下结果分别记录，不能相互替代。

| 环节 | 实际观察 | 验收边界 |
| --- | --- | --- |
| 构建 | arm64 原生启动，x86_64 交叉编译。通用 DMG 回挂检查版本、图标、签名、二进制架构和动态库。 | 本地 ad hoc 签名，无 Intel 真机或公证结果。 |
| 安装 | 为避免碰到在用配置，另用隔离标识构建同源通用 DMG，挂载、复制、卸载镜像后启动。覆盖同版本 QA 副本后核对设备标识、主题及语言。 | 未覆盖正式应用，未验证跨版本升级、凭据迁移和正常退出后的所有会话。 |
| Windows 实机 | RDP 本地登录后，Mac 锁屏期间经 MCP 向远端搜索框输入中英文、拖选并删除，以读回画面确认。 | 补测时使用 Mac 拼音输入 zhongwen 并空格选词。操作者确认候选框跟随，远端读回“中文”，光标紧贴末字。右下角、跨屏和多种输入法仍需验证。 |
| 窗口与剪贴板 | 修复后安装隔离版，保持同步开启。实测 RDP 从 2800×1658 到 3840×2160 再回到 2800×1658。切换到主机库后通过 MCP 在后台输入中英文，读回并清空。原进程存活，无新增崩溃记录。 | 全屏通过系统占位窗口退出。Esc、物理 Command 组合键、跨应用图文复制和长时稳定性仍需验证。 |
| Sunshine 原生界面 | 在隔离版新建同地址 Sunshine 主机，双击后转到 RDP，核对请求并配对。通过“开始串流”连接虚拟屏，MCP 读到实际 1920×1080 Windows 锁屏画面。通过 Sunshine 解锁后，RDP 断开并显示切换提示。实测 VS Code 空白文档的中英文输入、拖选、替换、撤销、拖动窗口和恢复最大化。用户及测试端确认前台可见。 | 工具栏 60 FPS 是设定值。窗口捕获服务曾间歇报错，MCP 仍可使用。 |
| 远程应用 | 基地版返回 5 个入口。通过“更多 → 远程应用”从 Desktop 切到 Visual Studio Code，首次采集确认失败。刷新发现应用已运行，继续使用后出现独立窗口，MCP 写入并读回中英文，关闭测试文档。 | 窗口里也能看见 Windows 任务栏和其他程序，不具备单应用隔离。以上为自动恢复修复前的观察。 |
| 远程应用复测 | 安装修复版，保留配对。从空闲主机打开 VS Code 两次，均直接进入 1080p 独立窗口，无需手动刷新。主机库置前时，MCP 在后台向未保存的测试文档追加中文，读回后清空并关闭。分别从后台和前台关闭远端 VS Code，独立窗口均自动退出，主机库无残留标签，仍能重新打开。 | 使用默认自动重连和「打开」按钮。未记录内部重试次数。置前主机库可证明后台输入，不能证明独立窗口已最小化。 |
| Sunshine 协议 | 通过 RDP 辅助配对，发现 VS Code。直接启动未获确认，初次临时虚拟屏校验失败。重新查询显示器后连接 Desktop，收到 1920×1080 硬解帧。手动重连成功，观察约四分钟，多次采样约 26–27 fps。撤销测试配对后，主机拒绝旧证书。 | 使用隔离测试程序调用原生串流接口。该轮只验证协议和解码。音画同步、游戏操控、持续 60 fps、重建还需单独核对。 |
| 本机隔离服务 | WKWebView 经应用桥接验证 SSH 中文回显和 PTY 调整、SFTP 中文目录及二进制往返。RFB 双屏测试切换 0→1→0，每次核对画布像素。 | SSH 为回环服务，VNC 使用协议测试端。未验证生产主机或长时运行。 |
| 同步 | 使用本机 WebDAV、S3 服务验证错误凭据拒绝、加密上传、下载解密、删除。OAuth 回调测试取消、错误 state 和重试。 | 本地构建无云端 OAuth 配置，未登录真实 GitHub、Google Drive 或 OneDrive 账户。 |
| 自动回归 | 桌面测试、类型检查、同步合并测试、Rust 应用及 VideoToolbox 软硬解测试、MCP 隔离启动与最小化探测通过。 | 桌面测试 693 项通过，1 项 Windows 专属打包测试跳过。Rust 应用测试 105 项、串流测试 14 项通过。独立剪贴板并发探测通过。 |

## 手动检查更新

macOS 使用手动安装模式。设置中的「应用」和「系统」共用检查状态。点击「检查更新」才请求 GitHub 的最新正式版，按数字比较四段版本号。检查使用当前进程的架构匹配 arm64、x64 或 Universal DMG。下载入口指向 TernDock 的发布页，由用户自行安装。首次启动不轮询，也不调用 Windows 下载或安装接口。

验收时用低于最新版本和等于最新版本的隔离构建分别点击检查。前者应显示可用版本与 GitHub 下载按钮，后者应显示已是最新。请求超时、限流、标签无效或新版缺少兼容 DMG 时应显示检查失败，允许重试和手动打开 Releases。测试结束后恢复网络环境，勿覆盖正式安装。

## 原生验收清单

| 场景 | 通过条件 |
| --- | --- |
| 窗口与菜单 | 红黄绿按钮不遮挡标签。Cmd+W 关闭当前标签或相应窗口。Cmd+Q 完成退出，Dock 能重新打开主窗口。 |
| 本地终端 | 从 Finder 启动后使用登录 Shell。切换到带中文及空格的目录，新建分屏能继承目录。运行长任务时关闭需确认，点取消后任务仍在。 |
| SSH、SFTP 和凭据 | 保存测试主机，重启后可从钥匙串读取凭据。核对中文命令、文件传输、Mosh 和 ET 实际连接。 |
| RDP 与 VNC | 在两块屏幕间切换，检查鼠标拖拽、截图边界、录制、缩放和恢复。WebView 录制 MP4 时需要 FFmpeg 转换为 WebM，支持 PATH 和两种 Homebrew 默认目录。 |
| 跨端设置 | 在 Mac 上编辑 Windows 保存的多协议主机，再次读回时保留 Sunshine 配置。无法使用的默认协议由用户明确改选，避免误连。 |
| 更新与外部控制 | 手动检查更新，验证失败后可重试、下载入口能打开对应版本的发布页。实测外部 MCP 的三种启用状态、鉴权、拒绝、最小化和重连。 |
| Sunshine | 用获授权的基地版主机执行配对、重启直连、音视频、手柄、全屏和切屏。核对仅观看和 AI 隐私锁。 |

测试镜像的架构、签名和启动检查不能替代实际连接和跨设备验收。安装前应在对应架构的 Mac 上确认上述操作。
