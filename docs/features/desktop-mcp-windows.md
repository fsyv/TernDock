# 通过 Codex 操作 TernDock 远程桌面

先在 TernDock 中连接测试机。顶部控制面板和「设置 → AI → 外部 MCP」共用同一个开关。

| 开启方式 | 当前运行期间 | 完全退出后再启动 |
| --- | --- | --- |
| 关闭 | 停止服务 | 保持关闭 |
| 本次开启 | 空闲、最小化和切换标签都保持开启 | 关闭 |
| 始终开启 | 保持开启 | 自动开启 |

窗口隐藏到托盘时，TernDock 仍在运行。两种开启方式可以随时互切，已有连接继续使用当前端口和令牌。AI 打开的终端有独立的空闲超时。应用锁、权限模式和操作审批继续有效。

## 配置桌面专用入口

Windows 在 PowerShell 中从当前用户的安装记录读取程序路径。已有同名配置时，先用 `codex mcp get terndock` 核对路径。安装目录改变后，请重新注册。

```powershell
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\TernDock'
$dir = (Get-ItemPropertyValue -LiteralPath $key -Name InstallLocation -ErrorAction Stop).Trim('"')
$exe = Join-Path $dir 'terndock.exe'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw '找不到 TernDock，请检查安装路径。' }
codex mcp add terndock -- $exe --desktop-mcp-stdio "$env:APPDATA\app.terndock.desktop\external-mcp\discovery.json"
```

Codex 只保存程序路径和发现文件路径。使用本机通道即可，无需开放 HTTP 端口。注册后用新会话加载工具。若仍提示 `Transport closed`，核对配置中的程序路径是否存在并重启 Codex。若提示开启外部 MCP，检查 TD 开关。若主机列表为空，检查远程桌面是否已在 TD 内连通。即使 TD 暂未启动，Codex 也能发现工具，连接恢复后可重新查询。

可直接告诉 Codex「通过 terndock 查看已连接的测试机，确认测试程序的状态。请保持我本机的窗口和鼠标不动。」有相同地址的多个会话时，指明主机名称和协议。

1. `get_environment` 列出当前可见且已连接的 RDP、VNC 和 Sunshine 会话。
2. `remote_desktop_read_screen` 读取指定 `sessionId` 的远端画面。画面可能含敏感内容，发送给 AI 前请留意屏幕上打开的内容。
3. `remote_desktop_act` 在同一个连接上操作远端并按需回传画面。坐标以整幅远端画面的 0 到 1000 表示。连接改变、操作超时或返回结果不确定时，重新查看画面再决定下一步，避免重复输入。

桌面专用入口仅提供这三个工具。关闭外部 MCP 后，已经注册的工具仍会出现在 Codex 中，无法再读取或控制远程桌面。可用 `codex mcp remove terndock` 取消注册。

## 多台测试机并行工作

在同一个 Codex 连接里，可以同时读取 A、B 两台测试机，核对画面后分别执行操作。A 等待审批时，B 可以继续读屏或操作。桌面专用入口最多同时处理 8 个请求。对同一个会话，请等待上一个请求结束。遇到 `Desktop busy` 时，该批输入没有排队。

每个会话独立记录最近一次成功读屏的连接标识、截图标识和时间，最长保留两分钟。每批操作会消耗对应记录，成功返回的新画面可用于下一次操作。刷新主机列表不影响仍在连接的会话。断开重连、服务令牌轮换、取消、读屏失败或不要求操作后截图时，请重新读屏。

TD 会在审批前及实际执行时核对截图标识。切换显示器、打开隐私锁或截图缓存淘汰可能使旧画面失效。收到 `SCREEN_CHANGED` 时，先调用 `remote_desktop_read_screen` 确认当前界面，再按新画面确定坐标。

如果 Codex 超时或取消，TD 会停止等待并中止对应的本地 HTTP 请求。已送到远端的鼠标点击和按键无法撤销。先查看远端现状，确认应用实际执行到哪一步，再决定下一步。若操作回执中带 `captureError`，请单独刷新画面，避免重复执行已完成的命令。

可用 `node rust/check-desktop-stdio.mjs <terndock.exe 的路径>` 在临时目录启动隔离测试，覆盖同一个 stdio 客户端的并行会话、阻塞请求取消、令牌轮换和重连。该测试使用本地模拟服务，不会连接已保存的测试机。

## 在已连接的测试机上复核

脚本优先使用环境变量 `TERNDOCK_INSTALLED_EXE`，否则读取当前用户的安装目录。保持 TD 连接并开启外部 MCP，在 Windows 仓库根目录运行 `node rust/check-desktop-live.mjs sunshine <主机地址> 75`。也可以将协议替换为 `rdp` 或 `vnc`。同一协议和地址必须恰好匹配一个已连接的会话。默认只读屏，追加 `--verify-wait` 可验证重新列出会话后能否执行一次等待并读回新截图。等待也需要操作权限，遵循现有的审批和隐私锁设置。

同时连接同一台测试机的 RDP 和 Sunshine 后，可用 `node rust/check-desktop-live.mjs rdp+sunshine <主机地址> 125 --verify-wait`。脚本在同一条 stdio 连接上并行读屏，重新列出会话，再并行等待并检查回执。两路连接必须不同，操作前后的会话、协议和连接必须各自匹配。输出的变化次数按整组计，只要一幅画面发生变化就加一。

脚本每隔约五秒取样，最长 43200 秒。持续五分钟以上时每分钟输出一次统计。调用失败、系统时间回退或采样间隔达到一分钟时停止并报错。输出包括读屏耗时、画面尺寸、连接变化和失败阶段，不保存截图、凭据或会话标识。静止桌面的画面变化数可能为零。此检查不能代替键鼠输入和断线恢复验证。

## 在隔离的 Ubuntu 容器中测试

按 [Windows 串流测试说明](sunshine-windows.md) 准备带 xrdp 和 OpenSSH 的容器与调试程序。以下参数只能与 `node rust/check-windows-terminal.mjs --external-mcp-rdp-only` 一起用于隔离数据目录。

- `--protocol-cycles=50` 每轮都新建 SSH、复用连接读写 SFTP、登录 RDP、拖选并在远端核对选区。每十轮切断一次 RDP 转发连接，验证同一标签页内重连和拖选。单独加 `--rdp-drop` 可以只验证一次断线。
- `--mcp-live-scope --mcp-drop` 使用实际发布的会话列表，先读取 RDP 画面，再断开转发。检查旧桌面不可访问，重连后标签不变、连接和截图标识更新。可加 `--rdp-copy-window` 验证另开窗口及关闭后的权限回收。
- `--protocol-cycles=12 --cycle-resources` 在每轮关闭 RDP 后记录原生进程的私有内存、线程和句柄数，以及 WebView 的文档、节点、事件监听器与堆内存。该模式在采样前显式回收 JavaScript 垃圾，适合排查关闭后仍保留的资源。测正常运行时的延迟和内存峰值时去掉 `--cycle-resources`。
- `--rdp-fullscreen --rdp-pixel-check` 对照解码画布及 WebView 合成图中的文字边缘，再缩小一个物理像素验证对齐。只在隔离的 xrdp 测试桌面使用。
- `--protocol-soak=28800` 保持同一组 SSH、SFTP 和 RDP 连接八小时。TD 调试窗口最小化后，约每半分钟核对一次终端序号、文件内容以及 MCP 改变和还原 xterm 背景后的截图颜色。每轮操作前后检查调试程序的原生窗口是否最小化。切断运行测试程序的 Windows 登录会话可能改变窗口状态，请保持该会话在线。遇到断连、画面不符、窗口恢复或采样中断即停止。
