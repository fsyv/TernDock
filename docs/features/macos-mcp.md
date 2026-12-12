# macOS 外部 MCP 的配置与验收

应用使用 Rust 宿主处理 stdio，沿用已连接的终端和远程桌面会话。使用前将 `TernDock.app` 安装到稳定路径。直接从只读镜像注册的路径在弹出镜像后会失效。

## 配置 Codex

在顶部控制面板或「设置 → AI → 外部 MCP」选择开启方式。「本次开启」持续到完整退出进程，「始终开启」会在重启后恢复。「关闭」停止服务。端口和令牌在两种开启方式间切换时保留。只在本机使用时，保持额外的 HTTP 监听关闭即可。

若只需操作远程桌面，使用桌面专用入口。默认安装到 `/Applications` 时，可用以下命令注册。先检查是否已有同名配置，按实际安装位置调整程序路径。

```sh
app="/Applications/TernDock.app"
discovery="$HOME/Library/Application Support/app.terndock.desktop/external-mcp/discovery.json"
codex mcp add terndock -- "$app/Contents/MacOS/terndock" --desktop-mcp-stdio "$discovery"
```

桌面专用入口只提供三个工具。即使应用尚未打开，客户端仍可发现工具，实际调用需要应用已开启服务并处于解锁状态。

1. 用 `get_environment` 列出已连接的图形会话，按协议及主机标签选取目标。
2. 用 `remote_desktop_read_screen` 读取指定 `sessionId` 的远程画面。
3. 紧接着用 `remote_desktop_act` 在同一个连接上输入。桌面专用入口在每次工具调用时都会消耗上一步的读屏凭证。若中途重新枚举会话，需先再次读屏。坐标以整幅画面的 0 到 1000 表示。断线重连、拒绝、超时或返回结果不确定时，重新读屏，先确认已发生的操作，避免重复输入。

需要 SSH、SFTP 或主机管理时，可在设置中使用完整外部 MCP 的 Codex 注册入口，或在上述命令中改用 `--external-mcp-stdio`。完整入口还会列出允许访问的本地终端和主机管理工具。启动客户端时要保证服务在运行，关闭服务或重新生成令牌后需重连。不要在客户端配置中粘贴发现文件内容。注销手动注册的入口可使用 `codex mcp remove terndock`。

## 权限和验证

观察模式禁止输入。确认模式会请求批准远程桌面读屏和输入。需要单独审批的高风险快捷键及终端命令仍须用户确认。仅观看时禁止控制，远程会话的 AI 隐私锁同时禁止读屏和控制。文本脱敏不会遮挡截图中的敏感内容。

macOS 在发现文件同一目录下保存 `activity.jsonl`，轮换时保留 `activity.previous.jsonl`。每个文件上限为 256 KiB，权限为 `0600`。可在应用退出后手动删除这两个文件。仅记录已鉴权的 `tools/call` 的结束时间（Unix 毫秒）、内置工具名、调用时的权限模式、耗时和协议状态。未识别的工具名统一记录为 `unknown`。不保存参数、主机、会话标识、截图、响应正文或错误文本。

`returned` 表示工具返回了响应，不能据此判断远程端是否执行成功。`rpcError`、`toolError` 和 `noResponse` 分别表示协议错误、工具标记错误和没有响应。后台写入采用有界队列，队列满、磁盘不可用、请求中断或进程退出时可能丢失记录。写日志失败不触发操作重试。

先在安装副本上验证 stdio 离线行为，再由用户在隔离的测试配置中开启服务，核对本机鉴权、工具清单和会话枚举。

```sh
node scripts/check-macos-mcp.mjs "$app"
node scripts/check-macos-mcp.mjs "$app" --live "$discovery"
```

上述两种调用只输出验证结果和会话数量，不打印令牌、会话名称或地址。它们不会注册客户端、打开新连接到远端、读屏、执行命令或发送键鼠事件。

在获授权的已连接测试会话上，可额外检查一帧实际画面。将 `TEST_HOST` 设为会话中的主机地址，协议可选 `sunshine`、`rdp`、`vnc`。

```sh
node scripts/check-macos-mcp.mjs "$app" --live "$discovery" --frame sunshine "$TEST_HOST"
```

此选项要求协议与主机地址只匹配一个已连接的桌面。通过桌面专用 MCP 请求一次完整画面，遵循原有审批和隐私锁。在内存中用 FFmpeg 将 JPEG 或 PNG 缩采样到 256 × 144 灰度图，只输出协议、原始尺寸和灰度极值，不落盘、不发送输入。全黑样本会使检查失败。黑色背景、锁屏和静止画面都可能有特殊的灰度分布，仍需人工核对画面内容和实际采集目标。非黑帧无法证明连接可交互或视频流畅。

完成 `npm run smoke:rust:macos` 后，可在独立的调试包中验证 MCP 启停。以下命令只接受 `app.terndock.smoke`，创建非持久化的 WKWebView，使用前端存储适配器预置观察模式。脚本验证 React 启动时已同步该权限、切换两种开启方式、最小化主窗口后两个 stdio 入口均无会话、拒绝重连、操作日志不包含请求内容，以及退出后发现文件已移除。这个步骤不会读取之前手动测试保留的 WebView 设置，也不验证持久设置能否跨进程恢复。

```sh
target="$(rustc -vV | awk '/^host:/ {print $2}')"
node scripts/check-macos-mcp.mjs "rust/app/target/$target/debug/bundle/macos/TernDock.app" --smoke
```

实机验收需另用获授权的测试主机，记录每个协议和操作系统版本。先验证拒绝操作及权限切换，再在远端测试文本框中输入，检查切换标签和最小化后的画面变化、本地指针与焦点、远端输入记录及重连后重新读屏。RDP/VNC 依赖所属窗口的实时 WebView，Sunshine 还依赖相应原生串流后端支持。离线检查和会话枚举均不能证明后台读屏或输入已经通过。

### 验证同一标签重连后的操作隔离

1. 保持两个独立的桌面专用 stdio 客户端。客户端 A 枚举并读取测试会话，保留原进程，不再调用任何工具。
2. 在同一个标签内选择「重新连接」。客户端 B 枚举并读屏，应确认 `sessionId` 未变且 `connectionId` 更新。如标签已关闭或新连接尚未恢复，不能判定此项通过。
3. 客户端 A 对原会话调用 `remote_desktop_act`，传入 `actions` 字符串 `[{"type":"wait","ms":100}]`，设置 `captureAfter` 为 `false`。该动作本身不产生键鼠输入。预期收到 `-32000`，提示连接已更换，需要重读。
4. 不读屏，再发送同一等待动作。应收到先读屏的错误。此时由 A 重读，确认可以取得新连接的有效画面。全程无需打印图像、凭据或会话标识。
