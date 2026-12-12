# TernDock 迁移决定

## 保留产品界面

新工程位于独立目录。桌面宿主采用 Tauri 和系统 WebView，复用 React、xterm.js、样式和静态资源。已合入的原版版本和 Windows 安装验收版本记在 [迁移记录](MAP.md)。

## 替换桌面宿主

通过 `window.netcatty` 保留前端调用约定。原有 Electron 源码在迁移目录中用于核对和录制基准行为。Rust 宿主运行时直接加载前端构建产物。

主机浏览器将网页放在原界面内的独立 WebView。项目固定使用本地维护的 Tauri 2.13.0。补丁让同名的主 WebView 在附加子视图后继续处理桌面命令和窗口查询。网页子视图没有桌面命令权限。

本地维护的 Wry 0.58.2 补丁仅对 Windows 和 Linux 的主机浏览器网页关闭 Wry 自带下载处理。Rust 接管原生下载事件，用网页现有的浏览会话下载。文件先写入下载目录下的独立临时目录，完成后在同一卷发布，遇到同名文件时生成新名称。关闭面板时先请求浏览引擎取消下载，再释放子 WebView。

## 最终验收

本次交付 Windows x64 的非 AI 功能，沿用原版界面和操作方式。AI、应用内检查更新、macOS 和 Linux 进入后续工作。可独立调用且行为有变化的移植单元对照原版记录行为。Windows 桌面入口和系统集成在同一份发布安装包上集中验收。

Windows 交付按全新安装验收，升级后允许从空配置开始。用这次安装中新建的主机和设置核对正常退出再打开的保存行为。用户主动导入备份沿用原版入口。

## 同步原版

`Netcatty-Rust` 的 `origin` 指向同目录下的 `Netcatty`。在 `Netcatty` 执行 `git pull` 后，在 Rust 迁移分支获取 `origin/main`，对照上次合入的原版提交检查差异，再合入新的提交。原版共用模块直接合入。涉及 Electron 桌面行为的变更同时更新对应的 Rust 实现和验收记录。

生成候选安装包前确认这次使用的原版提交和 Rust 提交。安装验收通过后记录包的哈希及对应提交。原版目录继续独立跟踪上游。

Windows x64 安装包使用 [`tauri.release.windows.json`](app/tauri.release.windows.json)。安装名为 `TernDock`，以当前 Windows 用户安装。版本由 fork 的四段正式标签 `vX.Y.Z.R` 提供。前三段对应上游正式版，末段为 TernDock 修订号。签名和 Tauri 清单使用 `X.Y.Z+R`，更新检查按四段数字顺序比较。

打包前在构建目录准备 Windows x64 的 Mosh 和 Eternal Terminal 实际文件。NSIS 资源遍历会跳过指向这些目录的 Windows 目录联接。安装后核对客户端文件和随包 ConPTY 资源，并用安装得到的程序验收。

## TernDock Windows 品牌

Windows 发行包使用产品名 `TernDock`、应用标识 `app.terndock.desktop` 和可执行文件 `terndock.exe`。资源管理器菜单使用 TernDock 独立的注册表项。第三方插件、Vault 和终端协议沿用上游格式。

`npm run pack:rust:windows` 准备 Windows 的 Mosh 和 Eternal Terminal 资源并构建 NSIS 安装包。设置页与签名更新渠道使用 `fsyv/TernDock`。发布步骤见 [Windows 发布指南](../docs/windows-release.md)。

[图标原稿与 Windows 资源](../docs/assets/brand/README.md)
