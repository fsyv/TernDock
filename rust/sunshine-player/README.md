# Windows 基地版 Sunshine

在主机页展开“新建主机”旁的箭头，选择 **Sunshine 远程桌面**。填写主机地址，按需设置分辨率和帧率。自定义端口填 Sunshine 的基础端口，默认 47989。保存后双击主机，首次连接时把 TernDock 显示的 PIN 填进基地版 Sunshine 的配对页面。

- 默认打开主机的 Desktop 或“桌面”。如果主机正在运行其他应用，TernDock 会提示处理，不会替你终止远端应用。
- 每台主机分别保存画质、打开方式、输入、声音、显示器和重连偏好。新建两条主机记录可分别用于办公和游戏。不同记录允许各自打开独立窗口。
- F8 打开会话菜单，F11 切换全屏，Ctrl + Alt + Shift 释放键鼠。截图保存在 Windows 图片目录的 TernDock 子目录。
- 如果更换了主机或重装了服务端，先核对地址，再在主机编辑页选择“忘记配对”并重新配对。配对私钥经 Windows DPAPI 保护，保存在当前 Windows 用户的应用数据目录，不随主机配置同步。

## 同时使用 RDP 和 Sunshine

锁屏、解锁或从 RDP 切回本机桌面时，Sunshine 可能会短暂中断。开启自动重连后，保持标签页打开即可。播放器会核对当前应用和屏幕布局，等待显示器恢复。已经出过画面的桌面还会等待主机恢复采集和编码。如果主机正在运行其他应用，播放器会停止恢复，不会替你关闭应用。遇到显示器相关的 503 无需重新配对。

锁屏一段时间后如果画面变黑，先在远端画面内移动鼠标。播放器会在画面仍然全黑时再请求一次关键帧。只有确认桌面没有响应时才使用“重建桌面串流”，这会断开该主机上的其他 Sunshine 串流。

选择自动屏幕、服务未固定输出、主机没有活动物理屏且 Zako 驱动就绪时，播放器会尝试临时虚拟副屏，仅对当前连接有效。指定屏幕和固定采集实例不会自动切换。若连接失败页提供“改用虚拟副屏”，点击后会重新核实驱动和实际采集目标，收到首帧后才为这台主机保存选择。TD 不会主动断开 RDP。

## 维护

主程序通过 `rust/app/src/sunshine.rs` 管理配对、窗口和播放器进程。每个会话独占一个播放器，窗口移动保留当前串流。WebView 负责界面，Windows 子窗口负责原生视频和输入。主进程通过匿名管道交换 JSON 消息，只把当前主机的加密配对数据传给播放器。

经主程序授权的 MCP 请求使用 `desktopRequest` 和 `desktopReply`，每次操作携带当前 `ready` 返回的 `desktopGeneration`。截图取自解码帧，在内存中编码为 PNG。键鼠和文本直接发往已连接的串流，不激活本机窗口或读写本机剪贴板。在该远端画面内手动操作时，播放器先释放自动化按住的键和鼠标按钮，再通知主程序中断自动化。切换显示器或重连后请重新截图。

## 打包和检查

从仓库根目录使用 Windows x64、PowerShell 7、MSVC、CMake、Git 及项目现有的 Node 和 Rust 工具链。设置 `VCPKG_ROOT`，安装 `openssl:x64-windows`。播放器脚本自动准备校验过的 FFmpeg 8.1.2 共享库。已有相同版本的 SDK 可设置 `DESKFERRY_FFMPEG_DIR` 指向包含 bin 和 include 的目录。Moonlight Common-C 的提交和补丁固定在 stream 组件中。

```powershell
pwsh -File rust/sunshine-player/scripts/build-player.ps1
$env:PATH = "$(Resolve-Path rust/sunshine-player/target/bundle);$env:PATH"
cargo test --manifest-path rust/desktop-media/Cargo.toml --locked --all-features --release --target x86_64-pc-windows-msvc
cargo test --manifest-path rust/sunshine-player/Cargo.toml --locked --workspace --release --target x86_64-pc-windows-msvc
node rust/check-sunshine-recovery.mjs
node --test --import tsx domain/sunshine.test.ts application/AppHandlers.sunshine.test.ts components/HostDetailsPanel.sunshine.test.tsx application/state/useSunshineSession.test.tsx
```

`check-sunshine-recovery.mjs` 使用隔离的本地双向 TLS 主机和临时证书检查实际播放器的请求顺序，需要 PATH 可用的 OpenSSL。测试端点在 RTSP 协商前返回错误，不验证实际串流。使用 `pwsh -File rust/sunshine-player/scripts/test-video.ps1` 可单独检查软硬解码、隐藏窗口的截图更新及画面呈现。

常规 Windows 打包入口 `npm run pack:rust:windows -- vX.Y.Z.R` 会构建并收录播放器、依赖 DLL 和许可证。指定 `TERNDOCK_CANDIDATE_DIR` 可以让本地验证包和正式包分开存放。安装验证脚本使用相同的环境变量。

## 比较串流流畅度

启动测试程序前，将 `TERNDOCK_SUNSHINE_BENCHMARK_DIR` 和 `TERNDOCK_NATIVE_DESKTOP_BENCHMARK_DIR` 指向已创建的绝对目录。播放器分别新建 `sunshine-进程号.jsonl` 和 `native-进程号.jsonl`，每秒写一行统计，最多 3600 行。默认关闭，不保存画面和输入。

相同场景下比较 `presentIntervals`（有效间隔数）、`presentP95Ms`、`presentMaxMs` 和 `presentStalls100Ms`（至少 100 毫秒的间隔数）。计时点是成功提交到交换链，无法据此断言显示器已经刷新。隐藏和遮挡会中断计时，跨统计周期的停顿在恢复时计一次。缺少有效间隔时为 `null`。比较整段时按实际时长换算每分钟停顿次数，取全程最长间隔，不将逐秒 P95 平均为全程 P95。
