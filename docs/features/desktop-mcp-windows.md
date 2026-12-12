# 通过 Codex 操作 TernDock 远程桌面

先在 TernDock 中连接测试机。顶部控制面板和「设置 → AI → 外部 MCP」共用同一个开关。

| 开启方式 | 当前运行期间 | 完全退出后再启动 |
| --- | --- | --- |
| 关闭 | 停止服务 | 保持关闭 |
| 本次开启 | 空闲、最小化和切换标签都保持开启 | 关闭 |
| 始终开启 | 保持开启 | 自动开启 |

窗口隐藏到托盘时，TernDock 仍在运行。两种开启方式可以随时互切，已有连接继续使用当前端口和令牌。AI 打开的终端有独立的空闲超时。应用锁、权限模式和操作审批继续有效。

## 配置桌面专用入口

Windows 默认安装位置可在 PowerShell 执行以下命令。只需注册一次。已有同名配置时，先用 `codex mcp get terndock` 核对路径。

```powershell
codex mcp add terndock -- "$env:LOCALAPPDATA\Programs\TernDock\terndock.exe" --desktop-mcp-stdio "$env:APPDATA\app.terndock.desktop\external-mcp\discovery.json"
```

Codex 只保存程序路径和发现文件路径。使用本机通道即可，无需开放 HTTP 端口。注册后用新会话加载工具。即使 TD 暂未启动，Codex 也能发现工具，连接恢复后可重新查询。

可直接告诉 Codex「通过 terndock 查看已连接的测试机，确认测试程序的状态。请保持我本机的窗口和鼠标不动。」有相同地址的多个会话时，指明主机名称和协议。

1. `get_environment` 列出当前可见且已连接的 RDP、VNC 和 Sunshine 会话。
2. `remote_desktop_read_screen` 读取指定 `sessionId` 的远端画面。画面可能含敏感内容，发送给 AI 前请留意屏幕上打开的内容。
3. `remote_desktop_act` 在同一个连接上操作远端并按需回传画面。坐标以整幅远端画面的 0 到 1000 表示。连接改变、操作超时或返回结果不确定时，重新查看画面再决定下一步，避免重复输入。

桌面专用入口仅提供这三个工具。关闭外部 MCP 后，已经注册的工具仍会出现在 Codex 中，无法再读取或控制远程桌面。可用 `codex mcp remove terndock` 取消注册。
