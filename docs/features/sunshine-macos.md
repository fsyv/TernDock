# TernDock 的 macOS Sunshine 客户端

在主机页选择「Sunshine 远程桌面」，填写地址与基础端口（默认 47989）。主机需要允许配对并提供唯一的「桌面」或 Desktop 应用。双击主机后，在基地版管理页输入标签页显示的 PIN。配对后再次双击会尝试直接进入桌面。主机正在运行其他应用时，TernDock 会提示用户处理，不会结束对方的应用。

首次连接可能需要 macOS 的本地网络和钥匙串授权。配对身份用应用的钥匙串密钥加密，密文位于当前配置目录的 `sunshine/<主机 ID 摘要>/pair.keychain`。不导入 Windows 的 DPAPI 私钥。更换主机或服务端证书后，先核对地址，再忘记配对并重新配对。

实测基地版的设备通知会列出多个请求。请在标有 TernDock 的最新请求中输入当前 PIN，点击该行的「配对」。客户端等待 120 秒，测试主机的通知会保留 5 分钟。客户端超时后旧通知仍可见，需要重新发起并核对新请求。通过 RDP 配对时，先收起可能遮住输入格的系统托盘。

### 无头主机

开启自动重连、选择默认输出、未固定采集源、没有指定返回屏幕且主机空闲或正在运行同一桌面时，Mac 会查询已配对主机的显示器列表。只有列表完整、为空且基地版报告虚拟显示器驱动就绪时，才请求临时虚拟屏。沿用已配置的串流尺寸和刷新率，不写入新的主机偏好。屏幕寿命由主机管理，客户端不安装驱动、不结束其他应用。

在开放临时屏的图像、音频、剪贴板和操作之前，客户端核对采集目标与实际活动屏幕。如果列表因缓存仍为空，须由两次实时查询确认同一块主虚拟屏。列表不完整、仅有停用的设备、驱动未就绪或查询失败均不能触发自动创建，普通连接仍沿用默认路径。若已经申请临时屏而主机延迟处理，重试须先找到唯一、稳定且活动的基地版虚拟屏，再按设备 ID 核对真实采集源。无法确认时停止恢复。

排查黑屏时先结束本次 RDP 连接，再单独双击 Sunshine。分别检查「管理屏幕」的实际采集源、性能面板和 MCP 解码帧。收到 H.264 数据或显示帧率并不证明视频中有桌面内容。未经确认不要盲发按键，也不要用全局停止串流来回收虚拟屏。

## 当前实现及限制

- 共用 [Foundation Sunshine 协议](../../rust/sunshine-player/crates/sunshine)、固定版本的 [Moonlight Common-C 传输层](../../rust/sunshine-player/crates/stream) 和 Windows 的按键及坐标校验。Mac 不调用外部 Moonlight 应用。传输层包含进程级状态，当前同一进程只运行一路串流。
- [macOS 播放器](../../rust/app/src/sunshine/macos.rs) 调用 [VideoToolbox 和 AVFoundation](../../rust/sunshine-player/crates/stream/native/macos.m)。选择自动或 H.264，使用 SDR 4:2:0。系统决定硬件加速是否实际生效。已解码的帧经 AVSampleBufferDisplayLayer 显示，保留最新帧供本会话截图。没有单独的 Metal 渲染器。音频使用 48 kHz 双声道 Opus，限制音频队列积压。需实机验证音画同步、持续帧率、窗口遮挡与跨屏恢复。
- 可按主机保存分辨率、帧率、码率、显示器及输入偏好。更改视频模式或采集目标会重连。首次进入桌面要求收到可解码画面。中断时按设置尝试恢复，重新核对主机身份、桌面应用和固定输出。连续短时失败有次数限制。关闭会话、重新载入主界面或应用锁定会结束本地串流。
- 点击画面后接管键鼠、转发中文组合输入。F8 打开设置，F11 切换全屏，Ctrl + Option + Shift 释放输入。鼠标锁定、系统保留快捷键和标准映射手柄受 WKWebView 及系统支持限制。当前仅转发第一个标准手柄，不支持振动、麦克风、USB 映射、HEVC、AV1、HDR 或 4:4:4。
- 勾选剪贴板同步时，点击画面后记录本机文本摘要，仅对后续更改做文本同步。发送上限为 31,990 字节。失焦和仅观看时暂停同步。手动截图保存到图片目录下的 TernDock 文件夹。
- 指定显示器要求主机返回稳定设备标识，连接后核对真实采集目标。创建虚拟副屏需要基地版的显示器扩展、驱动和可确认的原始布局。已有可唯一识别的虚拟副屏时尝试复用。返回默认屏幕时优先指定原主屏，虚拟屏回收由主机决定。无法验证目标时停止串流。并行独立扩展屏仍限 Windows 版本。
- [外部 MCP](../../rust/app/src/external_mcp/screen.rs) 使用已授权会话的解码帧和 Moonlight 输入通道。仅观看阻断远端输入，AI 隐私锁控制读屏。切屏或重连后先重新读屏。最小化后不依赖本地屏幕截图或模拟系统鼠标。后台帧刷新、连续操作和恢复仍需远端实测。

## 验证记录与复现

在 M4 Pro 上使用 macOS 本机目标执行以下测试。先按 [macOS 开发指南](../macos-development.md) 准备工具、客户端资源与静态 OpenSSL。构建时沿用 [第三方软件说明](../../rust/sunshine-player/THIRD_PARTY_NOTICES.md) 中固定的 Moonlight 版本和本地补丁。

```sh
target="$(rustc -vV | awk '/^host:/ { print $2 }')"
cargo test --locked --target "$target" --manifest-path rust/sunshine-player/Cargo.toml \
  -p deskferry-sunshine --test mock_foundation
cargo test --locked --target "$target" --manifest-path rust/sunshine-player/Cargo.toml \
  -p deskferry-stream --lib macos_ -- --include-ignored --nocapture
cargo test --locked --target "$target" --manifest-path rust/app/Cargo.toml sunshine::
node --test --import tsx domain/sunshineWebInput.test.ts components/sunshine/useSunshineWebInput.dom.test.tsx
```

- 本地测试端点的 17 项协议测试通过，覆盖 PIN、证书固定、双向 TLS、桌面启动、恢复及显示器回读。测试端点模拟主机控制面，没有实际 RTSP 视频源。
- 媒体测试使用 FFmpeg 的 libx264 生成 320 × 240 红、黑、蓝连续帧。实际硬解和软解各自读回三帧 PNG，解码为 RGB 后逐帧检查目标颜色覆盖率至少为 99%。向本机音频引擎提交 Opus 静音包。该测试不判断听感、原生窗口展示或端到端延迟。
- 前端测试覆盖 Retina 留黑区域、拖拽边缘、按键与手柄映射、中文组合输入、失焦和仅观看。使用 DOM 测试环境，未接物理手柄。

获授权的基地版主机实测范围见 [本机安装验收](../macos-acceptance.md)。完整验收需从安装副本发起配对，重启后再次连接，核对真实音视频、手柄、鼠标与剪贴板。再执行实体屏及虚拟屏切换、独立窗口、全屏、最小化后的 MCP 读屏和输入、仅观看及隐私锁拒绝、断网重连及长时间稳定性检查。逐项记录主机版本、驱动、架构、分辨率和测试结果。
