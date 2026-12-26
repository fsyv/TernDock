# TernDock Windows 维护指南

本文记录同步 Netcatty 后最容易影响现有用户的代码边界。Windows 客户端采用 Tauri、WebView2 和独立的 Sunshine 播放器。桌面入口位于 `rust/app/`，共享运行资源位于 `runtime/`。`test-support/` 仅供测试使用。运行 `npm run check:desktop-boundaries` 检查运行代码是否误用测试模块或引入已移除的桌面依赖。

## 回归风险和测试入口

| 风险 | 原因与处理 | 回归依据 |
| --- | --- | --- |
| 高 · 单屏操作可能读到其他屏幕 | RDP 只裁剪了界面显示，采集端仍能读完整画布。现在采集和输入共享可见区域，切屏时注销旧截图提供者。 | [截图与输入](../components/remoteDesktop/rdpPointer.dom.test.tsx)、[切屏期间的异步请求](../components/remoteDesktop/useRemoteDesktopSnapshotProvider.dom.test.tsx) |
| 高 · Sunshine 快速重连可能复用失败进程 | 播放器已上报终态错误，但进程还没退出。现在先标记失效，再通知界面，并校验进程身份。独立窗口重新连接时使用已确认的配置。 | [播放器状态测试](../rust/app/src/sunshine.rs)、[会话测试](../application/state/useSunshineSession.test.tsx) |
| 中 · SFTP 默认列配置在运行时找不到 | 默认参数引用了未导入的常量，前端打包未检查未声明符号。补齐导入并增加独立引用检查。 | [列显示测试](../components/sftp/sftpColumnVisibility.test.ts)、[引用检查](../scripts/check-references.mjs) |
| 中 · 同步上游后会话字段容易遗漏 | 两套会话恢复逻辑平行维护字段，且逐个扫描会话查找 ID。合并白名单，按 ID 和工作区建立索引，分别保留两种恢复语义。 | [共享快照测试](../domain/sessionSnapshot.test.ts)、[启动恢复](../domain/sessionRestore.test.ts)、[撤销关闭](../domain/closedTabHistory.test.ts) |
| 中 · 打包时可能混用新旧依赖 | 仅检查主程序存在无法识别换版或 DLL 内容变化。增加来源、版本和内容检查，隔离本次生成的播放器文件。 | [Windows 依赖回归](../scripts/prepare-rust-windows-resources.test.mjs) |

## 改动应该放在哪里

| 改动 | 入口 | 需要保持的行为 |
| --- | --- | --- |
| 新增主机协议 | [连接模型](../domain/models/connection.ts) 和 [协议判断](../domain/pluginConnection.ts) | 内置协议从 `BUILT_IN_HOST_PROTOCOLS` 推导。插件继续校验提供方 ID。 |
| 需要保留的会话字段 | [会话快照](../domain/sessionSnapshot.ts) | 在同一处声明类型和运行时校验，覆盖[重启和重新打开标签](../domain/sessionSnapshot.test.ts)两条路径。排除临时凭据、启动脚本和连接复用指针。 |
| 重启或撤销关闭 | [启动恢复](../domain/sessionRestore.ts) 和 [已关闭标签](../domain/closedTabHistory.ts) | 重启后保持断开。撤销关闭生成新会话 ID。工作区只引用仍有效的成员，保留合法空工作区和分屏比例。 |
| 新窗口 | [窗口路由](../application/windowRoute.ts) 和 [应用入口](../index.tsx) | 明确是否参与设置同步、系统快捷键和启动流程。只有主窗口拥有完整的外部 MCP 会话列表。 |
| RDP 和 VNC 多屏 | [远程桌面面板](../components/remoteDesktop/RemoteDesktopPane.tsx) 和 [截图生命周期](../components/remoteDesktop/useRemoteDesktopSnapshotProvider.ts) | 截图、录屏、指针和框选必须使用同一块可见区域。切屏时释放按键、取消旧选区、清除旧截图，拒绝未完成的旧屏请求。 |
| Sunshine 配置和重连 | [会话状态](../application/state/useSunshineSession.ts) 和 [播放器管理](../rust/app/src/sunshine.rs) | 按主机保留已确认的设置。临时重连可继续用当前播放器，终态错误后立即重试必须使用新实例。旧进程迟到的事件不能改变新实例状态。 |
| Windows 打包资源 | [客户端依赖](../scripts/prepare-rust-windows-resources.mjs) 和 [播放器打包](../rust/sunshine-player/scripts/build-player.ps1) | 校验 Mosh、ET 的版本、来源及目录内容。无校验记录的本机自备客户端仅供本地离线复用。播放器按本次清单生成，旧文件保留在打包目录外。 |

## Netcatty v1.2.4 同步范围

本次以 [v1.2.4](https://github.com/binaricat/Netcatty/releases/tag/v1.2.4) 的 `de311c138` 为目标，从共同祖先 `19c7668bd` 开始审查。候选版本为 `v1.2.4.1`。按[发布流程](windows-release.md)保留合并提交，并在打包时由标签生成实际版本号。

保留 TernDock 的原生插件契约、用户授权的 MCP 会话范围和剪贴板锁定行为。上游 Electron 入口、依赖、赞助配置和发布工作流均不引入。新版 React 插件渲染器、外部 MCP 终端归属调整和阿拉伯语界面需要分别适配原生宿主。

IronRDP 的新补丁排在 TernDock 的剪贴板和动态缩放修复之后。发布前必须重新生成 WASM 和对应 JS，核对产物清单并验证远程登录和服务器重定向。仅合并补丁不会更新运行时。

| 顺序 | 范围 | 复核重点 |
| --- | --- | --- |
| 1 | 日常交互 | 已先行移植终端侧栏开关、脚本提示位置、RDP 指针缩放和拖动窗口。确认关闭自动展开后显式打开文件仍有效，跨屏时指针热点准确，拖选不中断。 |
| 2 | SSH 和 SFTP | 对照 Tauri 和 Rust 实现，核对临时登录后打开文件、断线时目录请求超时和重连、覆盖文件保留属主和组。 |
| 3 | RDP 依赖 | 比对 IronRDP 的登录消息与服务器重定向补丁，保留本地剪贴板和调整分辨率时的画面修复。同步补丁、构建脚本和产物。 |
| 4 | 主机库和同步 | 评估 OpenSSH 配置导出。单独复核同步基线、备份恢复和已删除会话，避免旧数据覆盖本机改动。 |
| 5 | 插件和集成 | 分开审查普通插件 SDK、TD 原生扩展和 MCP 会话。检查自动合并的依赖、桥接、安装包资源与工作流，防止重新引入 Electron。 |

## 每次同步上游后的检查

1. 审查上游对协议字段、窗口入口、桥接接口和依赖清单的修改。Windows 发布标签的前三段跟随上游正式版，第四段在切换上游版本后从 1 重新计数。
2. 先运行下表中与改动相关的检查。涉及前端和 Rust 通信时，还需要运行使用独立配置目录的客户端测试。
3. 变更协议或窗口时，增加行为测试。对异步流程显式等待完成条件，避免依赖 Windows 调度器恰好在固定的几毫秒内唤醒。路径从文件 URL 转换时使用 `fileURLToPath`。
4. 发布前按 [Windows 发布流程](windows-release.md) 验证安装包。工作流的 `-InstallerOnly` 检查安装内容和注册信息。启动、交互和更新验证需在 Windows 桌面单独执行。

| 命令 | 覆盖范围 |
| --- | --- |
| `npm run lint` | 项目 ESLint 配置覆盖的源码 |
| `npm run check:references` | 检查非测试 TypeScript 的未声明名称、缺失模块和导出、类型被误用为运行时值。完整诊断由下方命令覆盖。 |
| `npm run check:types` | 先生成工作区声明，再检查产品代码和测试。CI 对所有诊断报错，合并上游时保持通过。 |
| `npm run test:desktop` | Windows 客户端的会话、窗口、远程桌面、外部 MCP、语言包和打包脚本回归。用 `npm run test:desktop -- --list` 查看文件列表。 |
| `npm test` | 包含上游兼容性、插件及脚本测试。部分用例需要 POSIX shell、PTY 或创建符号链接的权限。保留 Ubuntu 全量测试。 |
| `npm run build:rust:frontend` | 构建 WebView 前端及插件、命令补全资源 |

### Windows 客户端验收

入口为 [check-windows-terminal.mjs](../rust/check-windows-terminal.mjs)。`NETCATTY_TEST_EXECUTABLE` 指向当前构建的客户端。SSH 和 RDP 场景依赖已配置相应服务的隔离 Linux 容器，分别由 `NETCATTY_SFTP_FIXTURE`、`NETCATTY_RDP_FIXTURE` 指定。

- `--vnc-multi-only` 验证两块 4K 屏的显示、拖动、局部截图、布局变化和重新打开。
- `--ssh-ubuntu-only` 验证 OpenSSH、终端尺寸、中文输入输出、SFTP 连接复用和 MCP 命令执行。
- `--external-mcp-rdp-only` 验证 xrdp 屏幕和输入、MCP 作用域，以及切回 RDP 后仍有效的 Sunshine 配对请求。默认使用本地模拟配对服务。实际串流、硬件解码、USB 和虚拟显示器仍需实机验证。

### Windows 更新和桌面控制回归

- 同步上游后先构建工作区类型声明，再运行引用检查。Fig 命令补全资源由独立模块生成。
- 运行 `node --test scripts/windows-release.test.mjs` 检查第四段版本号及更新包签名。发布前检查安装包、更新清单与签名使用同一份文件。保留上游前三段，第四段只用于本项目修订。
- 用 `node rust/check-sunshine-recovery.mjs` 检查播放器的恢复路径，可将 `TERNDOCK_STREAM_EXE` 指向安装目录内的播放器。区分只读状态探测与会改变桌面的启动请求，后者超时后不得盲目重放。
- 依次检查[桌面 MCP 的隔离与实机测试](features/desktop-mcp-windows.md)。在显示器切换、隐私锁和重连后验证旧截图不能继续用于坐标输入。
