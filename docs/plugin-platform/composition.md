# 在 TernDock 里复用已有能力

要增加一种连接方式，先确定它需要哪些资源。终端连接通常只需要字节流和生命周期事件。视频显示、音频、手柄等有各自的资源和权限，按需选用。宿主负责主机记录、交互授权、窗口及会话归属。

| 需求 | 实现入口 | 复用方式 |
| --- | --- | --- |
| 内建协议标识、端口、主机编辑器、连接选择 | [builtins.ts](../../domain/protocols/builtins.ts) | 只存储稳定协议 ID，在目录里声明能力和策略 |
| 终端连接 | [终端组合入口](../../components/terminal/runtime/createTerminalSessionStarters.ts) | 选用 [启动服务](../../components/terminal/runtime/providers/services.ts) 里的取消保护、认证、代理、凭据恢复和工作目录恢复，协议实现分别放在 providers 目录 |
| 文件浏览、后台传输和断点续传 | [SFTP](../../application/protocols/sftp.ts) | 独立的文件服务可复用 SSH 传输。显式绑定的终端失效时应向用户报错，禁止自动改连 |
| 桌面显示与焦点 | [桌面入口](../../components/protocols/DesktopSessionPane.tsx)、[显示策略](../../domain/protocols/presentation.ts) | RDP、VNC 使用画布。Sunshine 使用原生播放器，移出标签后由独立窗口拥有显示区域 |
| 终端广播 | [发送策略](../../application/protocols/compose.ts) | 工作区只向终端分发，并在实际写入时复查敏感输入状态 |
| 外部连接 | [本地回显示例](../../examples/plugins/loopback/host.js) | 使用公开 SDK 注册连接，宿主负责授权、字节流和输出背压 |
| 原生媒体 | [desktop-media](../../rust/desktop-media/src/lib.rs) | Rust 消费者按 Cargo feature 编译所需部分 |

## 复用 SSH 文件通道

在应用层使用 [sftpProvider](../../application/protocols/sftp.ts)。只需要列目录或传一张图片时，用 `withSession(bridge, sessionId, run)`，操作完成或抛错都会释放通道。后台续传需要跨多次操作时，用 `openSession(bridge, sessionId)`，由调用方在任务结束后关闭。两个入口都只接受已建立的 SSH 会话，不需要新建连接的权限。

文件浏览器可以通过 `open` 明确指定能否重新登录。要求绑定原会话时，缺少会话、会话 ID 冲突、无法复用或打开通道失败都会停止操作。用 [会话通道适配器](../../infrastructure/services/sessionSftp.ts) 做底层集成时，要保留原有的主机、路由和凭据检查。

## 注册与卸载

固定目录用 `providerCatalog`，运行时扩展用 `ProviderRegistry`。每个注册返回一个仅属于本次注册的释放句柄。插件退出时由 `subscriptions` 统一释放，旧连接迟到的清理不会移除后来重建的同名资源。按插件或会话分别创建注册表。

```ts
import { DisposableStore, ProviderRegistry } from "@netcatty/plugin-sdk";

function compose(draw: (pixels: Uint8Array) => void, mute: (on: boolean) => void) {
  const scope = new DisposableStore();
  const parts = new ProviderRegistry<{ draw: typeof draw, mute: typeof mute }>();
  scope.add(parts.register("draw", draw));
  scope.add(parts.register("mute", mute));
  return { preview: parts.select("draw"), player: parts.select("draw", "mute"), scope };
}
```

`select` 返回只读快照。移除注册只会影响以后的查询，已经取得的引用仍需在使用时检查会话是否有效。真实权限由宿主按插件、窗口、会话和策略版本检查。外部插件只能通过已授权的宿主接口使用资源。不要把原生句柄、完整终端上下文、凭据或其他插件的注册表传给插件。

## 开发外部连接

1. 从 [示例清单](../../examples/plugins/loopback/netcatty.plugin.json) 和 [入口](../../examples/plugins/loopback/host.js) 开始。替换插件及贡献 ID，按需声明权限和激活事件。示例不需要网络、命令行或远端机器。
2. 在根目录执行 `npm run build:plugin-runtime-deps`，然后运行 `node packages/plugin-cli/dist/cli.js pack examples/plugins/loopback --out loopback.ncpkg`。用隔离配置在插件管理页安装及启用。
3. 连接由宿主分配操作编号。插件打开双向流，返回连接 ID，以该 ID 处理尺寸、信号、状态和关闭。输入可能在任意字节处切分，禁止逐块把不完整的 UTF-8 转成字符串。写入必须等待流量控制。关闭、取消和禁用均要释放读写端。
4. 变更通信字段时修改 [契约源文件](../../packages/plugin-contract/schema/plugin-contract.schema.json)，运行 `npm run generate:plugin-contract`，重新构建 SDK 和插件。详情见 [契约](./contract-and-sdk.md) 与 [权限](./security-and-permissions.md)。

普通浏览器插件无法直接加载原生库。[原生桌面接口](./native-desktop.md)要求指定发布者签名。原生程序在当前用户的独立进程中运行，拥有浏览器沙箱之外的权限。内建协议随本体分发，无需安装外部包，用户原有主机 ID 保持不变。

## 原生模块组合

在 Rust 工程中以路径依赖引用 `terndock-desktop-media`。默认仅包含通用数据类型。可选 `input`、`gamepad`、`audio`、`microphone`、`video`。当前硬件实现面向 Windows。仅编译手柄时无需 FFmpeg 和串流协议库。编译视频时设置 `TERNDOCK_FFMPEG_DIR` 指向 FFmpeg 8.1.2 shared SDK，运行时将其 bin 目录加入 PATH。

[独立消费者](../../rust/desktop-media/tests/public_api.rs) 展示了只使用手柄，以及在视频呈现期间组合手柄的用法。实现 `GamepadSink` 可以把设备状态接到自己的传输层。会话失焦时调用 `suspend` 释放按键。视频解码器必须先于所属窗口释放。音频设备和麦克风由调用方按授权打开。各协议保留自己的握手、传输及重连逻辑。

## 验证

- `node scripts/run-tests.mjs --suite desktop` 覆盖协议路由、会话与交互。
- `npm run test:plugin-runtime` 覆盖注册、停用、权限与双向流。
- `cargo test --manifest-path rust/desktop-media/Cargo.toml --features gamepad` 只验证手柄逻辑。用 `rust/sunshine-player/scripts/test-video.ps1` 运行需要 Windows 图形环境的视频用例。
- Windows 隔离安装验收使用 `rust/check-windows-terminal.mjs`。除了已有的安装 ID、产品名称、程序路径和配置令牌，将 `NETCATTY_TEST_LOOPBACK_PACKAGE` 指向打包好的示例并传入 `--plugin-loopback-only`，验证禁用、授权、连续重连和热卸载。禁止指向日常配置。
- 同一隔离安装用 `--protocol-ports-only` 检查主机选择框。它在回环地址同时监听原端口和手动指定的端口，用键盘依次连接 Telnet、SSH、VNC、RDP 和 Sunshine，确认无效输入不会提交、只有新端口收到连接。此检查不涉及远端身份验证和媒体传输。
