# 原生桌面扩展接口 v2

本体提供主机列表、协议选择、独立窗口、全屏工具栏、权限确认、播放器和会话状态。扩展负责连接、身份核对、授权记录、网络协议与媒体协商。扩展无需复制界面，也无需链接本体。接口仅向指定签名发布者开放。原生扩展以登录用户权限运行，签名不能代替代码审查。

## 选择入口

清单声明 `features.required` 包含 `desktop.native`。在 `main.native` 中声明 `api: 2`、`platform`、`kind`、`defaultPort` 和 `capabilities`。可用字段见[公共契约](../../packages/plugin-contract/schema/plugin-contract.schema.json)，平台组合由[清单校验](../../rust/app/src/plugins/package/manifest.rs)限制。

| kind | 用户入口 | 运行平台 | 程序 |
| --- | --- | --- | --- |
| desktop | 新建主机、主机菜单、会话标签 | Windows x64、macOS Intel 或 Apple Silicon | Windows 使用 `client.exe`，macOS 使用 `client` |
| host | 设置中的被控端页面 | Windows x64 | `client.exe`、`broker.exe` 与 `broker.ed25519` |
| host | 设置中的被控端页面 | macOS Intel 或 Apple Silicon | `client`，不包含 Windows 服务 |

包必须匹配当前系统和架构。清单与握手仅支持原生桌面接口 `api: 2`，清单格式版本 `manifestVersion` 保持不变。两个入口都需要 `lan`，仅 Windows 被控端要求并允许 `standby`。在 TernDock 设置中管理待命服务，服务操作需在本机确认。扩展包不能包含独立安装程序或额外 DLL。

macOS 上只有设置窗口能管理已启用的 TD Host。安装检查走 `probe`，打开设置走 `manage`。两者都不应自行开始共享。首次共享需要本机用户明确点击「开启共享」。发送 `listen` 时需要 `restore: false`。主屏会预选并在按钮上方显示，用户可改选。虚拟屏、独立窗口共享、设备发现和免确认访问默认关闭。

支持自动选择网络时，`state.automaticAddresses` 按顺序列出全部合格的本地地址。非空时 Mac 端同时提供本机临时 UUID `networkGeneration`。开启共享时原样传回地址列表和代号，`address` 为列表第一项。只允许完整开启，`state.listeningAddresses` 为实际监听的地址。控制端无法指定被控端在哪些网卡上共享。空列表时不能开启，`networkConflict` 标记地址冲突，`networkWatchUnavailable` 标记暂时无法监测网络。均不得回退到任意地址。旧版单地址扩展不提供自动列表。

- 支持选择显示器的被控端在 `state.displays` 中提供最多 32 个本地选项。每项包含 `id`、`name`、`width`、`height`、`primary`。尺寸为像素，`id` 为本进程和当前布局内有效的临时 UUID，禁止持久化或发给控制端。列表为空时不能开始实体屏共享。旧版只有主屏的扩展不提供该列表。
- 在 `listen.displayId` 中传入所选项的 `id`，监听期间由 `state.displayId` 回显。显示器拔插或布局变化时停止共享，必须在本机重新选择。控制端无权切到其他屏幕。
- `virtualScreen` 指向临时虚拟屏，与 `displayId` 互斥。选屏仅限制画面来源，键鼠和系统声音授权仍覆盖整台 Mac。
- `shareWindows` 允许设备单独查看完整位于所选屏幕内的已授权应用窗口。它与虚拟屏互斥，不能代替接收方的应用授权。
- `allowTrustedDevices` 允许已获无人值守授权的设备直接重连。新设备仍需手动确认。

网络配置变化时，被控端停止监听并撤下发现、窗口共享和本次免确认授权。新版设置页不要求用户重新选网络。旧版单地址设置只在 `state.networkInterrupted` 为真且没有活动共享时接受 `state.retryAddress` 作为重选建议，需用户重新确认。相同的地址和网卡不足以证明仍连接同一可信网络。不得据此自动启动共享。

对可核实归属的弹窗使用原有窗口绑定与新的画面序号，`WindowState.popup` 为真。弹窗关闭后恢复原窗口。控制端不得将旧窗口的按键、指针、粘贴或调整大小操作送给新画面。系统进程提供的文件选择器可能要求用户在被控 Mac 处理。

当 `state.localStop` 为真时，菜单栏支持暂停或恢复当前连接。在被控 Mac 上按住 Control + Option + Shift 约 2 秒可结束本次共享。登录启动只启动本体，不能代替本机开启共享或解锁。

`state.screenRecordingGranted` 和 `state.inputAvailable` 分别表示当前录屏与辅助功能授权。缺少辅助功能权限时可在开始共享前通过 `requestInputAccess` 主动申请。用户从菜单栏打开共享设置时，本体在设置窗口处理 `openSettings`。重新进入时，待审批事件的 `remainingMs` 只反映剩余时间，不能延长审批。收到 `discovery` 事件时同步更新 `discoveryId`，停止后清除。

控制端的 `grant` 事件可在权限对象之外携带 `hostPlatform`。值为 `macos` 时，使用 Mac 的编辑键和窗口文案。独立窗口沿用同一连接的主机平台。该字段只影响交互，不能扩充权限。

## 与本体通信

1. 本体启动经过校验的程序，通过标准输入发送一个 `native.open` JSON-RPC 请求。头部使用 `Content-Length: N\r\n\r\n`，N 为 UTF-8 正文字节数。程序按相同格式回复 `{"jsonrpc":"2.0","id":1,"result":{"api":2,"ready":true}}`。标准输出专用于协议。
2. `probe` 完成检查后退出。`connect` 连接指定局域网地址，`manage` 等待本机设置命令。首次打开设置只读状态。只有用户明确选择过自动恢复的被控端可以在启动时尝试恢复监听。
3. 握手后，每个包以大端 u32 表示长度，长度包含一个字节的类型标记。0 为 UTF-8 JSON 控制消息，最多 64 KiB。1 为视频，依次携带一个关键帧标记、两个大端 u32（序号及毫秒时间戳）和最多 8 MiB 码流。H.264 和 HEVC 使用 Annex B，AV1 使用带长度的 OBU。2 为 48 kHz、10 ms 的 Opus 包，最多 1275 字节。3 和 4 分别为子视图的视频与音频，在原包体前增加一个非零的大端 u32 视图编号。实现见[包读写](../../rust/app/src/native_bridge.rs)。
4. 控制端先接收 `configure`。需要人工确认时发送 `approval`，等待 `approve` 或 `deny`。双方授权后发送 `grant`，再用 `video` 声明编码、分辨率、帧率和可选目标码率，首帧必须可独立解码。显示器变化、分辨率切换和重连后应重新确认解码参数。`network` 报告网络测量结果，解码和呈现由本体统计。
5. 被控端发送 `state`，响应 `listen`、`stopSharing`、`status`、`revoke`。`standby` 仅供声明待命服务的扩展使用。会话期间发送 `sharing`，响应暂停、继续和断开。设置界面的状态与事件字段见[被控端模型](../../domain/nativeHost.ts)。恢复监听前须重新检查本机登录状态、服务、设备身份、网卡及用户选择。
6. 标准输入结束、撤销授权或锁定应用后必须释放采集与输入，并结束相应访问。不可在新会话重放确认前或失焦期间的按键、剪贴板与手柄状态。

## 一个连接中的多个窗口

本体通过 `configure.config` 传递连接偏好。会话按扩展清单、双方授权和实际可用来源显示操作。没有收到可用来源前，保留普通单桌面入口。

1. 扩展用 `surfaces` 通知来源与运行时能力。屏幕、可启动应用和已打开窗口分别使用 `display:`、`app:`、`window:` 开头的不透明标识。窗口可有父级，编号允许不连续，禁止循环和未知父级。扩展不得对外暴露可执行文件路径、原生句柄、凭据或任意命令行。
2. 本体用 `openView` 发送 `view`、`surfaceId` 及 `config`。主视图为 0，新增视图的编号在当前连接内单调增长。子视图须先收到绑定该编号的 `grant` 和 `video`，再接收对应视频。切换播放参数、重连和通道复用时，扩展负责丢弃过期图像、输入和声音。
3. `focus`、`configure`、`window`、`input` 及 `assistantInput` 按视图路由。只在两块已授权并可见的屏幕间用 `dragTo` 传递用户拖动的坐标。原视图负责松键。关闭窗口发出 `closeView`，关闭首个窗口可保留其他视图。最后一个视图退出或主动停止整条连接时释放子进程。
4. 音频只选一个有效来源。先关闭旧来源，再用 `audio` 声明目标视图、启停及声道数。Windows 接收端按能力处理 2、6 或 8 声道及硬件支持的 HDR 或 4:4:4。macOS 接收端支持 H.264、HEVC SDR 与双声道。可选的 `hostTiming` 消息仅报告本机阶段耗时，不能用来推算端到端输入延迟。
5. `displayLayout`、`transfer`、`microphone` 属于连接，由本体同步到各授权视图，不携带窗口编号。布局快照须包含版本 `revision`、可用虚拟屏数量 `available` 和物理屏遮蔽状态 `curtain`。应用布局时须回传快照版本，版本变化后丢弃旧草稿。布局只允许移除本次连接租用的虚拟屏。私密屏限定传出的画面范围，物理面板仍在显示。

参见[窗口路由](../../rust/app/src/sunshine/native/hub.rs)、[视图来源](../../domain/desktopSurfaces.ts)、[布局和传输事件](../../domain/nativeWorkspace.ts)。

## 授权和后台行为

- 授权取清单、当前本机选择、对端允许范围的交集。`sound` 对应清单的 `audio`。手柄和 AI 操作依赖输入授权。MCP 还需要本体对目标视图单独批准，画面来源变化或授权撤销后旧请求失效。
- `NativeDesktopGrant.extra` 将文字、图片和文件拆分成 `toHost` 与 `toViewer` 两个方向。基础授权包含 `input`、`sound`、`gamepad` 和 `assistant`。省略 `extra` 时所有附加权限关闭。提交 `extra` 时须明确填写每项开关和传输方向。会话中的剪贴板开关只能暂停或恢复已授权的方向。发现和唤醒操作不会自动增加设备权限。文件选择、拖入暂存、接收位置和重名处理由本体与扩展共同核对，重试时重新检查连接身份。
- `wake` 只允许本体在专用网络或域网络发送局域网唤醒包。Windows 会在主视图获准且收到首帧后检查本地邻居表。自动识别的网卡地址仅保存在本机，按主机、扩展、地址和端口区分。自动唤醒默认关闭，只有主动连接时的网络超时或不可达会触发一次。拒绝授权、主机忙或恢复旧标签页不会触发。
- `power` 需要双方单独授权、允许键鼠控制且当前主视图可用。仅支持 `sleep`、`restart`、`shutdown` 和携带原 `requestId` 的 `cancel`。倒计时期间两端均可取消。控制端的 `confirming` 表示最终确认已发出，`requested` 表示操作系统已收到请求。任一状态都不证明电脑已关机或重启。插件不得接受远端传入的命令行或强制关闭参数。
- `state.restoreReason` 仅在 `restorePending` 时有效，用于区分登录、网络、端口和待命服务等待状态。
- `state.networkCategories` 可按被控端的本地 IPv4 地址提供 `private`、`domain`、`public` 或 `null`。网络标识符留在本机。自动恢复要校验原网络和网卡，同一个地址可能属于不同网络。
- `approval.permissions` 仅包含双方支持且请求的权限。`approval.unattendedAvailable` 在 Windows 上要求待命服务和可信网络均就绪。Mac 需要本机明确允许本次可信共享。缺省时禁用无人值守。对端取消确认时发送错误码 `peerCancelled`，等待超时发送 `approval_timeout`。确认过程中任一方退出应及时关闭另一方的提示，双方授权完成前禁止传输媒体或输入。
- `focus` 中的 `visible` 与 `active` 分别表示画面可见和允许前台交互。切换标签、最小化或失焦时降低资源消耗，停止双向剪贴板同步。恢复时只以当前值建立基线。不可见或暂停时停止音频采集与转发。播放器重建或从静音恢复后，在第一包 Opus 前重新通知本体音频状态。
- 用户暂停共享与网络暂时中断需要不同提示。网络恢复期间使用 `pause` 的 `recovering: true`。两种状态下都禁止输入。用户主动停止后不得继续尝试自动连接。
- 被控端可通过 `state.standbyUpdate` 提示本机服务需要更新。必须由用户在本机发起，等待系统管理员确认。服务不会代用户登录或解锁。扩展更新可使用[签名增量包](../../rust/app/src/plugins/package/delta.rs)，只接受精确匹配且已启用的原生基包，还原完整包后仍需经过正常校验与权限复核。
- 实现和回归入口见[桌面会话](../../rust/app/src/sunshine/native.rs)、[窗口活动检测](../../rust/app/src/sunshine/native/activity.rs)与[签名包验证](../../rust/app/src/plugins/package/native.rs)。修改契约后运行 `npm run generate:plugin-contract` 和 `npm run check:plugin-contract`。
