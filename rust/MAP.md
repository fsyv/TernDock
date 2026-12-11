# Netcatty Rust 迁移记录

完整迁移尚在进行。当前 Rust 分支已合入原版 `e9d1ac164`。项目采用 Tauri 和 WebView。当前发布判断见 [Windows x64 产品审查](#windows-x64-产品审查)，架构与上游同步方式见 [迁移决定](DECISIONS.md)。

| 能力 | 实现和证据 | 仍待完成 |
| --- | --- | --- |
| 桌面窗口 | Tauri 加载原版前端，Windows 上启动主窗口、打开独立设置窗口并退出。原版“复制标签页到新窗口”打开独立会话窗口。Windows 通过该菜单复制真实 RDP 连接，新窗口自行确认远端证书并登录，接受键盘输入后独立关闭，原标签仍在主窗口中。Linux 在原版菜单中复制本地 Bash 并独立关闭副本 | 原版窗口行为全量核对、工作区分离窗口、文件拖放、更新与系统集成 |
| 系统托盘 | 关闭到托盘和图标可见性接入 Rust，保留原版托盘面板以及 Linux 原生菜单。Windows 测试向应用自己的托盘窗口发送原生通知，打开原版面板、点击会话条目并核对主窗口收到的动作，再验证主窗口恢复。Windows 和 Linux 均验证关闭主窗口后应用继续运行，图标隐藏时再次启动会恢复同一主窗口。面板位置覆盖顶部、底部及高 DPI 副屏。App Lock 锁定时托盘数据会清空 | Windows 从系统托盘实际点击、Linux 系统菜单交互、macOS Dock 菜单和全屏恢复 |
| 登录时启动 | 原版设置读取 Windows 的当前用户启动项及系统批准状态。隔离注册表用例覆盖含中文和空格的路径、系统禁用、重新启用以及其他启动项的保留。Windows 从调试 NSIS 提取的程序和 Linux WebKitGTK 均验证了后台启动、第二次后台启动不弹窗及恢复窗口。Windows 确认原版渲染器完成加载仍保持后台，临时托盘图标在首次恢复后按设置消失。macOS 使用 Service Management 的主应用登录项及系统发出的登录事件，ARM64 和 Intel 绑定均通过类型检查。Linux 的系统登录选项沿用原版的不可用状态 | Windows 安装版实际登录及卸载钩子执行，macOS 已签名安装版在系统设置中注册、授权和登录验收 |
| 全局窗口快捷键 | 原版快捷键设置接入 Rust 的原生注册，保留默认组合键和录制的按键符号，窗口切换继续发出原版输入焦点恢复事件。Windows 和 Linux X11 的键盘事件验证了隐藏、恢复、最小化后重新聚焦和取消注册。Windows 另验证了焦点在设置窗口时切回主窗口、无效组合键替换和另一进程占用快捷键。macOS 全屏时延后执行隐藏，并允许在恢复窗口时取消该请求 | 三平台安装版、macOS 全屏 Space、Linux Wayland 验收 |
| 独立编辑器 | Windows WebView2 和 Linux WebKitGTK 通过原版双栏文件面板打开本地文件并分离 Monaco。测试验证了原版编辑器按钮保存中文、源窗口与编辑器窗口取消关闭、带未保存内容停靠、再次分离，以及通过关闭弹窗保存并关闭。三次保存均核对了实际文件字节。原版窗口与前端回归共通过 29 项 | 多源窗口并发、渲染器崩溃恢复及 macOS 验收 |
| 远程外部编辑器 | Windows 可检测 Zed、VS Code、Cursor 和 Windsurf。原版 SFTP 设置可选择直接 OpenSSH，并从远程文件右键菜单启动测试编辑器。四款编辑器的检测结果与六次原生调用的参数均和原版匹配。默认的 `*.netcatty` 模式经过 Windows OpenSSH 和 SFTP 验证，覆盖活动会话复用、断开后重连、命令输出与错误输出、实际文件字节、本地和远程端口转发、拒绝未注册主机以及退出时清理。原版 SSH 终端弹出 OSC 外部编辑器确认，验证了拒绝时没有启动进程以及仅允许本次后打开 Unicode 路径。隔离 OpenSSH 配置的规则顺序及移除结果与原版一致。`rust-anything` 比对了 243 个路径样本、67 个补充路径样本和 165 个配置样本 | 第三方编辑器连接远程主机的实机验收和正式 Windows 安装版验收 |
| 本地文件和目录打开 | 原版传输目标定位和系统默认程序入口接入 Rust 后端。Linux WebKitGTK 在隔离配置中使用测试用系统启动器，核对带中文与空格的文件和目录路径，以及空路径与不存在路径的错误结果 | 原版菜单到真实文件管理器和默认程序的三平台验收 |
| 网页链接 | 原版外部链接优先交给系统浏览器，启动失败时打开使用独立浏览数据的 Tauri 窗口。Linux 从应用页面点击新窗口链接，并使用回环网站和测试用系统启动器验证了跳转、子窗口 Cookie、网页无法调用应用命令、手动关闭及初始页面加载失败时清理。Windows WebView2 验证了应用元数据及拒绝文件 URL | Windows 与 macOS 的系统浏览器及回退窗口验收、macOS 14 以下的浏览会话持久化 |
| 内嵌主机浏览器 | 原版面板调用 Rust 创建原生子 WebView。Windows WebView2 和 Linux WebKitGTK 连接回环网页，验证等待打开的链接、标题、重定向、前进后退、标签页切换与排序和关闭。网页无法调用桌面命令，不同主机不共享 Cookie。Linux 从原版终端工具栏打开面板，通过地址栏加载网页，通过新标签按钮添加标签，还用实际鼠标点击子视图内的链接打开新标签。两平台的 SSH 浏览测试覆盖主机密钥拒绝与接受、连接断开和重试、独立面板的会话隔离、跳板及远端域名解析。代理断开期间，本地对照端口未收到网页请求。地址处理经 `rust-anything` 匹配 67 个录制样本和两轮补充样本，原版面板逻辑的 20 项测试通过 | SSH 主机菜单完整流程、安装版的 HTTPS 自签名证书、覆盖层快照与站点图标、键盘快捷键、macOS SSH 浏览以及三平台安装版验收 |
| 主机浏览器下载 | Windows WebView2 和 Linux WebKitGTK 利用网页的 HttpOnly Cookie 下载文件，核对实际进度和字节。历史按主机保存，保留原版另存为、打开位置、移除及清理操作。测试验证同名文件及传输途中出现的文件均被保留、原生另存为、显式取消和关闭面板时停止传输。Windows 安装版和 Linux 都验证内联 PDF 进入下载面板。原版文件名提取逻辑经 `rust-anything` 匹配 64 个录制样本和 83 个补充样本 | macOS 的内联 PDF 和原生取消、系统默认程序打开文件、正式安装版集中验收 |
| 主机浏览器书签 | Rust 读取原版书签文件和云同步载荷，保留每主机和全局作用域、顺序和自定义图标。Linux WebKitGTK 从原版生成的书签文件启动，再通过原版同步桥接写入更新。测试比对两版结果，并核对无效输入未改变内存状态、文件或通知。面板桥接验证了按主机显示和增删书签，并保留全局书签。图标校验经 `rust-anything` 匹配 64 个录制样本和 82 个补充样本，原版云同步的 92 项前端测试通过 | 网站图标和面板书签编辑菜单、云同步界面和三平台安装版验收 |
| 云同步的浏览器授权回调 | Rust 在回环地址接收授权结果，沿用首选端口、超时、取消和替换规则及原版结果页面。Windows WebView2 和 Linux WebKitGTK 与原版桥接对比了端口占用回退、授权前访问、Unicode 授权码、状态不匹配、身份提供方错误、缺少授权码及取消重试。两平台均从应用打开独立授权窗口，将回环结果交回原应用，并用系统窗口操作关闭。Rust 测试验证了并发准备和释放监听端口 | 真实账号在线授权、第三方授权页脚本自行关闭窗口和 macOS 验收 |
| Google Drive 同步 | 原版前端通过 Rust 交换和刷新令牌、读取用户资料，并在 `appDataFolder` 查找、创建、更新、下载和删除同步文件。Linux WebKitGTK 经隔离 HTTPS 测试服务逐项对照原版请求、表单及上传字节，覆盖中文文件名和文件 ID、过期令牌、配额错误及缺失文件。从原版设置页启用加密保险库，完成浏览器授权、保存令牌并上传加密文件。重启后仍可从系统凭据存储解开令牌。Windows WebView2 验证了原版入口的参数校验及现有桌面流程 | 真实 Google 账号授权和同步及三平台安装版验收 |
| OneDrive 同步 | 原版前端通过 Rust 交换和刷新令牌、查询资料及头像，并在应用目录查找、上传、下载和删除同步文件。Linux WebKitGTK 经隔离 HTTPS 服务对照原版桥接的七项操作，覆盖默认和自选授权范围、刷新令牌轮转和保留、失效令牌提示重新连接、中文文件名和上传字节、无头像和文件缺失。核对了预授权下载请求未转发 Graph 令牌。原版设置页完成 PKCE 授权并上传加密保险库，重启后解开存储的令牌。Windows WebView2 验证了原版入口的参数校验，Windows 和 Linux 分别通过 35 和 36 项 Rust 测试与严格 Clippy | 真实 Microsoft 账号授权和同步及三平台安装版验收 |
| GitHub Gist 同步 | Rust 接管设备授权码申请、令牌轮询和取消，以及私有 Gist 的原始内容下载。Linux WebKitGTK 在隔离 HTTPS 服务上对照原版表单、等待授权和令牌响应、私有文件和错误。通过桌面桥接取消正在等待响应的请求，然后重用轮询 ID。Windows WebView2 验证了缺少设备码和拒绝无关域名。前端测试核对了 Gist 文件和历史版本截断后的原始内容读取、桌面桥接和取消。Linux 经代理验证了用户资料、Gist 列表及创建、更新、下载、读取指定版本和删除 | 真实账号从设置页授权和完整同步及三平台安装版验收 |
| WebDAV 同步 | Rust 接管初始化、上传、下载和删除。Windows WebView2 和 Linux WebKitGTK 经真实回环 HTTP 和 HTTPS 对照原版请求及文件字节，覆盖 Basic 的 Unicode 凭据、Digest、Bearer、证书选项、ETag 条件读取、删除幂等、残留字节恢复和读失败时保留旧保险库。验证了 MOVE 和不截断旧文件时的补齐重试，以及同一地址的并发上传。Linux 原版设置页保存 WebDAV 配置并上传加密保险库，重启后用系统凭据存储解开密码 | 三平台安装版验收 |
| S3 兼容存储同步 | Rust 使用 AWS SDK 实现初始化、上传、下载和删除。Windows WebView2 与 Linux WebKitGTK 通过回环服务对照原版请求与对象字节，独立校验了 SigV4、临时令牌、Unicode 和含点的对象路径。Windows 另验证了路径式端点没有尾部斜杠时，仍按原版生成对象路径和签名。覆盖证书验证开关、默认校验和策略、503 重试、拒绝访问、对象缺失、空文件和 JSON 损坏。Linux 还经 HTTP 代理核对虚拟主机寻址及末尾带斜杠的服务路径，从原版设置页连接并上传加密保险库，重启后解开存储凭据 | 三平台安装版验收 |
| 应用网络代理 | 原版设置页的系统代理、直连、自定义代理和绕过列表接入 Rust。Windows WebView2 和 Linux WebKitGTK 对照原版设置结果，通过回环服务核对了 WebDAV 和 S3 的实时切换、HTTP 转发、HTTPS CONNECT、SOCKS5、绕过 CIDR 和本地地址规则。Windows 系统模式由 WinHTTP 解析 PAC，WebDAV 和 S3 经回环脚本验证了 HTTP 转发、HTTPS CONNECT、SOCKS4 和回环绕过。对照原版 Electron 45.5.0，WebDAV 和 S3 在同一主机按 HTTP 端点路径选择不同的代理，AI 服务商的同源重定向按新地址和查询参数重新选择代理。Linux 经原版设置页切换并核对实际请求，经代理验证 Google Drive、OneDrive、GitHub 和 AI 服务商请求。S3 保留了跳过目标证书验证时的代理连接。终端进程沿用启动时的环境值 | 企业网络的 WPAD 自动发现、内嵌网页、插件网络和自动更新的代理验收，以及三平台安装版验收 |
| AI 服务商连接 | 原版服务商设置和模型选择器接入 Rust。Windows WebView2 与 Linux WebKitGTK 使用回环服务核对模型列表、受保护的凭据、搜索密钥、跨源重定向、分段 Unicode SSE、错误信息、取消及空闲超时。两平台均确认模型请求经过配置的 HTTP 代理。Linux 经原版设置表单测试连接并发现模型。61 项原版前端服务商用例通过。Windows 已通过原版 AI 网页工具的公开 HTTPS 请求和自定义代理路由检查 | 在线账户和各平台安装版验收、Agent 与插件授权、AI 数据授权与隐私完整流程。系统 DNS 为公共站点返回代理合成地址时，网页路径需要可用的公共地址解析 |
| 系统凭据与云同步主密码 | Windows 保留 DPAPI。Linux 通过 Secret Service 保管凭据加密密钥，实际 GNOME Keyring 与 WebKitGTK 验证了字段加解密、重复保护、重启后读取、主密码跨窗口共享及清除，App Lock 锁定时拒绝读取。没有系统凭据服务时沿用原版字段处理，主密码仅保存在进程内。macOS 后端接入 Keychain，其原生 API 调用已针对 ARM64 macOS 目标完成类型检查。新格式由原版界面识别为设备绑定密文 | macOS 实机验证与安装版回归，读取原 Electron macOS 或 Linux 生成的密文 |
| 终端弹窗 | 原版弹窗按源窗口和系统侧栏位置布局，五组几何输入与原版一致。Windows 经同一条 SSH 连接从原版 tmux 侧栏打开已命名套接字的会话，弹窗内执行命令并关闭，主终端继续连接。Linux WebKitGTK 从原版侧栏打开本地 tmux 会话，验证输入、关闭和源终端及 tmux 会话保留 | AI 观察入口、远程桌面弹窗、macOS 验收 |
| 运行中终端的窗口迁移 | Windows 原版标签菜单将 PowerShell 移到新窗口并移回，逐项核对同一进程、变量和包含中文的滚动记录。源窗口关闭后，已迁出的 PowerShell 继续执行输入。关闭最后一个弹窗后，应用与该进程退出。已保存的 SSH 主机通过原版入口来回迁移，回环服务确认沿用同一条 SSH 通道。Linux WebKitGTK 通过原版菜单迁移 Bash 并核对前后进程。单元测试覆盖还原时的输出补发、日志去重和各窗口的暂停租约 | 源窗口关闭后继续录制日志、渲染器崩溃回退的桌面验收、macOS 验收 |
| 本地终端 | 原界面打开 PowerShell 并输入命令。桌面测试覆盖 Unicode 输出、调整尺寸、退出码、关闭进程，以及持续输出超过 104 万个 UTF-16 单元后的 Ctrl+C | 其余 shell 平台行为和终端工作区交互的完整回归 |
| 终端自动补全 | 使用原版 Fig 命令规范及原版终端弹窗，Rust 提供本地和 SSH 目录读取。Windows WebView2 的原版 PowerShell 标签输入 `git --vers` 后显示 `--version`。同轮验证本地目录过滤、SSH 文件名中的空格和 Unicode、两类主机的命令规范，以及无效规范名返回空结果 | 安装版验收 |
| 终端输出流控 | 本地终端、SSH、Telnet 和串口共用 Rust 输出流控。Windows WebView 测试覆盖本地终端和 SSH 的暂停租约、已发输出的确认、转为持续暂停以及恢复输出 | 分离窗口间的暂停协调、低内存休眠和恢复的原界面端到端验收 |
| SSH | Windows 回环服务验证了主机密钥确认、密码和 Ed25519 认证、收发、连接复用及退出。原版认证弹窗验证了 MFA 优先、多轮认证、密码纠正、取消，以及服务器撤回交互认证时的重新连接。TOTP 自动验证通过后，SFTP 复用该终端连接，关闭终端后文件连接继续可用 | 实机 MFA、FIDO、远程系统管理 |
| Mosh | 原版终端入口经 Rust SSH 验证主机密钥和进行认证，再启动随包提供的 MoshCatty 客户端。Windows WebView2 与 Linux WebKitGTK 均连接真实的 Ubuntu `mosh-server`，验证拒绝主机密钥时未发送密码、使用正确密码建立 UDP 会话、命令输入输出、尺寸变更和正常退出。连接密钥只传给本地客户端，回环测试核对了原版桥接输出。远程服务程序路径的引用规则通过了 Rust Anything 的 12 个原版用例 | 原版主机菜单和系统 SSH 配置的完整回归、跳板和网络变化、三平台安装版验收 |
| Eternal Terminal | 原版终端桥接入口通过 Rust SSH 建立连接，交给原版随包提供的 `et` 客户端。Windows WebView2 和 Linux WebKitGTK 使用真实 `etserver` 和 `etterminal`，验证主机密钥拒绝发生在密码提交前、加密会话、命令、调整大小和正常退出。主动中断 TCP 后保留远端 shell 状态并自动重连。单跳用例覆盖跳板和目标的独立密码与 ET 端口。Linux 会话通过真实 `rz` 完成 ZMODEM 批量上传并恢复 shell | 原版主机菜单、系统 SSH 配置及首次信任策略、Agent 转发、密钥和证书认证、三平台安装版验收 |
| ZMODEM | SSH、Telnet、串口和原版支持的 POSIX PTY 在文本解码前处理协议字节，向原版进度和取消控件提供事件。Windows WebView2 用真实 `rz` 验证 SSH、Telnet 和串口的批量上传、空文件、取消及恢复输入。Linux WebKitGTK 验证 SSH、Telnet、本地终端和 Eternal Terminal 上传，并通过原生目录选择器接收真实 `sz` 下载，核对文件内容和重名文件保护。经真实 OpenSSH 和原生文件选择器验证手动上传的覆盖、跳过、取消，以及确认期间目标文件发生修改时保留该文件并清理上传残留。Mosh 实测原始开始帧被屏幕绘制改变，拖放继续沿用原版的 SFTP 回退 | 原版覆盖弹窗与批量确认、实际拖放界面、其他 SSH 服务端的冲突检测及三平台安装版验收 |
| SSH 主机监控 | Windows 回环服务验证了 Linux 和 macOS 的指标解析、CPU 和磁盘及网络速率、APFS 容量、独立 GPU 采集、增量历史、SSH 终端复用和无终端采样，以及 RDP 和 VNC 心跳探测。通过原版界面打开已保存主机后，终端状态栏显示了远端内存读数 | Linux 和 macOS 实机采样与非直连桌面心跳验收 |
| 系统管理 | Windows 的原版侧栏展示了回环 SSH 的进程、监听端口和 systemd 服务。进程、端口和服务解析结果与原版后端比对。验证了进程操作、系统与用户服务、通过标准输入提供 sudo 口令、OSC 7 安装命令的标准输出与退出码，以及真实的 Windows 进程和本地监听端口 | Unix 实机与 OSC 7 完整安装验收 |
| 容器和 Kubernetes | Windows 原版侧栏显示 Docker 容器、详情和镜像，测试从原版切换控件选取了 Podman、nerdctl 和 Kubernetes，并显示上下文、命名空间和 Pod。回环 SSH 与原版解析器比对，核对镜像操作及 Pod 删除命令、套接字权限回退、无权限和不可达错误。Docker Desktop 的一次性容器完成启动、统计、检查、暂停、恢复、改名、重启、停止和删除。另验证了镜像详情、加标签及删除指定标签。Windows 的 kubectl 使用隔离配置连接回环 API，完成命名空间查询、Pod 查询和删除 | Podman、nerdctl、Kubernetes 实际集群，远程和各平台实机验收，容器和 Pod 的 Shell、日志及 Describe 界面流程 |
| GPU 和 NPU 详情 | 原版 GPU 侧栏在 Windows WebView2 的回环 SSH 会话和 Linux WebKitGTK 的本地终端中显示 NVIDIA 和 Ascend 设备、显存和计算进程。Windows 本地读取真实 NVIDIA 显卡，并与驱动命令核对设备、显存容量和驱动版本。SSH 测试与原版解析器逐字段比对，覆盖分项查询、表格回退、多芯片聚合、进程去重和无设备。Linux 实际执行采集命令，测试程序模拟两种 NPU 编号查询 | Ascend 实机、macOS 及真实 Linux GPU 设备验收 |
| 远程桌面 | Rust 接管原版 RDP 和 VNC 的会话、证书确认、网络统计及路由。Windows WebView2 与 Linux WebKitGTK 均通过已保存主机和原版证书弹窗打开真实 xrdp 与 TigerVNC 桌面，经原版画布向各自的远端终端发送键盘输入并创建测试文件。Windows 另验证了 RDP 证书拒绝和接受、信任指纹变更、复用终端的 SSH 传输、连接测试取消及一次性票据，以及 VNC 分辨率调整、只读屏蔽、持续更新和双向 Unicode 剪贴板。系统客户端入口生成 RDP 文件和 VNC 链接，支持独立的 SSH 转发及 Windows 会话凭据自动清理。RDP 剪贴板文件与单次截图保存使用 Rust 文件写入和原生保存对话框。Windows 通过原版 RDP 共享文件夹菜单连接真实 xrdp，共享文件双向读写均逐字节核对。Windows 也通过原版剪贴板菜单与 xrdp 双向传输文件并核对内容 | 系统客户端从系统确认到远端桌面的完整验收、远程桌面弹窗、共享文件夹原生选择与连接中增删的操作验收、正式安装版集中验收、Windows RDP 服务端的剪贴板文件、NLA 与旧 TLS、多级证书、各 VNC 认证方式与客户端扩展的完整实机回归和 macOS 验收 |
| 远程桌面录屏 | Windows 在原版界面录制真实 xrdp 和 TigerVNC 桌面。VNC 自动录制和手动录制保存在同一连接日志，关闭标签页时完成第二段保存，两段均能切换并播放。RDP 和 VNC 均通过原版日志播放、JPEG 缩略图和原生对话框导出检查，导出文件与源 WebM 逐字节一致。Linux WebKitGTK 录制真实画布，验证了 MP4 输入转换及 WebM 播放。两平台通过原版 WebM 字节比对、HTTP Range、取消和删除测试。Rust 单元测试覆盖录像窗口隔离、退出清理和收藏保护 | 录入远端真实音频、正式安装版集中验收、Linux 实际远程桌面及 macOS 桌面验收 |
| tmux | Windows WebView 经回环 SSH 执行 Ubuntu 24.04 容器里的 tmux 3.4。新版匹配了原版的会话、窗口、窗格和客户端解析结果，处理了过期套接字和带空格的自定义套接字。测试覆盖会话创建及启动命令、重命名、分屏、发送中文、切换窗口、断开客户端和关闭会话。原版系统侧栏的“新建”弹窗创建了真实会话 | 其他 tmux 版本和 macOS 桌面验收 |
| SSH 算法配置 | Windows 回环服务限定旧式密钥交换和 AES-CBC、SHA-1 MAC，验证了旧设备选项和逐类覆盖。新增六种原版的 MD5、RIPEMD160 和截断 MAC，以及两个无后缀的 AES-GCM 名称。Windows 经原版连接测试入口与仅支持对应算法的 ssh2 服务器完成认证，核对了旧设备开关下的 MD5 回退和显式算法选择。另验证了延迟 ZLIB、跳过目标 ECDSA 后仍允许跳板使用该主机密钥算法 | 新增算法的安装版和旧设备实机覆盖，主机证书的连接验收 |
| SSH 代理与跳板 | Windows 回环服务验证了带认证的 HTTP CONNECT 和 SOCKS5、ProxyCommand 参数替换、两个跳板逐跳验证主机密钥、连接进度和取消。第一跳使用自己的代理，通过终端共用连接的 SFTP 可以在关闭终端后继续读取，配置不同路径时拒绝复用。独立 SFTP 也能经跳板连接 | macOS 本地网络许可提示、Unix ProxyCommand、其他平台的实际代理及跳板端到端验收 |
| SSH 端口转发 | Windows 回环服务逐字节确认本地、远程和动态 SOCKS5 转发，覆盖自动分配端口、启动状态、重复规则复用、占用端口、主机密钥确认时取消、远端晚于取消返回的监听结果及连接断开后的清理。使用原版规则列表完成启动、确认主机密钥、传输、停止。三类转发复用了终端连接，停止转发后终端继续收发 | 其他平台实机验收、托盘入口、应用重启后的自动启动与重连场景 |
| SSH 私钥和证书 | Windows 回环服务验证了加密 OpenSSH 私钥粘贴和文件引用、原版口令弹窗重试与取消、跳过后使用下一把密钥、选择记住口令后再次登录，以及关闭连接时回收口令请求。使用签发的用户证书验证了内嵌密钥和文件引用两种登录方式 | 各平台 Keychain 生成、导入、导出，其他加密私钥格式及实机证书服务器 |
| SSH Agent | Windows 使用独立的命名管道和 Cygwin 套接字服务验证了代理状态、按主机配置选取身份、公钥文件引用，以及服务器校验代理签名。转发测试验证了远端可读取代理公钥，最后一个终端关闭后转发通道关闭，复用 SSH 的 SFTP 仍可使用 | 实际 Unix 套接字、macOS Keychain 自动加载、FIDO 及其交互提示 |
| Telnet | Windows 桌面回环测试验证分段协商、回显、窗口尺寸、GB18030 提示识别和自动登录、二进制输入、主动关闭。通过原版标签页菜单移出并返回，核对同一连接、中文输入、滚动内容及分离窗口内协商的新回显状态 | 实机复测及安装版验收 |
| 串口 | 接入硬件端口枚举和 Windows 本地命名管道。桌面测试验证 GB18030、自动登录、多字节退格、二进制输入及同一管道连接在标签页移出和返回时保持。和原版 YMODEM 实现双向传输、逐字节核对及取消。原版的 Mark、Space 校验和 1.5 停止位已接入 Windows 串口驱动配置，单元测试核对了字段和值，并验证其他配置字段未被覆盖。[Windows 串口数据格式](https://learn.microsoft.com/en-us/windows/desktop/api/Winbase/ns-winbase-dcb) | 实体 COM 端口的校验与停止位、硬件回环、日志及安装版验收 |
| SFTP | 回环服务验证直连、复用 SSH 会话、中文路径、文本编辑及流式上传下载。Windows 原版双栏文件面板通过右键复制目录。上传测试覆盖暂停、断线重连和桌面程序重启后的续传。下载重连后从已确认的偏移继续，并保留远端追加前的快照长度。两台回环 SSH 服务验证了跨主机复制的两段暂停、续传及应用重启后的上传续传 | 原版任务列表从实际保存的状态恢复跨主机任务，最终安装版回归 |
| SCP | Windows WebView 测试经回环 SSH 调用 OpenSSH 的 SCP 收发端，验证了强制 SCP、强制 SFTP 拒绝回退、自动回退、复用终端连接、中文路径、编辑、权限、重命名、上传下载、混合 SCP/SFTP 复制、取消及压缩上传 | 各平台实机服务器、符号链接和非 UTF-8 文件名端到端验收，以及原界面的连接和文件操作全流程 |
| 文件归档 | 原版文件面板通过右键解压真实归档。在 Windows 验证了 TAR、ZIP、四种压缩 TAR 和独立 GZIP，核对中文路径和空目录。回环 SSH 用原版命令作对照执行 TAR.GZ 与 ZIP 的远程压缩、解压及覆盖冲突处理。Windows WebView 桥接测试验证了打包下载的中文目录、空目录、传输事件、冲突回退和传输中取消，以及压缩上传的进度、暂停继续、取消、远端合并和失败回滚 | 各平台文件属性与链接、受限 SSH 服务器、原界面归档及压缩传输的完整验收 |
| 会话日志 | Rust 管理日志文件和活动写入，WebView 复用原版终端格式和输出脱敏逻辑。Windows 已验证 PowerShell 持续 TXT 记录和时间戳、Telnet RAW 记录和分段回显改写、SSH HTML 记录、活动文件保护及退出前刷新。真实保存对话框通过手动录制启停验证，手动与自动记录可以并行。离线保存的三种格式逐字匹配原版。Windows 安装版通过原版日志入口在资源管理器定位日志文件 | 串口录制、全部重连和分离窗口场景、安装版与其他平台的文件管理器、指定应用，以及终端屏幕导出对话框的端到端验收 |
| 本地数据 | 本地文件列表、二进制写入和尾读已通过 Windows 测试。Windows DPAPI 凭据完成合成数据往返测试。App Lock 单元测试覆盖密码持久化、重启锁定和密码校验值脱敏 | Vault 工作流和原版数据验收，系统认证，macOS 与 Linux 凭据存储 |
| 其他桌面功能 | 原版前端和源码供核对。原界面的打开文件、选择目录和保存对话框已接入 Tauri | 原生对话框操作验收，同步、插件运行时和 AI Agent |
| 发布 | 已构建 Windows x64 调试 NSIS 和 Ubuntu 24.04 x64 调试 DEB。NSIS 内提取的程序通过 Windows WebView2 测试。DEB 在 Ubuntu 容器内完成真实安装、通过原版界面启动 Bash 并输入命令、关闭应用及 Bash、卸载。加入运行中终端的窗口迁移后，Windows 和 Ubuntu 调试版的 24 项 Rust 单元测试通过 | 三个平台的正式安装包，Windows 安装与卸载、三平台的升级及完整功能验收 |

## Windows 安装验收记录

Windows 是当前交付目标。以下已记录的安装验收以原版 `f06188b7` 为基准，使用独立应用标识和测试配置。

- x64 调试 NSIS 实际安装后启动原版界面。回归通过 PowerShell、SSH 主机密钥确认与连接、SFTP、分离 Monaco 编辑器、归档、会话日志、串口和 Telnet。SSH、SFTP、Telnet 和串口使用受控测试服务或命名管道。
- 独立签名测试源完成 `0.0.1` 到 `0.0.2` 的 NSIS 实际升级。应用拒绝篡改的安装包，安装签名版本前保存会话日志，随后重启并保留 WebView 数据及更新设置。Windows 卸载注册项显示升级后的版本。正式升级渠道需要单独配置生产地址和公钥。[Tauri 更新签名](https://v2.tauri.app/plugin/updater/)
- Windows WebView2 使用 DPAPI 实际保存 Vault 备份，并读取三种存储格式。测试和原版比对了内容摘要及预览，还覆盖了并发去重、保留策略和清理。
- Windows 生成的 RSA、Ed25519 和三个 ECDSA 曲线密钥均由原版 SSH 库解析并核对。FIDO2 通过替代 OpenSSH 设备程序验证原版 PIN、触摸提示和错误 PIN 后的恢复。回环 SSH 服务实际校验安全密钥签名，也覆盖取消和经确认回退到密码。系统对 Windows Hello 探测返回 `DeviceNotPresent`，同一配置的密码解锁通过。物理安全密钥和 Windows Hello 认证仍待实机确认。
- 原版脚本录制输出通过 `rust-anything gate` 的 220 个录制用例和 79 个补充用例。WebView2 的脚本能驱动 PowerShell，核对真实输出与日志，并覆盖观察模式的写入限制、暂停、继续和停止。
- 远端 SFTP 外部编辑测试执行了原子保存，核对了上传后的实际文件内容及临时文件清理。WebView2 文件暂存通过了多块文件逐字节核对和中途取消。
- 原版界面在 Windows 冷启动时从 SSH 链接打开主机编辑器。运行中从 Telnet、JumpServer 链接建立回环连接，接收 PuTTY、SecureCRT 参数，以及从目录启动 PowerShell 并核对中文路径。App Lock 解锁后投递等待的链接。`rust-anything gate` 通过 394 个录制用例和 100 个补充用例。注册表测试在隔离分支核对了原绑定保留和所有权检查。
- 原版插件 CLI 生成的 Hello、Starter、Forest Theme 和浏览器夹具的清单、文件哈希、归档哈希和内容哈希均与 Rust 一致。通过了安装、重新打开存储、启用和卸载。包路径通过 `rust-anything gate` 的 244 个录制用例和 64 个补充用例。实际安装的 Windows WebView2 版运行了 Hello 的命令和设置，并验证了原版浏览器夹具的隔离及独立持久化。市场快照测试核对原版发布夹具的校验链、图片解码和 GitHub 预览令牌所有权。
- 实际安装的 Windows WebView2 版通过 Cookie 绑定下载、原生另存为、同名保护、显式取消和关闭面板中止。内联 PDF 保留了原版文件名，下载文件与服务端字节一致。[Chromium Fetch 响应头处理](https://chromedevtools.github.io/devtools-protocol/tot/Fetch/#method-continueResponse)
- Windows 对话工具输出通过 Electron 与 Rust 双向读取，用 DPAPI 保护签名密钥。隔离测试拒绝篡改字节、伪造清单和硬链接，清理到期记录以及按聊天或终端清理时保留其他文件。UTF-16 的读取和搜索通过 `rust-anything gate` 的 2100 个录制用例和 100 个补充用例。

## Windows 后续源码改动

以下能力已接入当前源码，仍需用最终 Windows 安装包集中验收。

- 终端与文件操作新增 SSH 公钥导出、连接复用回退提示、SFTP 认证进度、SSH 诊断日志、远端工作目录和 Shell 历史、同主机文件夹复制、SFTP sudo 模式及 X11 转发。Windows 原版 ConPTY 资源已接入打包配置。隔离 Rust 程序核对实际加载了随包 DLL，并验证启动、清屏、调整大小、输入输出和进程退出。
- Windows 桌面桥接新增图片和文件剪贴板、屏幕二维码读取、跨窗口设置通知、未完成任务关闭确认、对话历史备份和诊断日志管理。隐私规则及 AI Skills 的扫描沿用原版 JavaScript，运行在 Rust 进程内的 QuickJS。
- 插件新增原版权限和交互界面的文件句柄、设置、凭据租约、认证、扩展提供者、终端数据流、导入和加密同步，以及 Vault 主机选择、连接和草稿确认、片段、工作区、AI 侧栏和选中内容分享。
- Codex CLI 新增原生授权进程、App Server 探测与模型目录，以及只读 App Server 会话、追问、取消、附件和原生提问。Grok 和 Antigravity 接入模型目录。完整的多供应商 SDK、插件代理执行、外部 MCP 及正式更新源仍未达到交付条件。这些新增功能通过了源码构建检查，最终安装版尚未验收。

### 原版 e9d1ac164

合并提交 `d8e4f2508` 同步了原版界面、端口输入、主题同步、聊天附件限制、供应商设置及新版 IronRDP WebAssembly。保留 Rust 迁移中的 RDP 剪贴板会话校验和保存逻辑。

Windows 系统 RDP 客户端采用域密码凭据，同一目标的并发启动在凭据一致时共用租约，结束后清理本程序创建的记录。远程桌面键盘捕获接入 WebView2 加速键设置。VNC 端在连续更新期间跳过增量请求，保留手动全量刷新。Rust 的 AI 请求白名单同步原版的 ZhenAPI 条目。

Windows x64 安装验收使用原版 `e9d1ac164`、Rust 宿主提交 `3c45a81fe` 和隔离的 NSIS 发布构建 `1.2.2`。安装包 SHA-256 为 `A8A12994BF20DF77AC00160D5269BB5527CA7144DD0B763AE3626ADC8857E16C`。实际安装后核对了随包 ConPTY DLL、OpenConsole、Mosh 和 Eternal Terminal 资源。前端构建通过，原版改动涉及的 100 项 Node 测试和 Rust 的 54 项测试通过，严格 Clippy 通过。

已安装程序通过 PowerShell、SSH、SFTP、Telnet、串口和 YMODEM、远程文件编辑、文件上传断点恢复、分离窗口、脚本录制及运行和正常退出回归。RDP 和 VNC 分别连接实际 xrdp 和 TigerVNC。Windows 系统 RDP 在确认回环连接的系统提示后，通过独立 SSH 路由到达 xrdp，退出时删除临时域密码凭据并释放转发。还核对了 Vault 备份、原版插件安装与权限、终端补全、主题、内嵌浏览器和下载，以及 WebDAV、S3、代理、AI 服务商流式请求和 OAuth 回调的隔离用例。深链接验收覆盖冷启动 SSH、实时 Telnet 和 JumpServer，以及 Explorer 路径传递。

实际后台启动和再次普通启动恢复已观察到。系统托盘点击恢复和 Explorer 文件拖放在当前 Windows 的原生输入测试中尚未通过。多供应商 SDK、外部 MCP、插件代理执行和正式更新源仍未达到 Windows 完整交付条件。

续查时 Windows Terminal Services 报告当前用户会话状态为 `WTSDisconnected`。托盘、快捷键和 Explorer 拖放测试现在先核对会话状态。两项真实鼠标操作仍需在已连接的 Windows 桌面复验。

后续源码已接入 Cursor Agent CLI 本地登录检查及登录模式的模型目录，保留原版的当前模型标记和登录环境。Codex 的 SDK 选项通过 App Server 取得原版回退目录。Cursor 的 Windows 测试通过本地 CLI 夹具验证了登录、模型列表和缓存，当前源码的 55 项 Rust 单元测试通过。以上改动待纳入下一份 Windows 安装验收包。

Cursor Agent CLI 登录模式的 Observer 对话已接入现有 SDK 桥接。Windows `--cursor-chat` 通过安装器同形的启动脚本和本机模拟进程核对了中文文本与思考流、去除重复聚合消息、推理档位、同一个会话续聊以及停止后进程退出。原版 Cursor CLI 和启动脚本测试通过 31 项，两项 MCP 工作区合并测试失败。正式 Cursor 账户、API Key 对话、代理工具调用及安装版验收仍待完成。

Grok 和 Antigravity 的 ACP Observer 对话接入同一 SDK 桥接。`--acp-chat` 经 Windows 子进程核对了 Grok 登录协商、Antigravity 模型切换、中文输出、思考流、会话续聊、丢弃回放正文、用量、权限拒绝和协议取消。原版 ACP 测试通过 72 项，一项 Antigravity 进程信号回归在 Windows 失败。实际账户、其他运行模式、工具集成和安装版验收仍待完成。

外部 MCP 已接入原版设置桥接、独立令牌、Windows 启动脚本和原生 stdio。Windows `--external-mcp` 从实际启动脚本握手，经 HTTP 核对认证、请求来源校验、令牌轮换、同一端口重新开启以及关闭后清理。`get_environment` 返回当前范围内的已连接和断开会话。`terminal_read_context` 复用原版 xterm 读取器，`vault_hosts_list` 复用原版保险库的查询和组筛选。测试从实际 PowerShell 标签读取限长内容，拒绝范围之外的会话，从原版保险库读取主机元数据并核对密码未返回。原版界面的同一次配置同时初始化聊天和外部 MCP 的隐私状态，测试覆盖启动、运行中遮蔽终端文本、私网地址和自定义匹配项，以及显式失效。其余工具、审批和安装版验收仍待完成。

外部 MCP 的通用配置提示及 Codex、Claude Code、Grok 的状态查询与一键添加沿用原版配置流程。Rust 调用本机 CLI、限制命令范围，并在用户级目录保存当前可用工具的说明。Windows `--external-mcp` 验证真实 Claude Code 在独立配置目录生成 MCP 配置，Codex 和 Grok 使用隔离的 CLI 夹具。三者均核对实际启动脚本、发现文件路径、说明文件和重复添加结果，并验证同名无关服务器保持原样。原版配置模块的 31 个用例通过 30 个。另一个用例使用无盘符的 POSIX 主目录，在原仓库 `e9d1ac164` 下同样因 Windows 补入工作目录盘符而失败。

Windows 外部 MCP 客户端现在直接启动 Rust 可执行文件，启动模式和发现文件路径随客户端配置传入。`--external-mcp` 使用含中文和空格的隔离用户配置目录，核对了真实 Claude Code 和 Codex、Grok 夹具记录的启动配置，以及通过该配置的完整 stdio 握手、工具调用和退出。原版通用设置提示的两项测试通过。

外部 MCP 的 `sftp_list` 和 `sftp_read_file` 从当前范围内的连接复用 SSH 传输，并在确认模式走原版审批卡。Windows 通过回环 SSH 验证从原版界面拒绝与单次允许、观察模式目录枚举、会话范围、中文文件名及正文脱敏。测试核对操作期间没有重新进行 SSH 认证。该轮运行的是调试版。会话级授权和其他文件操作仍待迁移。

原版 `host_open` 流程接入外部 MCP。Windows WebView2 调试版验证观察模式阻止打开，确认模式从原版审批卡打开已保存的回环 SSH 主机，同一主机再次打开时复用原标签。该会话立即加入外部范围。外部客户端还可用同一隐私范围返回的别名查询保险库和读取 SFTP 文件。测试校验了别名往返、另一策略版本的别名失效，以及原始值未发送给外部客户端。

调试版合并运行 `--external-mcp --port-forward`。`session_close` 经过原版审批卡关闭先前打开的标签并从外部范围移除，观察模式和范围之外的标签均被拒绝。`portforward_rules_list`、`portforward_tunnels_list` 和 `get_environment` 核对原版界面中保存并实际运行的回环转发，核对规则和监听端口，并验证规则名称可脱敏。原版界面关于外部 MCP 范围、设置和审批的 48 项用例通过。

内置 AI 的终端范围与外部 MCP 分别由 Rust 维护。Windows WebView2 调试版验证内置 AI 通过原版读取器获得 PowerShell 界面内容，另一个空聊天无法访问该终端，清除聊天后原范围失效。真实 xrdp 的主窗口和复制窗口均经原版截图服务返回画面，跨窗口读取由实际拥有该远程连接的 WebView 响应。原版能力工具、保险库桥接和远程桌面截图的 140 项单元用例通过。

内置 AI 和外部 MCP 共用已连接会话的原生 SFTP 读取路径。Windows `--external-mcp --ai-scoped-reads --port-forward` 使用回环 SSH 核对了目录、中文文件正文、文件大小和主目录信息，操作期间沿用原来的 SSH 认证。内置 AI 只读取本聊天范围内的会话。外部 MCP 的确认模式沿用原版审批卡，观察模式可读元数据，并核对隐私别名和正文脱敏。应用目标的严格 Clippy 通过。

外部 MCP 可写入文本、创建目录、重命名、删除文件或空目录及修改权限。每项变更走原版单次审批卡，观察模式拒绝变更。Windows 调试版通过创建中文目录、写入和核对换行后的正文、改名、修改模式位、拒绝删除及单次允许删除。测试沿用同一条 SSH 连接。Windows 接入原版审批提醒设置，用原生任务栏提醒提示未处理的外部审批。

原版主窗口同步当前终端连接状态，更新聊天中已有的标签。调试版核对断开状态会停止 SFTP 读取，其他实时标签不会进入聊天的范围。原版聊天附件入口接入同一聊天范围，调试版核对中文 JSON 附件的原始字节、正文、大小限制、另一聊天不可读和清除。原版附件、窗口提醒和能力权限的 37 项用例通过，应用目标的严格 Clippy 通过。

外部 MCP 的工具名称、说明和参数由原版能力目录生成。Windows 调试版核对了主机详情的凭据过滤、主机备注、笔记列表、按 UTF-16 分段读取、版本变化以及脱敏。新建、编辑和删除笔记经过原版审批卡，拒绝删除后复查了笔记内容，观察模式拒绝写入。内置 AI 的文件读取复用原版文件面板的 SFTP 和 SCP 选择，强制 SCP 用例核对了主目录、文件大小，以及未另请求 SFTP 子系统。

外部 MCP 的单文件上传和下载复用 Rust 传输队列与已认证的 SSH 连接。Windows 调试版从原版审批卡单次允许上传和下载，核对了中文路径、二进制文件逐字节一致、起止事件和所属会话。排队任务开始前重新核对审批范围及连接，关闭请求时可撤销对应传输。

Cursor 的 Windows 安装脚本和版本目录已接入原版的启动解析，CLI 探测使用 Windows Job 管理进程。当前源码通过 56 项 Rust 测试及严格 Clippy，覆盖了带空格和中文的 Cursor 安装路径。

已安装的 Windows x64 验收版通过 WebView2 桌面桥接连接了实际 OpenSSH。测试核对普通会话无法读取受保护文件、SFTP sudo 能读取该文件、错误 sudo 密码后可重试、拒绝 SCP sudo、关闭源终端后复用的 SFTP 会话仍可读取。实际同主机目录复制核对了中文文件、包含单引号的路径、空目录、完整字节及已有目标保护。`--sftp-sudo` 使用隔离容器，容器需装有 OpenSSH Server、sudo 和 socat，并运行 `rust/sftp-sudo-test-server.sh`，从 Windows 用 `NETCATTY_SFTP_FIXTURE` 指向容器。

插件直连 TCP、TLS 和原连接中的 TLS 升级已接入 Rust 宿主，继续使用原版浏览器 SDK、授权对话框和二进制流协议。核对了连接归属、原版端点格式、批准后仍拒绝内部控制端口，以及实际 TLS 服务对未知 CA 的拒绝、自定义 CA、同一 TCP 连接切换 TLS、二进制回显和证书指纹。29 项原版直连和已保存主机流契约用例通过。隔离的 Windows WebView2 调试版加载了用原版 CLI 打包的插件，执行到端点确认时因当前会话为 `WTSDisconnected` 无法取得前台焦点。`--plugin-byte-streams` 留待已连接桌面执行，随后验证正式安装包。

Windows 输入桌面恢复后，定位到隐藏的插件 WebView 启动时抢占焦点，以及 Rust 事件目标类型与前端窗口订阅类型不一致。修正后，`--plugin-byte-streams` 在调试版通过原版端点和证书确认、记住端点与证书、自定义 CA、原连接 TLS 升级、每轮 137000 字节双向核对、内部控制端口拦截及撤销权限。插件确认仍要求实际拥有前台焦点的主窗口。

插件通过已保存 SSH 主机连接的功能已接入 Rust。首次连接沿用原版主机选择和目标确认，记住的授权绑定插件来源、保存的 SSH 主机和目标地址，撤销后释放对应连接。用 `node rust/check-windows-plugin-host-stream.mjs` 验证了原生 SSH 二进制回显、不一致的主机被拒绝、服务端仅收到一个转发通道、未启动 SSH 会话且关闭后连接释放。原版 10 项主机流用例、Rust 的 61 项常规测试和独立 TLS 用例通过。已保存主机的 UI 审查、保存并重连、撤销和安装版仍待在已连接桌面端到端验收。

Windows 的 Claude Code 模型选择器已接入 Rust 的 SDK 初始化查询，沿用原版模型别名、同名消歧和推理档位。隔离配置下实际运行 Claude Code 2.1.161，读取到四个模型，未发起对话轮次。Windows 的 npm 启动脚本解析、模拟 CLI 初始化消息、模型档位以及不同连接配置的缓存隔离均已验证。当前已接入的 SDK 模型目录会保存到 `sdk-model-catalog.json`，核对了无可用 CLI 时的缓存读取、模型上限和所选推理档位保留。Claude 对话、在线账户和正式安装版的模型选择器仍待验收。

Claude Code 在 Observer 和 Confirm 模式下的对话已接入原版聊天桥接，支持增量文本、推理、用量、图片和纯文本附件，沿用原版会话标识与隐私处理。用 `node rust/check-windows-claude-chat.mjs` 运行真实 Windows Claude Code 和回环服务，验证了两轮增量回复、同一会话恢复和中途取消后关闭请求。回环服务核对了两轮上下文、取消前发送的第三轮消息以及工具列表为空。Rust 的 67 项常规测试和该独立原生用例通过。正式账户、安装版聊天界面和原版工具调用仍待验收。

Windows CodeBuddy 模型选择器沿用原版的 SDK 查询顺序、推理档位及默认值，并使用按连接配置区分的模型缓存。用原版锁定的 `@tencent-ai/agent-sdk` 0.3.258 附带的 CodeBuddy 2.150.0，在隔离配置下通过 Rust 读取了 17 个模型。测试覆盖精简目录、旧版回退、Windows npm 启动入口和缓存隔离。模型目录接入时，69 项 Rust 常规测试、独立的 CodeBuddy 用例、187 项原版 Node 测试和应用目标的严格 Clippy 通过。

Windows MiMo Code 模型目录沿用原版的 `/config/providers` 读取方式、自动渠道过滤和默认模型选择。原版 SDK 与 Rust WebView2 都使用小米发布的 Windows x64 CLI 0.1.15 读取隔离配置中的同一个模型。原生进程测试验证了请求认证、按配置区分缓存及退出后释放监听端口。模型条目与默认值转换通过 `rust-anything gate` 的 39 个录制用例。[小米 MiMo Code 文档](https://mimo.mi.com/docs/zh-CN/integration/mimo-code)

Windows OpenCode 模型目录按 CLI 主版本选择原版接口。用原生 Windows x64 的 OpenCode 1.17.9 和 2.2.0 对比了原版 SDK 与 Rust WebView2，两者在隔离配置下分别返回相同的 1 个及 10 个模型，默认模型一致。回环用例验证了 2.x 在收到提供者更新时重取目录、保留模型别名以及筛掉禁用模型。实时读取结束后退出 CLI，模型结果沿用原有缓存。共享的 OpenCode 与 MiMo 目录转换通过 `rust-anything gate` 的 293 个录制用例和 40 个补充用例。[OpenCode 文档](https://opencode.ai/docs/)

Windows Rust 宿主通过原版聊天桥接接入 OpenCode 1.x、2.x 和 MiMo Code 的 Observer、Confirm 对话。`--provider-chat` 用原生 Windows x64 的 OpenCode 1.17.9、2.2.0 和 MiMo Code 0.1.15 分别连接回环模型。实测验证了中文增量回复、CLI 重启后用同一会话 ID 续聊、上一轮上下文、停止后关闭模型请求。三种协议均沿用现有的本地 CLI 启动和鉴权，当前对话路径的工具权限为拒绝。正式账户、工具集成和安装版仍待验收。对应的原版 Node 套件在 Windows 上通过 129 项，另有 5 项在 MiMo 夹具及 OpenCode 路径或版本探测用例中失败。

`--copilot-models` 使用原版固定的 Windows x64 Copilot CLI 1.0.59。原版 SDK 1.0.0 与 Rust WebView2 在各自的隔离配置中返回相同的 6 个模型。Rust 沿用 stdio 版本协商和模型条目转换，测试覆盖旧版握手、npm 启动脚本解析和按登录配置隔离缓存。调试版资源中的 CLI 和许可文件与原版依赖的 SHA-256 一致。Copilot、OpenCode 和 MiMo 的共享目录转换通过 `rust-anything gate` 的 314 个录制用例和 36 个补充用例。Copilot 登录账户和最终安装版的模型选择器仍需验收。

Windows Rust 宿主通过原版聊天桥接接入 Copilot Observer 和 Confirm 对话。`--copilot-chat` 使用本地 stdio 测试进程，校验增量文本、推理结束标记、附件、最终文本回退、同一会话续聊以及停止后退出进程。测试请求同时验证了工具禁用配置和权限请求拒绝。原版 Copilot 驱动的 37 项 Node 测试通过。隔离的原生 Copilot CLI 另通过了会话初始化和工具元数据查询。正式账户对话、工具集成和安装版验收仍待完成。

`--vault-restore` 从原版「同步与云」设置验证主密钥限制、取消和确认恢复。两个窗口读到恢复后的主机，自动创建的加密保护快照也能取回恢复前的主机。

Windows 已通过原版聊天桥接接入 CodeBuddy 的 Observer 和 Confirm 对话，承接文本流、推理、用量、图片、停止及会话标识。`node rust/check-windows-codebuddy-chat.mjs <CodeBuddy CLI 路径>` 使用实际 CodeBuddy 2.150.0 和回环服务，验证了两轮增量回复、停止后关闭正在请求的连接、同一内存会话继续、重启 CLI 后恢复已保存会话，以及关闭会话持久化时无相应的会话文件。71 项 Rust 常规测试和原版 CodeBuddy 的 68 项 Node 用例通过。对话使用禁用工具的模式，正式账号、原版工具集成和最终安装版仍需验收。

`--codebuddy-account` 以原版锁定的 SDK 0.3.258 和 CodeBuddy 2.150.0 为基准，在隔离的 Windows WebView2 中比对账户资料。使用回环地址和测试密钥，核对用户名、账户标识和其他资料与原版对应字段一致。Rust 在桌面宿主筛选资料字段，WebView 收到的结果只包含账户资料。单元用例覆盖账户缺失、请求失败以及过滤凭据。

Windows x64 的隔离验收构建 `1.2.4` 基于原版 `e9d1ac164` 和 Rust 提交 `add066ac1`。NSIS 在当前用户下实际安装并登记了 `1.2.4`，安装包 SHA-256 为 `276FB7F7AE64EAD625773C66FDDD8FF5B10EA3B906BCB136428CA921C75B5F55`。已安装程序启动原版界面，核对了随包 ConPTY、OpenConsole、Mosh、Eternal Terminal 和 Copilot 资源。两次独立运行分别通过 Copilot 目录、Vault 恢复、SSH 密钥生成、分块上传暂存及取消，以及 CodeBuddy 账户资料用例。两次均通过 PowerShell、SSH、SFTP、Telnet、串口、YMODEM、归档、分离设置窗口、日志写完后退出的回归。Rust 常规测试 77 项通过，6 项保持忽略，严格 Clippy 通过。原生桌面的托盘点击和 Explorer 拖放仍需在已连接的桌面进行验收。

Windows x64 的隔离验收构建 `1.2.5` 基于原版 `e9d1ac164` 和 Rust 提交 `ef40f6e41`。重新构建 WebView 前端后生成 NSIS，通过当前用户安装，注册表和已安装程序的版本均为 `1.2.5`。安装包 SHA-256 为 `3A130D07AA363D6F83A7C9614E3E9163CC795DC64A411378860984A635BF99C3`。安装后的 ConPTY、OpenConsole、Mosh、Eternal Terminal 和 Copilot 文件的 SHA-256 均与构建输入相同。候选包采用隔离应用标识，文件未签名。

在已安装程序上运行 `--archive-exec --sftp-relay --restart-resume --ssh-route --port-forward --key-auth`。主界面、终端、串口和 YMODEM、SSH 认证与证书、代理与跳板、端口转发、压缩归档、普通 SFTP 与 SCP、修改时间保留及跨主机任务在进程重启后的续传均通过。另通过了保险库恢复、CodeBuddy 账户资料、Copilot 的六项模型目录比对，以及分离编辑器的取消关闭、停靠和保存。与恢复相关的 77 项前端测试全部通过，包含使用 Windows 原生路径分隔符的目录恢复夹具。Windows 仍报告当前会话处于断开状态，托盘鼠标点击、Explorer 拖放及需前台确认的插件操作等待实机复验。

同一安装版的主机浏览器通过带 HttpOnly Cookie 的回环服务下载内联 PDF，保留文件名并核对响应字节。另核对普通下载进度、重名保护、原生另存为、显式取消、关闭面板取消及历史清理。

同一安装版通过 xrdp 的 TLS 登录、终端键盘输入和 RDP 标签复制到独立窗口。TigerVNC 测试覆盖画面、键盘、只读、分辨率调整、连续更新和双向 Unicode 剪贴板。对话工具输出通过原版与 Rust 双向读取并拒绝受篡改的内容。应用正常退出，远程桌面测试容器恢复到停止状态。

Windows x64 隔离验收版 `1.2.6` 基于原版 `e9d1ac164` 和 Rust 提交 `87c49e063`。NSIS 在当前用户下实际安装，注册表和已安装程序版本均为 `1.2.6`。安装包 SHA-256 为 `EA2001C32BEA8890087F120E16799E74D196EEAE6B01122A58F9CF69BB478FD4`。从安装包提取的可执行文件与已安装文件 SHA-256 一致，为 `30BC276630E43C342CED38E6855B88A5DBF2EAFC64109C60C34D20DB01BD24B1`。已安装的 ConPTY、OpenConsole、Mosh、Eternal Terminal 和 Copilot 资源与构建输入逐一匹配。

已安装程序使用原版界面通过 xrdp 双向传输剪贴板文件并核对内容，保存远端截图。主机浏览器保存带授权 Cookie 的内联 PDF，取消显式及面板关闭时的下载，并在资源管理器选中目标文件。资源管理器也选中了正在写入的终端日志。OpenCode 1.x、2.x 和 MiMo Code 的本地 CLI 回环用例通过增量回复、续聊和取消，随后 PowerShell、Telnet、串口、YMODEM、SSH、SFTP 和正常退出回归通过。Rust 常规测试通过 77 项，6 项保持忽略，应用目标的严格 Clippy 通过。系统托盘点击、Explorer 拖放和前台插件确认仍需已连接的 Windows 会话。

同一 `1.2.6` 安装版通过 xrdp 和 TigerVNC 的实际录屏，从原版连接日志查看缩略图、播放和导出 WebM，并核对导出文件字节。TigerVNC 自动与手动录制共保存两段录像，关闭标签页时完成其中一段。另验证了原版界面缩放、本地 PowerShell 移动标签页时同一进程和滚动内容的保留、分离 Monaco 编辑器的取消关闭、停靠及保存。源窗口先关闭时，已移动的终端仍接受输入，最后一个窗口关闭后应用和终端进程正常退出。

同一 `1.2.6` 安装版通过原版标签菜单来回迁移 Telnet 和串口。测试用回环 Telnet 服务和 Windows 命名管道确认各自只建立了一条连接，GB18030 输入和滚动记录在迁移前后保留，Telnet 远端回显状态也持续有效。登录启动的桌面桥接在当前用户的 Windows 注册表创建了指向已安装程序的 `--hidden` 启动项，读到了系统禁用标记，并通过应用重新启用及移除该项。实际注销后重登及卸载时的清理仍需验收。

Windows WebView2 调试版经原版 SFTP 菜单打开并分离远程 Monaco 编辑器。测试服务主动关闭原 SSH 连接，点击原版保存后重新认证和建立 SFTP 会话，并在服务端核对保存字节。另验证了停靠、取消关闭和保存并关闭。桌面桥接将 Rust SFTP 错误恢复为原版的 `Error` 类型。保存前复用现有会话探测，按原 SFTP 标签重连并检查最终连接与预期主机。36 项针对性的前端用例通过。全量 SFTP 前端用例中，Windows 当前账户创建符号链接的四个夹具返回 `EPERM`。

Windows x64 隔离验收版 `1.2.7` 基于原版 `e9d1ac164` 和 Rust 提交 `449f1b3b9`。NSIS 在当前用户下实际安装。安装包 SHA-256 为 `4DFFD9D73577DE634B70700C9213FD44324D19931C5A3E5DDCC816453A6D4161`。已安装程序和从 NSIS 提取的载荷 SHA-256 均为 `3518ACBB9CC8DBF02E0919621A265CE52DFEEE4D4742ECF11F7614DA7103AEA3`。ConPTY、OpenConsole、Mosh、Eternal Terminal 和 Copilot 资源与前一验收包相同。`--editor-window --remote-editor-window --stream-handoff` 验证本地编辑、远程编辑器掉线后重新认证并保存、窗口往返、Telnet 和串口迁移，以及正常退出。

Windows x64 隔离验收版 `1.2.8` 基于原版 `e9d1ac164` 和 Rust 提交 `4ec19bca7`。NSIS 以当前用户身份实际安装，卸载注册项与程序版本均为 `1.2.8`。安装包 SHA-256 为 `8DBDA40114D8BCB2A0E67351289460DC44E0A9E7A6928F63CAEF839751A7FF34`。已安装程序与从 NSIS 提取的程序 SHA-256 均为 `B8336D2DE177E5CE3F75C022E46E2DDEE6B6F6959A87FBBC89C6091614F1398D`。在已安装程序上通过终端弹窗补全、AI 服务商和公共 HTTPS 请求、自签名设备网页及浏览器隔离、本地与远端独立编辑器、Telnet 和串口标签往返及正常退出。候选包使用独立应用标识，最终交付仍需完成剩余功能和前台验收。

Windows x64 隔离验收版 `1.2.9` 使用同一原版基准与 Rust 提交 `812013397`，经 NSIS 以当前用户身份实际安装，并核对卸载注册项。安装包 SHA-256 为 `7879070C63CE26D9F387620F036884E57D7B715C5AD337A7CDCC372A6B2F60D0`，安装后程序和 NSIS 提取程序的 SHA-256 均为 `6A27E0943BE381ED7FC5B2B12C8D331913D09A9896C9491FC141BA8B978E3F35`。安装版合并验证了外部 MCP 客户端配置及只读工具、Cursor/Grok/Antigravity 的 CLI 会话夹具、SSH 新增算法与跳板、Fig 补全、AI 服务商和公共网页、主机浏览器、本地和远端独立编辑器、Telnet 与串口往返，并核对正常退出。另通过保险库保护性备份与恢复、SSH 私钥口令及证书、端口转发原版界面、脚本记录和执行、跨主机 SFTP 的暂停与程序重启后续传。前一安装版在活动 Windows 会话通过托盘和单实例恢复。全局快捷键和插件授权的前台用例仍待完成，当时系统没有可访问的输入桌面。

同一安装版分别连接真实 xrdp 和 TigerVNC，通过原版标签输入命令，核对了连接日志回放、JPEG 封面和原生保存对话框导出的 WebM。VNC 验证自动录制和手动录制附在同一条连接日志，以及关闭标签时完成保存。并行其他桌面测试时，RDP 首次等待录屏写入连接日志超时，串行复测通过。

在安装版从原版菜单完成 xrdp 的共享文件夹双向读写、剪贴板文件收发及 PNG 截图。共享文件核对 176551 字节，剪贴板接收核对 173711 字节，发送核对 149230 字节和远端 SHA-256，截图尺寸与实时画布一致。

安装版使用原版 `.ncpkg` 夹具验证离线插件激活、命令、设置、数据存储、重启、禁用和卸载。界面验证插件权限、自动补全、日志设置、主题应用和宿主绘制的保险库页面。

Windows 输入桌面后来恢复访问，安装版全局快捷键测试仍未获得 WebView2 主窗口焦点。复测在注册和触发快捷键前退出，尚未确认快捷键行为。

Windows x64 隔离验收版 `1.2.10` 基于原版 `e9d1ac164` 与 Rust 提交 `9bb6baf00`。NSIS 已实际安装，卸载注册项确认版本。安装包 SHA-256 为 `C457ECFB99B3BA603EA1CC69B9B58F1F87C8CB4998BC11529B72BC3255B85303`，已安装与从 NSIS 提取的可执行文件 SHA-256 均为 `D701B2A0CE1E73DD187A4C0FDDCCC0EC18361ED749457F16CFCAF25DB1F74196`。已安装程序通过外部 MCP 客户端配置、隐私别名、SFTP 审批、打开及关闭已保存主机、转发规则与隧道查询，以及 SSH 算法和路由、原版自动补全和正常退出。

Windows x64 隔离验收版 `1.2.11` 基于原版 `e9d1ac164` 与 Rust 提交 `95d7c21b`。NSIS 已实际安装，卸载注册项确认版本。安装包 SHA-256 为 `382CDE6660A592BC4A0ABAEBAADBD317689089D169CA8C83933CD48C06F6ACE0`，已安装与从 NSIS 提取的可执行文件 SHA-256 均为 `88A1A6E8C79D916834636760C2A80662B123ABC4AA46C9C4A1BAEB3D2FECEB36`。安装版通过内置 AI 聊天范围及附件、外部 MCP 原版审批和 SFTP 文件操作、主机打开与关闭、原版端口转发界面、SSH 跳板和算法、串口与 Telnet、双栏文件操作、上传和下载续传及退出。Rust 常规测试 78 项通过，6 项保持忽略，严格 Clippy 通过。

Windows 输入桌面恢复后，`1.2.10` 安装版在真实前台通过全局快捷键注册、隐藏、恢复、从独立设置窗口切回、注册冲突及释放。该次运行的后续通用回归出现 CDP 超时，未据此记录整轮通过。将验收程序的两个专用窗口置前后，同一安装版用真实鼠标将原版 SFTP 面板中的压缩档拖到独立 Explorer 目录，核对了目标内容与源文件字节相同及应用正常退出。

Windows x64 隔离验收版 `1.2.12` 基于原版 `e9d1ac164` 与 Rust 提交 `d578a6df`。NSIS 已实际安装并核对卸载注册项。安装包 SHA-256 为 `AFC430BCB134DB6CC3D60CC7BE38B7388E6400E87EBEAAC942AE68C829C4A4FC`，安装后程序和从 NSIS 提取的程序 SHA-256 均为 `6D894B3031A443B139DAD8C60FD3181A84FBA0B3567C9A711E6596BE273D0F27`。安装版通过前台插件 TCP 与 TLS 确认、证书指纹信任、原连接 TLS 升级、二进制回显和撤销授权，随后通过 PowerShell、SSH、SFTP、Telnet、串口、双栏文件及续传回归并正常退出。

同一安装版另通过 `--external-mcp --ai-scoped-reads --archive-exec --port-forward`。核对了原版工具目录、笔记读取与审批修改、上传归档合并及失败回滚、自动和强制 SCP、原版端口转发界面的启动与停止，以及正常退出。

后续 Windows 调试版合并运行 `--rdp-copy-window --ai-scoped-reads --external-mcp-rdp`。真实 xrdp 的主窗口和复制窗口均返回原版截图。外部 MCP 将图片与脱敏后的元数据分别返回，验证范围外会话被拒绝，并逐一核对图像格式、字节数和截图所属的会话。

Windows x64 隔离验收版 `1.2.13` 基于原版 `e9d1ac164` 与 Rust 提交 `af13d0be`。NSIS 实际安装到含中文和空格的目录，卸载注册项确认版本。安装包 SHA-256 为 `CC674924E3563450BCAB9AA14E7E870D7964ED992BF8367777869FEB5A70F083`，安装后程序和从 NSIS 提取的程序 SHA-256 均为 `56A33E81E13A97C06A814443C79D17053544A342C9E5117958AA75084EE5BA63`。安装版通过主窗口和复制窗口的 RDP 画面及 MCP 图像结果。真实 Claude Code 已将正确的原生程序路径和启动环境写入隔离配置。其状态输出中的无引号安装路径含空格，原版的判定器报出冲突，该轮没有通过外部 MCP 集中验收。

Claude Code 配置判定器现可识别完整的无引号程序路径，并继续验证参数、环境变量和配置范围。原版 SDK 0.3.258 的 CodeBuddy 市场与插件设置在两个隔离配置中逐项比对，确认返回结果、较早保存的配置、启用与禁用以及市场移除行为一致。Windows WebView2 也通过了从已选 CLI 读取 MCP 状态的协议用例。`--external-mcp --ai-scoped-reads --archive-exec --port-forward --codebuddy-settings` 在 Windows 调试构建上通过，包含原版审批卡确认后以 Unicode 路径上传和下载二进制文件、按字节核对内容、接收传输事件及正常退出。

Windows x64 隔离版 `1.2.14` 基于 `66a9e2cf`。实际安装至含中文与空格的目录，卸载登记确认版本，安装包 SHA-256 为 `7B9D291205CD784F383B09A911AC38676C6BF070006B162F98AF027115BAE309`，安装后程序与提取件均为 `35DD7B8C56F14D68CE9766C33502FAFDF3B2C7303F04BED72FBE4F64DC5EF2EB`。安装版通过了真实 Claude Code 的路径识别。实际 CodeBuddy 2.150.0 连接了本地 MCP 服务，但其 `mcp_status` 控制请求返回未支持，原版 SDK 和 Rust 桌面桥均返回空列表。Grok 配置夹具暴露了原判定器对含空格路径的同类问题，导致该轮未完成集中验收。Grok 判定器现在先核对完整的原生程序路径，仍要求参数和环境变量匹配。

外部 MCP 端口转发沿用原版规则管理和 SSH 连接流程。Windows WebView2 验证原版卡片逐次批准创建、修改、复制、启动、停止和删除，拒绝启动时未打开监听端口。用户批准启动后通过回环连接逐字节核对转发数据。原版 Vault 路由和规则测试 116 项通过。

Windows x64 隔离验收版 `1.2.15` 基于 `c40f028e`。NSIS 实际安装在含中文与空格的目录并登记 `1.2.15`，安装包 SHA-256 为 `9FE75D5E347472EB7DA99E8856374C02969ACB5033FB31A5467241DD4BA564F7`，安装后程序与提取件均为 `05051EF0038E3F55C9886BDF97610CF8034C988EB6FB0D47751EECBE0C209709`。在已安装程序运行 `--external-mcp --ai-scoped-reads --archive-exec --port-forward --codebuddy-settings`，通过真实 Claude Code 配置、Codex 与 Grok 配置夹具、Unicode 原生启动器、经过批准的文件传输和端口转发、原版归档操作及应用正常退出。

`--codebuddy-forms` 验证窗口经原版会话事件呈现的 CodeBuddy 表单，覆盖提交、无效输入、重复提交、拒绝、撤下表单以及回复继续流式生成。原版 SDK 0.3.258 附带的 CodeBuddy 2.150.0 在 Windows WebView2 上向回环模型提供 `AskUserQuestion`，模型收到用户所选答案后返回后续回复。原版 CodeBuddy 与 Grok 问答的 50 项测试通过。

Grok ACP 复用同一套原版结构化问题和表单，回环协议验证了会话绑定、答案回传和独立请求权限拒绝。实际 OpenCode v1 命令行在 `--provider-chat --opencode-questions` 验证中向本地模型发送了用户选项，并流式返回后续回复。验证同时覆盖了 OpenCode v1 的连续会话与停止流程。

`--external-mcp --ai-scoped-reads --ai-vault` 在 Windows 验证了原版审批卡中的 Vault 主机创建、修改、SSH 配置预览及导入、保存的命令片段和脚本目标。内置 AI 同时从原版 Vault 读取主机、笔记和转发记录。回环 SSH 测试先通过原版主机密钥界面，再中断已认证的连接，经一次审批在同一个标签页恢复。连接恢复后再次请求重连返回连接已就绪，没有替换标签页。

Windows x64 隔离验收版 `1.2.16` 基于 `800163cd`。NSIS 实际安装在含中文和空格的目录，卸载登记确认版本。安装包 SHA-256 为 `8FF2591A133FEB3B55C53F893B4D2A27BA1685F18745BDA3CFB8860381CBC8C6`，安装后程序与提取件均为 `4372DA470BCC0F2A72077D2C408EF2B605F0DF17E8F83C9350D07612B5BA63B5`。安装版集中验收通过 Vault、回环 SSH 原标签恢复、SFTP/SCP/归档、端口转发、CodeBuddy 真机问答及插件设置、Grok ACP 协议与实际 OpenCode v1 原生问答。应用等待最后的会话日志写入，再正常退出。

`--ai-scoped-reads --ai-terminal-exec` 通过 Windows 实际 WebView2 和 ConPTY。内置 Catty 复用原版命令判断、输出清理和一次性审批卡。隔离聊天、观察模式和拒绝操作都未写入终端。确认后，Unicode 命令在原标签页产生真实输出并返回退出码，内部标记未出现在终端缓冲区。Windows 原版的 Git 分支入口仅在 macOS 和 Linux 打开，窗口背景模糊开关仅在 macOS 显示。

外部 MCP `terminal_execute` 沿用原版工具定义、结果格式和一次性审批卡，与内置 Catty 共用 Rust 终端执行器。须在用户选中的终端逐条确认。Windows 集成测试通过 HTTP 发起执行，核对审批卡显示实际命令、拒绝后没有写入、越界会话无法使用，以及同一 ConPTY 返回中文输出和退出状态。

Windows x64 安装版 `1.2.3` 使用原版 `e9d1ac164` 与 Rust 提交 `dff58eb9`。NSIS 实际安装到含中文及空格的路径，卸载登记显示 `1.2.3`。安装包 SHA-256 为 `18CBDFAD7CC4C15461F1465CA316E6E31539A8477C5B8C013BCC521456A3B8A8`，安装与提取的程序均为 `88456B08F4B6201159166A835F97DB5C7F01419D2458C2D8AAFF8FC6C914DCD4`。安装版通过 `--external-mcp --ai-scoped-reads --ai-terminal-exec --ai-vault --archive-exec --port-forward --codebuddy-settings --codebuddy-forms --acp-chat --provider-chat --opencode-questions`，应用和终端子进程正常退出。原版 Vault 的界面状态异步发布，验收夹具等待读到新记录后再验证内容。同一后端通过严格 Clippy 和 Rust 测试，79 项通过，6 项忽略。安装包的 Authenticode 状态为 `NotSigned`。

同一已安装程序完成实际 xrdp 和 TigerVNC 会话。原版 RDP 标签复制到独立窗口，两边都从真实画面截屏，远程共享驱动器操作与原版一致。VNC 验证了安全连接、远程输入、双向 Unicode 剪贴板、自动和手动录制、连接日志回放及原生导出。分离的 Monaco 编辑器保存了与源文件逐字节一致的内容，覆盖停靠和两次取消关闭。

Windows 安装版另验证了托盘恢复和后台启动、系统全局快捷键与冲突恢复、应用和终端缩放、从原版文件面板实际拖到资源管理器。主机浏览器验证了独立 WebView 的自签名设备页、登录态下载、内联 PDF、同名保护、实际的另存为对话框与取消。插件经原版许可界面跑通 TCP、TLS 和撤销。DPAPI 备份恢复了三种存储格式，SSH 密钥生成、脚本录制和回放及分段上传通过。NSIS 真实卸载移除了它的程序、开始菜单快捷方式和卸载登记，再次安装后程序哈希一致，书签文件哈希也一致。

全量验收仍有差异。Catty 和外部 MCP 的终端执行当前要求逐条确认。外部 Agent 的 Skills + CLI 和插件的委托 Agent 会话尚未接通全部原版操作。自动更新的签名和升级使用隔离源通过，生产更新地址及签名待配置。正式第三方账号、物理串口、Windows Hello 和实体安全密钥仍待相应环境验收。

内置 Catty 接通了同一套原版 Vault 写入接口，包括主机、主机备注、笔记、分组、命令片段、脚本和保存的转发规则。Windows WebView2 调试版用 `--ai-scoped-reads --ai-terminal-exec --ai-vault --ai-vault-writes --external-mcp --port-forward` 验证了原版审批卡、笔记 CRUD 和 Markdown 导入、分组、新旧连接仍可用及应用正常退出。测试在审批期间停止聊天和修改同一笔记，候审操作均未写入。观察模式禁止修改。自动模式可以写入普通笔记，连接配置和操作仍需要确认。先前的安装包回归对应 `dff58eb9`，这项改动的证据来自新调试构建。

内置 Catty 的七个 SFTP 写入与传输接口复用现有 Rust SSH 会话、原版审批卡和传输队列。Windows WebView2 的 `--ai-sftp-writes` 用回环 SSH 验证了中文目录和文本、重命名、权限修改、拒绝删除、二进制上传下载及按字节校验、删除文件和空目录。观察模式和范围外会话无法写入，自动模式的传输仍经一次明确确认。同轮外部 MCP 和原版 SFTP 面板回归共用真实连接夹具。

Windows x64 隔离验收版 `1.2.17` 使用 Rust 提交 `771159d7`。NSIS 实际安装到含中文和空格的目录，登记确认版本。安装包 SHA-256 为 `B83B05AD5AAC3CE2023E31F0722379CE35A80C19A80A5EAA56C6ACD8CC01BE38`，安装与提取的程序均为 `EC9D010F5B8A4E86830161BB52D59AEA48DFC2AD937347D3B705BF48F0525D9C`。同一安装程序通过 `--ai-scoped-reads --ai-terminal-exec --ai-vault --ai-vault-writes --ai-sftp-writes --external-mcp --port-forward --archive-exec`，验证了 Catty Vault 的审批和并发编辑保护、七项逐条审批的 SFTP 写入与传输，以及原版端口转发、外部 MCP、SCP、归档和正常退出。严格 Clippy 通过，Rust 测试 79 项通过，6 项忽略。

内置 Catty 的会话重连、恢复和关闭接入原版标签页处理，共用已有重试上限和连接状态判断。Windows WebView2 的 `--ai-session-actions` 在真实回环 SSH 上断开同一个已认证连接，再经原版审批卡恢复原标签。观察模式拒绝重连并保留原版的会话关闭操作，关闭后原标签和聊天会话清单同步移除。此项验收使用调试构建。

原版 AI 设置中的权限规则可同步到 Rust 宿主。普通 Vault 笔记写入使用原版匹配器，规则变更在下一次写入前生效。Windows WebView2 的 `--ai-vault-note-grants` 验证了精确匹配的笔记可保存、观察模式继续拒绝写入、范围外和已撤销的规则仍显示原版审批。连接和终端操作仍采用各自的审批路径。此项验收使用调试构建。

原版内置 AI 打开保存主机的接口接入了 Rust 的审批和会话范围。Windows WebView2 的 `--ai-host-open` 验证观察模式拒绝打开，经原版卡确认后打开真实回环 SSH 标签，完成原版主机密钥确认，并将同一标签绑定到发起请求的聊天。外部 MCP 随后复用该标签。内置与外部路径均完成真实断线恢复，应用正常退出。此项验收使用调试构建。

Codex App Server 的 MCP 模式沿用原版工具名称和参数，从发起聊天的范围读取终端、文本附件、SFTP 以及 Vault 信息。Rust 在每轮建立独立的回环接口，回复发送给模型前脱敏，原版活动卡显示恢复后的内容。Windows WebView2 的 `--codex-scoped-tools` 验证了并行聊天隔离、读取权限、会话续接、取消及凭据清理。实际安装的 Codex CLI `0.174.0-alpha.17` 成功列出工具并读取同一聊天的终端上下文，该用例未调用模型。与原版 Vault 和外部 MCP 的集中回归均通过，桌面程序为调试构建。

Windows x64 隔离验收版 `1.2.18` 基于原版 `e9d1ac164` 和 Rust 提交 `23dff4539`。NSIS 实际安装至含中文和空格的路径，卸载登记确认版本。安装包 SHA-256 为 `6976C94384146AA3C029D1DD2D62C4BF4653DAE26E3951051672602711FB4ECD`，已安装程序和从 NSIS 提取的程序 SHA-256 均为 `A6B2FA4A0345866829CEB129B5B8D26141371830D3368F08736FCDFC53060202`。`--sdk-scoped-tools --codex-scoped-tools --acp-chat --grok-scoped-tools` 在同一安装版上通过。真实 Claude Code 与 OpenCode v1 通过回环模型服务读取原版选定终端，并在活动卡显示各自的原版工具名称及结果。实际 Codex 列出工具并读回同一范围，Grok 使用 ACP 协议夹具验证附件读取、恢复及取消。

同一安装版集中通过内置 AI 的 Vault、权限授予、单次终端执行、SFTP、主机打开和原标签恢复，以及外部 MCP、原版端口转发界面、SSH、SCP、归档和正常退出。严格 Clippy 通过，Rust 测试 79 项通过，6 项忽略。原版 OpenCode 测试的两项 Unix 路径断言在两个 Windows 检出目录均失败，Windows 原生 OpenCode 会话实际通过上述回环验收。

Windows 调试版的 `--copilot-chat --copilot-scoped-tools` 验证了 Copilot 会话中的原版 MCP 附件读取和活动卡。实际随包 Copilot CLI 加载了同一连接所提供的工具清单。协议夹具通过单次只读授权完成附件调用，并拒绝工具清单之外的调用。会话恢复、取消与桌面正常退出均通过。

同一安装版使用回环服务和原版请求比对，验证 WebDAV 的 Digest、TLS、条件 GET 与非截断恢复，S3 的 HTTP、HTTPS、SigV4 与对象字节，代理设置在直连、HTTP 代理、绕过规则和 SOCKS5 间即时切换。OAuth 回调验证完成态、错误、重试及隔离的原生授权窗口。

Windows 安装版 `1.2.6` 通过 `IdentityAgent pageant` 检测到实际的 PuTTY Pageant 0.83，以临时 Ed25519 身份登录回环 SSH 服务。服务端验证了 Pageant 签名，随后成功打开对应 SFTP 会话。测试结束后退出了专用 Pageant 进程并移除临时密钥。

原版主机浏览器可打开自签名设备页面。Windows 调试版在独立的主机浏览器 WebView2 中恢复这一行为，主应用 WebView 拒绝同一个证书。`--host-browser-tls` 验证页面、跳转、历史、站点图标、书签和原生 PNG 快照。`1.2.6` 在相同页面显示 WebView2 证书错误。正式安装版的该流程仍待集中验收。[WebView2 证书错误事件](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2_14?view=webview2-1.0.2895-prerelease)

Windows 主窗口和独立会话窗口沿用原版的 `Ctrl+=`、`Ctrl+-`、`Ctrl+0` 和界面缩放档位。原版终端焦点跟踪将同组按键交给 xterm。按锚点打开终端弹窗时，以当前 WebView2 缩放比例换算避让区域。用 `node rust/check-windows-terminal.mjs --window-zoom --live-handoff` 在 Windows WebView2 验证了放大、缩小和重置。xterm 获得焦点后，缩放键只改变终端字号。同一轮核对了移动标签页时 PowerShell 进程、环境和滚动内容的保留，以及从弹窗回到原标签页。原版窗口管理的 47 项测试及沿用前端的焦点和快捷键 45 项测试通过。[WebView2 界面缩放](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/winrt/microsoft_web_webview2_core/corewebview2controller?view=webview2-winrt-1.0.3912.50)

关闭分离终端时，原窗口暂时无法接收输出的情况下会保留会话和待重放内容，沿用原版的自动重试和终端显示就绪信号。恢复时从原窗口获取新通道，重放成功后再恢复标签页。新弹窗接管时取消旧弹窗的恢复。Rust 故障注入覆盖了旧通道不可用、退出前的最后输出及新弹窗接管，73 项常规测试通过。原版的交接和输出相关测试通过 109 项，跳过 4 项。Windows WebView2 的 `--live-handoff --window-zoom` 回归再次通过，核对了普通交接、原窗口先关闭及应用退出。

## Windows x64 候选安装验收

基于原版 `e9d1ac164` 和 Rust 提交 `7e7c25b02` 重新构建前端及 NSIS 发布候选包。验收包使用独立应用标识、版本 `1.2.3` 和当前用户安装模式，安装包 SHA-256 为 `58356B764E2C228985FE77E4DB6174DC22903658B4EFEFBFA8A8204C5ED5688C`。实际安装后核对了 Windows x64 可执行文件、ConPTY、OpenConsole、Mosh 和 Eternal Terminal。已安装可执行文件与从 NSIS 提取的载荷 SHA-256 一致，为 `CD503C4700D146C8047EE3947379A48C3E7852D9DA4C5199FE6A27C352D6C7CD`。完成回归后运行自带卸载程序，确认可执行文件和当前用户卸载注册项均已移除。

- 已安装程序通过 PowerShell、Telnet、SSH、多因素认证、代理与跳板、端口转发、串口与 YMODEM 回环、SFTP 与 SCP、归档、上传断点续传、会话日志、脚本及 Windows 进程查询。实际重启后，SFTP 上传从已确认的偏移继续。PowerShell、Telnet 和串口均通过标签页分离及返回测试，分离 Monaco 编辑器保存的文件已核对字节。
- 已安装程序连接 xrdp 和 TigerVNC。RDP 共享文件夹双向读写了同一份文件，复制 RDP 标签页后新窗口可独立输入。RDP 与 VNC 录像均通过原版日志播放和原生导出，VNC 关闭标签页时完成录制保存。原版 Electron 45.5.0 和同一 Windows 安装版均验证了页面缩放会触发尺寸变化，并将焦点恢复到活动终端。旧回归在终端标签内移开焦点后连续发送缩放键，焦点恢复后快捷键按原版规则调整终端字号。修正后的回归通过 Vaults 和 PowerShell 标签分别验证工作区缩放和终端字号，再通过远程桌面、终端交接、编辑器和云同步组合回归。
- 已安装程序通过 WebDAV、S3、代理切换、OAuth 回环授权、AI 服务商请求、保险库备份、深链接参数投递及插件启停。内嵌主机浏览器使用独立的 SSH 连接和会话 Cookie，验证了文件进度、原生另存为、取消、同名保护和内联 PDF。

候选包使用测试应用标识且未签名。当前用户会话仍为 `WTSDisconnected`，系统托盘实际点击、资源管理器拖放和需要前台确认的插件操作仍待在已连接桌面复验。正式更新源和外部 SDK 集成仍需完成并纳入正式安装版验收。

## 验证方式

主机浏览器的 `--host-browser-ssh` 测试使用独立 SSH 服务器、跳板和 HTTP 服务验证路由，关闭面板后核对 SSH 连接和临时浏览目录均已释放。Windows 测试使用单独的 Tauri 应用标识符构建程序，避免 WebView2 共享同一数据目录造成代理参数冲突。Windows 的原版端口转发界面及本地、远端和动态转发也通过回归。macOS 的 SSH 浏览使用系统 WebKit 的代理接口，当前只有 macOS 14 及以上可以启用，原生验收仍待完成。[Microsoft WebView2 数据目录与代理配置](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/webview2-idl?view=webview2-1.0.4258.31) [Apple Network 代理回退](https://developer.apple.com/documentation/network/nw_proxy_config_set_failover_allowed%28_%3A_%3A%29?language=objc)

`--host-browser-downloads` 运行带会话 Cookie 的 HTTP 测试服务，经原生 WebView 验证进度、取消和另存为。Linux 使用临时的 XDG 下载目录。Windows 使用独立 Tauri 标识符构建的测试程序，通过 `NETCATTY_TEST_EXECUTABLE` 指定程序，通过 `NETCATTY_TEST_DOWNLOAD_DIR` 指定 Windows 的实际下载目录。测试使用唯一文件名并在清理前核对文件内容。[WebKitGTK 下载 API](https://webkitgtk.org/reference/webkit2gtk/stable/class.Download.html) [Microsoft WebView2 下载事件](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2downloadstartingeventargs?view=webview2-1.0.3405.78)

`--explorer-reveal` 在 Windows WebView2 调试版从主机浏览器下载面板定位文件，并从终端日志入口定位正在写入的日志。两条路径都通过 Windows Shell 打开资源管理器并核对选中项，覆盖中文、空格与逗号。使用旧版 `1.2.5` 执行同一下载定位场景时，资源管理器未选中目标文件。[Windows Shell 文件选择](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shopenfolderandselectitems)

从新目录运行以下命令。Windows 集成测试在独立的 WebView2 测试配置和本机回环 SSH/SFTP 服务中执行。

```powershell
npm ci --ignore-scripts --no-audit --no-fund
npm run build:rust:frontend
cargo build --locked --manifest-path rust/app/Cargo.toml
cargo test --locked --manifest-path rust/app/Cargo.toml
cargo clippy --locked --manifest-path rust/app/Cargo.toml --all-targets -- -D warnings
node rust/check-windows-terminal.mjs
node rust/check-windows-terminal.mjs --native-log-dialog --restart-resume --archive-exec --keyboard-auth --key-auth --agent-auth --ssh-route --flow-leases --port-forward --system-manager --live-handoff
node rust/check-windows-terminal.mjs --stream-handoff --live-handoff --window-zoom
node rust/check-windows-terminal.mjs --rdp-recording-fixture --vnc-recording-fixture
node rust/check-windows-terminal.mjs --container-system --system-manager
node rust/check-windows-terminal.mjs --accelerators --system-manager
node rust/check-windows-terminal.mjs --editor-window
node rust/check-windows-terminal.mjs --remote-editor --port-forward
node rust/check-windows-terminal.mjs --autocomplete --ai-provider --ai-public-web
node rust/check-windows-terminal.mjs --oauth-callback
rust-anything diff rust/command-path-rs
rust-anything gate rust/command-path-rs
```

Linux 用 `node rust/check-linux-external-links.mjs` 在独立的 X11 显示器上核对网页链接和浏览器授权回调。该测试用 `tauri-driver` 驱动主界面，用 `xdotool` 操作原生浏览器窗口，可通过 `NETCATTY_TEST_EXECUTABLE` 指定程序。

为上述 Linux 测试加 `--google-drive` 可核对八个 Google Drive 桌面操作。OpenSSL 生成的测试证书只由隔离的测试进程信任，原版桥接和 Rust 后端使用同一个模拟服务协议。`--google-drive-ui` 使用单独构建的界面，并通过 `VITE_SYNC_GOOGLE_CLIENT_ID=fixture-desktop-client` 和 `VITE_SYNC_GOOGLE_CLIENT_SECRET=fixture-desktop-secret` 注入测试配置。它在已解锁的独立 GNOME Keyring 会话中验证原版界面同步和重启。正式安装包沿用原版账号配置来源。

`--onedrive` 使用相同的测试方式核对七个 OneDrive 桌面操作。`--onedrive-ui` 使用 `VITE_SYNC_ONEDRIVE_CLIENT_ID=fixture-onedrive-client` 单独构建的界面，验证原版设置页授权、加密上传、系统凭据存储及重启。两个云服务分别运行测试，使用各自的证书信任范围。

`--github` 使用隔离 HTTPS 服务核对 GitHub 设备授权、私有 Gist 原始内容、资料和 Gist REST 操作，并从 WebView 取消延迟响应的轮询。

Windows 和 Linux 测试脚本的 `--webdav` 用真实回环服务比对原版 WebDAV 请求和远端文件。Linux 的 `--webdav-ui` 还在独立 GNOME Keyring 会话中经原版设置页连接、同步并重启。测试证书和凭据由测试进程临时生成，界面使用正常构建。

Windows 和 Linux 测试脚本的 `--s3` 用真实回环服务对照对象操作，请求在到达服务后独立校验 SigV4。Linux 的 `--s3-proxy` 核对虚拟主机模式及代理请求，`--s3-ui` 在独立 GNOME Keyring 会话中验证原版设置页连接、加密上传和重启。测试使用临时端点及凭据。

Windows 和 Linux 测试脚本的 `--network-proxy` 对照原版代理设置与 Rust 客户端发出的 HTTP、HTTPS 和 SOCKS5 请求。Windows 用 `node rust/check-windows-terminal.mjs --network-pac --s3 --webdav --ai-provider` 集中验证了代理路由和相关桌面功能。回环 PAC 脚本按完整 HTTP 地址选择代理，WebDAV、S3 与 AI 服务商检查均核对了实际流量。Linux 的 `--network-proxy-ui` 还经设置页实际选中自定义代理及填写地址和绕过列表。Linux 的 `--provider-custom-proxy` 配合 `--google-drive`、`--onedrive` 或 `--github` 运行，在各自隔离的 HTTPS 服务前配置 HTTP 代理。[WinHTTP PAC 解析接口](https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpgetproxyforurlex)

Windows 和 Linux 测试脚本的 `--ai-provider` 使用隔离的本地模型服务和 HTTP 代理。Linux 的 `--ai-provider-ui` 还在独立 GNOME Keyring 会话中验证原版设置页的连接测试和模型选择。两平台分别通过 35 和 36 项 Rust 单元测试及严格 Clippy。

Windows 的 `--ai-public-web` 通过原版桥接获取公共 HTTPS 响应，并验证公开网页和模型请求分别使用各自的目标校验规则。自定义 HTTP 代理收到已校验的 IP 和端口，目标站点的 TLS 仍使用原始主机名。该测试以证书覆盖 IP 的公开站点验证实际请求，因为当前系统 DNS 为普通域名返回代理合成地址。普通私网、环回、链路本地和特殊用途地址均被拦截，包括重定向目标。[IANA IPv4 特殊用途地址](https://www.iana.org/assignments/iana-ipv4-special-registry) · [IANA IPv6 特殊用途地址](https://www.iana.org/assignments/iana-ipv6-special-registry)

托盘的 `--tray-lifecycle` 测试核对原生窗口的可见状态，并验证再次启动复用现有进程。Windows 关闭到托盘的测试还与编辑器关闭确认及日志写完后退出的回归一起运行。Linux 使用同一 X11 和 D-Bus 会话，DEB 声明了托盘的 Ayatana AppIndicator 运行时依赖。Windows 和 Linux 分别通过 36 和 37 项 Rust 单元测试及严格 Clippy。原版托盘位置和自启动的 45 项基准用例，以及设置和 App Lock 界面的 29 项回归用例在 Windows 上通过。[Tauri 系统托盘](https://v2.tauri.app/learn/system-tray/)，[Tauri 单实例启动](https://v2.tauri.app/plugin/single-instance/)

`--hidden-start` 通过实际桌面进程参数验证后台启动。Windows 调试 NSIS 已生成，提取的程序通过该测试及托盘回归。卸载脚本在正常卸载时清理指向该安装目录的启动项和批准记录，更新模式下保留原设置。Windows 和 Linux 各通过 37 项 Rust 测试及严格 Clippy。[原版 Windows 启动项实现](https://raw.githubusercontent.com/electron/electron/v45.5.0/shell/browser/browser_win.cc)，[Apple Service Management](https://developer.apple.com/documentation/servicemanagement/smappservice?language=objc)，[Tauri NSIS 钩子](https://v2.tauri.app/reference/config/#installerhooks)

`--global-hotkey` 通过操作系统的按键事件验证主窗口切换。Windows 和 Linux 各通过 38 项 Rust 单元测试及严格 Clippy，原版快捷键桥接、设置和焦点恢复共通过 75 项基准用例。[Tauri 全局快捷键](https://v2.tauri.app/plugin/global-shortcut/)

Mosh 的 `--mosh` 测试通过本地 SSH 测试服务启动真实的 `mosh-server`。Windows 测试使用 `NETCATTY_TEST_MOSH_CONTAINER` 指定临时容器，并将容器 UDP 端口 60137 映射到本机回环地址。Linux 直接在同一隔离桌面中运行服务器。Windows 和 Linux 各通过 39 项 Rust 测试和严格 Clippy。随包客户端沿用原版资源下载流程，Windows x64、Linux x64 和 macOS 通用版本的发布归档通过 SHA-256 核对。Windows 调试 NSIS 已核对包含 `mosh/win32-x64/mosh-client.exe`。[MoshCatty 0.1.8](https://github.com/binaricat/MoshCatty/releases/tag/moshcatty-0.1.8)

Eternal Terminal 的 `--et` 测试在 Windows 和 Linux 上使用发布版 `et` 6.2.10 连接 Ubuntu 的 `etserver` 7.1.1，核对凭据交换没有出现在终端输出中。Windows 测试用调试 NSIS 提取的程序，将临时容器的 ET 端口映射到回环地址。Linux 在隔离桌面中运行服务端，调试 DEB 已核对包含可执行客户端。单跳测试另启动独立的目标服务进程。Windows 和 Linux 各通过 40 项 Rust 单元测试和严格 Clippy。`rust-anything` 比对了有效 ET 端口范围内的 14 个原版参数用例和 3 个边界拒绝用例，通过 100 个补充用例。随包客户端的四种原版发布归档已通过 SHA-256 核对。[Netcatty ET 客户端发布](https://github.com/binaricat/Netcatty-et-bin/releases/tag/et-bin-6.2.10-1)

ZMODEM 的 `--zmodem` 测试通过 `NETCATTY_TEST_LRZSZ` 提供真实 `rz` 和 `sz`。Windows 使用 `NETCATTY_TEST_LRZSZ_CONTAINER` 指定提供接收端的临时 Linux 环境。Linux 的 `--zmodem-dialog` 测试在隔离 X11 桌面中操作原生目录选择器。测试核对 SHA-256，检查中断恢复时协议字节没有进入正文。开始帧的分类以原版十六进制解析为基准，经 `rust-anything` 验证 10 个录制样本和 99 个补充样本。原版 ZMODEM 辅助模块的 94 项测试也已通过。[zmodem2](https://docs.rs/zmodem2/0.7.3/zmodem2/) [lrzsz](https://ohse.de/uwe/software/lrzsz.html)

Linux WebKitGTK 的 `--pty-zmodem` 测试核对本地 Bash 和 Eternal Terminal 中通过 PTY 传输的 227321 字节文件和空文件。测试检查上传后的命令输出，以及本地进程退出前的最后一段输出与退出码。Mosh 测试用真实 `rz` 观察到终端输出缺少开始帧的控制字节，验证取消待定上传后恢复命令输入。保留的前端拖放代码通过 25 项测试，其中包括 Mosh 和 Eternal Terminal 的 SFTP 回退路径。Windows 和 Linux 各通过 43 项 Rust 单元测试和严格 Clippy。[Mosh 屏幕状态同步](https://mosh.org/#techinfo)

Windows WebView2 调试版验证了 SFTP 下载在重连后维持原计划的字节数，并接受旧版保存的快照 SHA-256 与整文件 SHA-256。远端文件后来增长时，零字节快照仍生成空文件。远端同时改写已读取内容并追加时，完成前的校验会保留原有目标文件。原版的 4 个快照用例通过，旧安装版复现了续传把新增尾部写进本地文件的问题。

Windows WebView2 调试版通过 `--sftp-relay` 连接两台独立的回环 SSH 服务。下载到本地临时文件和上传到目标主机分别记录偏移，两段均通过暂停和连接失败后续传。测试核对了目标端首个续传写入偏移、文件字节、原有目标权限及取消后的临时文件清理。中转文件损坏时，测试确认原有目标文件保持完整。原版的 3 个相关传输用例通过，旧调试版复现了只报告 `direct` 阶段的问题。

Windows 调试版合并运行 `--sftp-relay --restart-resume`，在跨主机上传暂停后关闭应用并启动新进程。测试重新连接两台回环 SSH 服务，向原版桌面桥接提交之前收到的检查点，核对程序重用原有中转文件、目标首次写入从原上传偏移开始、最终内容和修改时间一致，以及完成后清除中转文件。

文件复制会沿用传输开始时读取的源修改时间，并按原版的比较规则取整到秒。Windows WebView2 用例从双栏界面复制本地目录，并核对普通 SFTP、跨主机 SFTP、SCP 和双向混合 SCP/SFTP 的文件字节与修改时间。Rust 对仍持有的本地暂存文件句柄设置修改时间，避免重打开最终路径。原版在本机部分本地用例中返回 `EPERM`，远端元数据超时和本地目标替换的用例通过。合并运行 `--archive-exec --sftp-relay --restart-resume` 通过。

打包下载沿用原版设置、SSH tar 协商和逐文件回退。Windows 版 Rust 宿主可以在支持硬链接的文件系统上完成打包下载，测试已验证目标冲突时保留原有文件，并拒绝不完整的归档。

压缩上传由 Rust 生成 TAR.GZ，并通过现有 SFTP 或 SCP 连接上传。Windows 回环服务逐字匹配原版的 SSH 解压命令，验证了中文文件、新旧文件合并、空目录、系统元数据筛除、解压阶段延期暂停和损坏归档的回滚。SFTP 路径还验证了上传阶段的暂停和续传。

SCP 沿用原版对传输控制的约定，取消后从头重试。上传先写入远端临时文件，确认大小和目的文件状态后再替换。中途取消的下载已验证能保留之前的本地文件。回环测试用原版命令核对目录、元数据和文件收发。

SSH 交互式认证沿用原版弹窗。测试验证了后续认证提示不会收到保存的登录密码，回答数不匹配时弹窗可以继续使用，取消后旧请求无法提交。TOTP 通过标准时间向量和原版实现生成的验证码比对。

`--key-auth` 使用 OpenSSH 的 `ssh-keygen` 生成测试密钥，验证用户证书及其密钥签名，并检查选错私钥时会拒绝登录。口令保存测试使用隔离的应用配置。

`--system-manager` 同时运行监控验收。主机监控的 macOS 负载查询和 Linux BusyBox 磁盘回退还通过了 Git Bash 与 AWK 的命令测试，系统工具输出来自测试夹具。

`--container-system` 使用 Docker Desktop 的 `desktop-linux` 上下文和已存在的 `catthehacker/ubuntu:act-latest` 镜像创建无网络的测试容器，并验证临时镜像标签。该选项还要求 `kubectl` 在 PATH 上。测试进程的 kubeconfig 和发现缓存位于独立临时目录，Kubernetes 请求发送至回环测试服务。

`--accelerators` 使用安装在 Windows 上的 `nvidia-smi` 核对本地显卡，并经回环 SSH 向原版侧栏提供测试数据。关闭该测试的本地终端还覆盖没有渲染器应答时的 ConPTY 清理。

`--rdp-fixture` 使用 `NETCATTY_RDP_FIXTURE` 指定名为 `netcatty-rust-linux-` 加八位十六进制字符的 Ubuntu 容器。在装有 xrdp、xorgxrdp、xterm、openbox、socat 和 OpenSSL 的一次性测试容器中运行 [xrdp 测试服务脚本](xrdp-test-server.sh)。Windows 测试经回环转发连接该服务，并在关闭标签前验证远端键盘输入。

`--rdp-copy-window` 从原版 RDP 标签右键菜单复制会话，在第二个 WebView 完成真实 xrdp 登录和输入，确认两个窗口拥有不同会话标识。关闭复制窗口后原窗口保留，整个应用最终正常退出。Linux 用 WebKitWebDriver 从同一菜单复制 Bash 会话，并验证只关闭复制窗口。Windows 复测正在运行的终端迁移，源窗口关闭后 PowerShell 继续输入，最后一个窗口关闭时应用和 PowerShell 一同退出。

`--vnc-fixture` 使用 `NETCATTY_VNC_FIXTURE` 指定同样命名的一次性 Ubuntu 容器。在装有 TigerVNC、xterm、openbox、socat、xclip 和 OpenSSL 的容器内运行 [VNC 测试服务脚本](vnc-test-server.sh)。Windows 测试经回环转发连接 TigerVNC，覆盖原版画布、鼠标聚焦、键盘、证书确认和关闭标签，再单独验证协议层的只读、分辨率和剪贴板。Linux 使用 Xvfb，通过 WebKitGTK 原版界面保存并打开测试主机，验收 TLS 连接、画面、键鼠输入及标签关闭。

VNC 保留原版 Canvas 和 WebSocket 消息格式。Rust 使用固定版本的 DeskVNC RFB 解码及认证库，桌面宿主负责会话所有权、证书确认及 SSH 路由。库采用 MIT 或 Apache-2.0 双许可。[DeskVNC 源码及许可](https://github.com/psmux/DeskVNC/tree/74aba77c60f73ce9fc81465159896a1a2380b513)

Windows 与 Ubuntu 均通过 25 项 Rust 单元测试，其中 TightPNG 用例核对像素和相邻矩形的边界。Ubuntu 的 Node.js 20.19.6 通过原版远程桌面和连接探测的 26 项基准用例。

`--rdp-system-client` 使用同一 xrdp 测试容器。Windows 验证系统客户端打开指定 RDP 文件并显示原生确认，核对临时 Credential Manager 条目的创建、同名原有凭据的保护和进程退出后的清理。测试另外经同一 SSH 转发完成 xrdp 协商，并验证停止后监听端口关闭。系统确认涉及当前 Windows 账户的首次 RDP 文件安全设置，保留该确认供账户所有者选择。Ubuntu 在隔离的桌面配置中从原版主机右键菜单打开 RDP 文件和 VNC 链接，并核对关联程序收到的内容。[Microsoft 的 RDP 文件安全确认说明](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/remotepc/understanding-security-warnings)

`--rdp-clipboard-save` 在 Windows WebView2 经真实原生保存对话框验证单次保存、分块保存、取消、截断拒绝和临时文件清理，并逐字节核对内容。与 `--rdp-fixture` 或 `--rdp-clipboard-fixture` 同时启用时，还从原版 RDP 截图菜单保存真实 xrdp 桌面的 PNG 并核对画布尺寸。Windows 和 Ubuntu 的 Rust 用例也核对了取消时已有文件与传输期间新建文件的保护。

`--rdp-clipboard-fixture` 在 Windows WebView2 调试版通过原版剪贴板菜单连接 xrdp 0.9.24。通过原生另存为接收的 173711 字节与源文件一致。通过文件选择控件发送的 149230 字节在远端核对了 SHA-256。与 `--rdp-clipboard-save` 同轮验证了截图和取消保存。240 项 IronRDP 剪贴板用例及 39 项前端用例通过。容器需要 `xclip`、`fuse`（提供 `fusermount`）、`/dev/fuse` 和 FUSE 挂载权限。会话关闭文本剪贴板同步时仍发送文件传输所需的首次格式通告。WebView 按 IronRDP 的字段约定请求分块数据。xrdp 0.9.24 在未协商锁定时仍发送零剪贴板数据 ID，IronRDP 补丁仅在该情况下按无锁请求处理。[IronRDP 格式通告](https://github.com/Devolutions/IronRDP/blob/293cb4bee90baddfd7b8ea08d2f46e31947a3888/crates/ironrdp-cliprdr/src/lib.rs#L873-L891) · [xrdp 文件读取请求](https://github.com/neutrinolabs/xrdp/blob/v0.9.24/sesman/chansrv/clipboard_file.c#L514-L542)

`--rdpdr` 在 Windows WebView2 将共享驱动器操作与原版后端对照，核对中文文件名、按偏移读写、文件时间、目录枚举、卷信息、只读切换、截断、关闭时删除和会话重置。`--rdp-drive-fixture` 额外要求为 xrdp 测试容器启用 FUSE。Windows 的原版共享文件夹菜单显示了保存的目录，xrdp 挂载后读取了 176551 字节，并通过 RDPDR 创建新文件把相同数据写回本地。仅查询属性时使用 xrdp 0.9.24 能识别的文件不存在状态，使远端程序可以创建新文件。Windows 和 Ubuntu 各通过 32 项 Rust 单元测试，Ubuntu 的原版 RDPDR 基准通过 9 项测试。[xrdp 0.9.24 文件属性查询](https://github.com/neutrinolabs/xrdp/blob/v0.9.24/sesman/chansrv/chansrv_fuse.c#L1044)

`--recording-bridge` 核对原版 WebM 时长修补后的完整字节、浏览器 Range 响应、回放授权、JPEG 缩略图和文件清理。`--rdp-recording-fixture` 和 `--vnc-recording-fixture` 分别录制 `NETCATTY_RDP_FIXTURE` 和 `NETCATTY_VNC_FIXTURE` 容器内的远程桌面，并从原版连接日志播放和导出。Windows 默认调试程序在临时目录保存测试录像和导出文件，测试会核对实际写入路径。Ubuntu 通过 `node rust/check-linux-recordings.mjs` 驱动 WebKitGTK，验证画布采集及回放。该测试使用 `tauri-driver` 和 `WebKitWebDriver`，可通过 `NETCATTY_TEST_EXECUTABLE` 指定程序。

录屏保留 WebM 下载格式。Ubuntu 24.04 的 WebKitGTK 使用 GStreamer 1.24.2 时会选择 MP4。Rust 先移除旧 `mp4mux` 重复发出的相邻容器头，再调用 FFmpeg 转为 WebM。调试版 DEB 已检查系统包依赖，实际安装后通过画布录制与播放测试，并完成卸载。录屏源码通过 `rust-anything record` 采集了 239 个原版时长处理用例。Windows 和 Ubuntu 各通过 33 项 Rust 单元测试。[WebKit 的 GStreamer 录制实现](https://chromium.googlesource.com/external/github.com/WebKit/webkit/+/d908463e14d12fda5a42a1d3fb9cbf61041fd261/Source/WebCore/platform/mediarecorder/MediaRecorderPrivateGStreamer.cpp)

原版 OSC 7 脚本用例在 Windows 运行时依赖 `/bin/sh` 和符号链接权限。基准目录复现了相同的失败。Windows WebView 已比对 Rust 命令通道的输出和状态码，仍需在 Unix 上验证终端初始化脚本和当前目录跟踪。

`--tmux-fixture` 使用环境变量 `NETCATTY_TMUX_FIXTURE` 指定装有 tmux 和 Python 3 的一次性 Ubuntu 容器。该容器以 `netcatty-rust-tmux-` 加八位十六进制字符命名。测试通过回环 SSH 调用容器中的命令，并与原版解析器比对。

可用 `NETCATTY_TEST_EXECUTABLE` 指定从 Windows 安装包提取的程序，使用同一套 WebView2 回归用例。

`pathLikeCommand.cjs` 的两项函数通过 `rust-anything` 的 32 个录制用例和单元门槛。通过 N-API 调用的基准平均约慢 5 倍。这份比对用于后续宿主代码移植，桌面程序无需加载该 N-API 测试绑定。

整仓工具扫描把前端和开发脚本也计入验收项。最新检查仍报告 13,980 个未覆盖条目和 6 个待确认类别。未豁免任何条目。

## Windows x64 产品审查

2026-12-11 的 Windows 交付基准为原版 `e9d1ac164` 和 Rust 宿主 `9b31cd2e`。安装包版本为 1.2.3。交付范围为 Windows 的非 AI 功能，继续使用原版界面和操作方式。AI、应用内检查更新、macOS 和 Linux 另排期。

安装包在本机通过 NSIS 从空配置安装到了当前 Windows 用户的程序目录。已核对安装文件与归档载荷一致，包内含 ConPTY、Mosh 和 Eternal Terminal。安装包未作 Authenticode 签名。

| 校验 | SHA-256 |
| --- | --- |
| Windows x64 安装包 | `D609C534DF479E619B9652FF4148182810E5C3D296EDE2524954B06414884E7E` |
| 实际安装的桌面程序 | `6AFCCDE65804439D35E81224AB56FED794534DBDDDAF9D2FCF7BBC58E882E23B` |

首次启动打开空 Vault。通过原版界面创建 SSH 主机和设置外观，退出重开后用保存的主机完成连接。Windows 原生剪贴板的 `CF_HDROP`、`FileNameW`、`FileName` 在安装版与原版逐项比对，核对了中文路径、文件及目录、去重和失效路径。RDP 实测得到与原版相同顺序及字节的服务器证书、签发证书和根证书。

资源管理器菜单在与原版共存时显示 `Open in Netcatty Rust`。验收核对了两个注册表入口、原版入口保留和从 Unicode 目录启动 PowerShell。SSH、Telnet、JumpServer 链接及 PuTTY、SecureCRT 参数在安装版通过，应用锁会将请求留到解锁再交给界面。

同一最终安装包通过了本地终端、SSH 多因素认证与 Agent、Telnet、串口协议、Mosh、Eternal Terminal、SFTP/SCP、传输续传、端口转发、tmux、脚本、监控和容器管理。实际连接 xrdp 与 TigerVNC 验证了键鼠、共享目录、剪贴板、录屏回放及导出。主机浏览器、插件安装及 Vault 插件页面、WebDAV、S3、OAuth 回调和 Vault 备份恢复通过安装验收。Windows 原生保存对话框、在资源管理器定位文件及应用和终端分开缩放也在最终包上通过。

同一轮的上一安装候选 `b5ee88b9` 在已连接的 Windows 桌面通过了托盘、全局快捷键、资源管理器原生拖放和插件 TCP/TLS 的前台授权。最后的生产改动为资源管理器菜单注册及对应的卸载清理。最终安装包验证了两套菜单可并存。最终轮的远程桌面会话断开，托盘恢复的可见窗口检查超时，其他前台用例也采用上一候选在已连接桌面上的实测结果。

安装版已核对 Windows Hello 的系统可用状态和串口发现。Windows Hello 实际解锁、实体安全密钥、物理串口对端、真实云账号和 Windows RDP 服务端留待相应环境实测。

前端构建、严格 Clippy 和 79 项 Rust 测试通过，6 项测试保持忽略。后续同步上游以已验收提交为比较基准。共用界面直接合入，有变化的桌面桥接按原版行为验收。
