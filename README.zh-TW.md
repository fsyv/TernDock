<p align="center">
  <img src="docs/assets/brand/terndock.png" alt="TernDock" width="112" height="112">
</p>

<h1 align="center">TernDock</h1>

<p align="center">
  <a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja-JP.md">日本語</a>
</p>

感謝 [Netcatty](https://github.com/binaricat/Netcatty) 的作者 [binaricat](https://github.com/binaricat) 和[所有貢獻者](https://github.com/binaricat/Netcatty/graphs/contributors)。TernDock 是 Netcatty 的分支，沿用了它的主機管理、終端機、檔案傳輸和分頁介面。

TernDock 在此基礎上加入了對 [Sunshine 基地版](https://www.alkaidlab.com/) 的支援。你可以在同一個視窗用 SSH 查看伺服器記錄、用 RDP 存取 Windows 桌面，再切換到 Sunshine 連上遊戲電腦。

[下載最新版](https://github.com/fsyv/TernDock/releases/latest) · [版本記錄](https://github.com/fsyv/TernDock/releases) · [回報問題](https://github.com/fsyv/TernDock/issues)

## 選擇連線方式

TernDock 適用於 Windows 與 macOS。你可以將不同用途的主機存放在同一份清單中，按兩下主機即可連線，再透過分頁切換工作階段。

| 你想做什麼 | 連線方式 |
| --- | --- |
| 登入伺服器、分割終端機畫面、查看記錄 | SSH |
| 在本機與伺服器之間上傳、下載檔案 | SFTP |
| 存取 Windows 遠端桌面 | RDP |
| 連上已啟用螢幕共享的 Mac 或其他 VNC 主機 | VNC |
| 串流遠端桌面、操作繪圖軟體或玩遊戲 | Sunshine 基地版 |

## 下載與安裝

在[最新版本](https://github.com/fsyv/TernDock/releases/latest)頁面的 **Assets** 中，依本機的作業系統和處理器選擇安裝檔。每個版本都包含 Sunshine 用戶端。

| 本機系統 | 檔名結尾 | 安裝方式 |
| --- | --- | --- |
| Windows x64（AMD64） | `_x64-setup.exe` | 執行安裝程式 |
| macOS 13 以上，Apple 晶片 | `_arm64.dmg` | 開啟磁碟映像檔，將 TernDock 拖入「應用程式」 |
| macOS 13 以上，Intel 處理器 | `_x64.dmg` | 開啟磁碟映像檔，將 TernDock 拖入「應用程式」 |

**Windows** 可在「設定 → 應用程式 → 檢查更新」中升級。TernDock 會在安裝前驗證更新套件的簽章。安裝程式目前沒有 Windows 發行者憑證。

**macOS** 需手動下載新版 DMG，取代「應用程式」中的舊版。應用程式使用臨時簽章，尚未經過 Apple 公證，首次開啟時若提示無法驗證開發者，請先確認安裝檔的來源與完整性，再參閱 [Apple 的安全開啟指南](https://support.apple.com/zh-tw/102445)。

## 第一次連線到 Sunshine

在**遠端電腦**執行 [Sunshine 基地版](https://www.alkaidlab.com/)，在**本機**執行 TernDock。請先確認遠端已允許配對，且應用程式清單中有「桌面」（Desktop）。

1. 按一下「新增主機」，在通訊協定分頁選擇 **Sunshine**。也可以從按鈕旁的下拉選單直接選擇 Sunshine 遠端桌面。
2. 填寫遠端位址與基礎連接埠（預設為 `47989`），儲存後按兩下主機。
3. 保持 Sunshine 分頁開啟。在遠端的基地版管理頁面，找到最新的 TernDock 配對要求，輸入分頁顯示的 PIN。配對期間可以切換到 RDP 分頁或瀏覽器。
4. 配對成功後回到 Sunshine 分頁。下次按兩下這台主機即可直接進入桌面。

解析度和影格率可在串流工具列調整，其他選項在「更多」中。**每台主機會分別記住設定**，例如辦公電腦使用 4K 30 FPS，遊戲電腦使用 1080p 120 FPS。實際效果取決於兩端的硬體和網路環境。

- **PIN 過期**時，請重新配對，將新的 PIN 輸入最新的配對要求。
- **從 RDP 切換後黑畫面**時，先中斷同一台主機的 RDP 連線，再單獨連上 Sunshine，並確認遠端正在擷取哪一個螢幕。
- **多螢幕與編碼**　目前可在單一串流中切換擷取的螢幕，尚未支援同一主機的多路獨立延伸螢幕。macOS 用戶端目前使用 H.264。

詳細說明請見 [Windows 串流指南](docs/features/sunshine-windows.md)和 [macOS 串流指南](docs/features/sunshine-macos.md)。目前開發與測試以基地版為主，官方原版 Sunshine 尚未驗證。

## 透過 MCP 控制遠端桌面

授權後，Codex 等支援 MCP 的用戶端可以透過 TernDock 檢視已連線的遠端桌面，並操作遠端應用程式。即使將 TernDock 最小化，遠端操作也能在背景繼續，不影響本機鍵盤和滑鼠的使用。

在「設定 → AI → 外部 MCP」中選擇本次啟用或持續啟用。完全結束應用程式後，本次啟用的授權就會失效。只需查看畫面時，可以使用僅檢視模式。

[Windows 設定方式](docs/features/desktop-mcp-windows.md) · [macOS 設定方式](docs/features/macos-mcp.md) · [權限與隱私](docs/features/external-mcp-privacy.md)

## 開發與回報問題

TernDock 使用 Rust、Tauri 和 React 開發。專案不定期更新，視需要同步上游變更。

以 `1.2.3.9` 為例，前三段 `1.2.3` 對應 Netcatty 上游版本，最後的 `9` 是 TernDock 的修訂號。

- **從原始碼建置**　[Windows 建置與發布](docs/windows-release.md) · [macOS 開發與建置](docs/macos-development.md)
- **回報問題**　請在 [Issues](https://github.com/fsyv/TernDock/issues) 附上作業系統、TernDock 版本、連線方式與重現步驟。上傳螢幕截圖或記錄前，請遮蔽主機位址、帳號、PIN 和金鑰。

## 授權與致謝

本專案採用 [GPL-3.0-or-later](LICENSE) 授權。感謝 Netcatty、Sunshine 基地版和 Moonlight 社群。串流程式碼的來源與授權請見[第三方軟體說明](rust/sunshine-player/THIRD_PARTY_NOTICES.md)。

[隱私權政策](PRIVACY.md) · [簽章說明](CODE_SIGNING_POLICY.md) · [圖示原始檔](docs/assets/brand/README.md)
