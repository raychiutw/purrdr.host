# ADR-0040:沒有 herdr 也能連線,由主機服務代為安裝與啟動

日期:2026-12-22
狀態:已決定(raychiutw/purrdr.host#432;官方安裝腳本與 herdr 0.9.5,macOS 實測)。

## 背景

`hello` 要先 ping 到 herdr 才回 `welcome`,所以沒裝或沒啟動 herdr 的主機,app 只拿得到 `herdr_unavailable`,
分不出原因,也沒有辦法幫使用者處理。

## 決策

- **只對看得懂的 app 改行為**:`hello` 帶 `accepts_herdr_state` 時,herdr 不能用也回 `welcome`(`herdr` 給空值),
  加上 `herdr_state` 與 `host_os`,`herdr_unavailable` 錯誤也附 `herdr_state`。沒帶的 app 收到的回應不變。
- **狀態不猜**(`herdr_setup::readiness`,`purrdr status` 也用它):有回應是 `ready`;沒有人在聽才找執行檔,
  找到是 `not_running`、確定沒有是 `not_installed`;連得上但不回應、沒有權限讀、不知道家目錄都是 `unknown`。
  找的位置與主機服務實際執行 herdr 時相同(含 Homebrew 等安裝位置)。
- **一個動作**:`herdr.setup`(x-write:唯讀與待核准裝置拒絕、寫稽核)依狀態安裝再啟動、只啟動或什麼都不做;
  `herdr.setup.status` 查進度。進度用輪詢,不推送;工作不掛在連線上,斷線後繼續,同時只跑一個。
- **安裝只跑官方固定網址**(`herdr.dev/install.sh`、`install.ps1`,訊息不收任何參數):只走 HTTPS、不跟轉址、
  下載到只有自己能讀的暫存資料夾,確認完整(Unix 腳本最後一行是 `main "$@"`)才執行,有期限;
  移除會改下載來源與安裝位置的環境變數。安裝位置已經有東西就不執行(官方腳本會覆蓋)。
- **伺服器要脫離主機服務**:macOS 另開 process group(launchd 重啟、移除服務時不受影響,實測);
  Linux 在 systemd unit 裡時用 `systemd-run --user --property=KillMode=process` 放進自己的 unit
  (`KillMode=process` 讓 herdr 自我更新時交接出的新行程不被收掉);Windows 脫離看門狗的 Job Object。

## 後果

- 官方安裝腳本改了最後一行的寫法,安裝會以 `verification` 失敗,要跟著改完整性判斷。
- Windows 的官方安裝腳本會把安裝資料夾寫進使用者的 PATH(登錄檔),這是它自己的行為;macOS／Linux 不改任何 shell 設定檔。
- Windows 的安裝與啟動沒有實機驗證。
- 實測範圍:macOS 以暫時主機服務加 LaunchAgent 跑完整流程(真安裝程式、暫存 `HOME`、具名 session,`kickstart -k` 與
  `bootout` 後 herdr 仍在)。Linux(Debian arm64,OrbStack)只驗官方安裝腳本與 `systemd-run` 的參數:user unit 重啟、停止後,
  放進自己 unit 的 herdr 仍在,`setsid` 開的子程序會被結束;主機服務本身在 Linux systemd 底下沒有實機跑過。
- 主機服務不能執行任意指令的限制(ADR-0010)不變,但多了一項例外:執行從固定網址下載的官方安裝腳本,
  信任範圍是 herdr.dev 與 TLS;沒有另外驗腳本簽章(官方沒有提供)。
- herdr 沒有開機自動啟動:主機重開後狀態是 `not_running`,由 app 再要求一次。
