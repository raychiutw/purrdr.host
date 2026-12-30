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
- **握手之後的版本**(#472):`agents.list.result.herdr` 回報當下的 herdr,與 `welcome.herdr` 同一個函式(`ping`)。
  每份清單問一次、主機服務不快取,所以沒有失效規則可出錯:herdr 更新、重啟之後下一份清單就是新值。`ping` 走 socket,
  不執行 herdr 程式。版本是附帶資訊:`ping` 與 `session.snapshot` 同時送出,snapshot 回來後最多再等 500 ms,
  問不到或到期就省略欄位,清單照回(放棄的 `ping` 關掉連線);snapshot 失敗立刻回錯誤。沒有沿用 `session.snapshot` 的版本,因為它不帶 `capabilities`。
- **一個動作**:`herdr.setup`(x-write:唯讀與待核准裝置拒絕、寫稽核)依狀態安裝再啟動、只啟動或什麼都不做;
  `herdr.setup.status` 查進度。進度用輪詢,不推送;工作不掛在連線上,斷線後繼續,同時只跑一個。
- **安裝只跑官方固定網址**(`herdr.dev/install.sh`、`install.ps1`,訊息不收任何參數):腳本只走 HTTPS、不跟轉址、
  下載到只有自己能讀的暫存資料夾,確認完整(Unix 腳本最後一行是 `main "$@"`)才執行,有期限;
  移除會改下載來源與安裝位置的環境變數。**執行檔本身由官方腳本從 GitHub Releases 下載並跟隨轉址**,
  由官方腳本以 herdr.dev 版本清單(`latest.json`)裡的 SHA-256 驗證;主機服務不另外驗。
- **能執行才算已安裝**:執行位元加 `herdr --version` 成功。結果有三種(`Probe`):能執行、確定是壞的
  (非零結束碼、不是可執行的格式)、判斷不了(逾時 10 秒、開不起來、被信號結束);逾時整組程序收掉。
  成功的結果以檔案識別(路徑、大小、修改時間、inode、Unix 的 ctime)記住,檔案變了才重跑;失敗與逾時不記。
  看不出來的變化(包裝檔指向的程式被換掉、掛載改 `noexec`、Windows 只比大小與修改時間)沿用到主機服務重啟,
  後果只是啟動時回 `start_failed`,不會多裝一份。
- **`detail` 寫原因類別**(`Unusable`):沒有執行權限、架構不符或不是程式、被系統擋下(權限、`noexec`、
  macOS 隔離屬性、Windows 政策或防毒)、逾時、啟動失敗、其他。
- **只有確定不存在,或確定是我們中斷的安裝,才會安裝**(`herdr_setup::decide`)。查找位置上任何叫 herdr
  卻跑不起來的檔案(壞掉、判斷不了、沒有執行權限)都讓狀態是 `unknown`、不安裝,避免使用者(例如 Homebrew
  版)多裝一份;`detail` 寫明是哪個檔案。
- **Unix 不留半套**:以 `HERDR_INSTALL_DIR` 裝到安裝位置旁的暫存資料夾,驗證能執行、`fsync` 後才放到
  `~/.local/bin/herdr`:hard link,不支援時用 no-replace rename(`RENAME_NOREPLACE`／`RENAME_EXCL`);
  兩者都原子、不覆蓋,都不支援就回失敗。不以 `O_EXCL` 建檔再寫入:中途中斷會在正式位置留下半個檔案。
- **Windows 不能先裝到別處**:官方 ps1 把版本放在 `HERDR_HOME`、安裝位置做成 junction,並把安裝資料夾
  寫進使用者 PATH(登錄檔),指到暫存資料夾會污染 PATH。改以狀態標記(`~/.purrdr/herdr-setup.installing`)
  記下「我們裝到一半」:

  | 標記 | 安裝位置 | 能否執行 | 處理 |
  | --- | --- | --- | --- |
  | 有或無 | 沒有東西 | — | 安裝 |
  | 有或無 | 有 | 能 | 已安裝,不執行安裝程式(順便清掉舊標記) |
  | 有 | 有 | 確定壞了 | 重裝 |
  | 無 | 有 | 確定壞了 | 保留並失敗 |
  | 有或無 | 有 | 判斷不了 | 保留並失敗 |

  安裝程式跑完(成功、失敗、逾時)後,安裝位置沒有東西或能執行就清掉標記;還有壞檔或判斷不了才留。
  一般失敗(例如下載失敗)什麼都沒放下,留著標記只會讓日後別人放的壞檔被當成我們的。
  主機服務中途被結束時走不到清理,標記自然留著。
- **重裝前先把我們的壞檔搬走**:官方 `install.ps1` 會先執行既有的 `herdr`,壞檔在原位會讓它中止。
  只搬有我們標記的那個檔案,複製到 `~/.purrdr/herdr-broken/herdr-<n>.exe` 再刪除(不覆蓋,可放回原位);
  不放在安裝資料夾裡,官方腳本會清它自己的資料夾。安裝失敗時 `detail` 寫明搬去哪裡。
- **官方 `install.ps1` 重跑的行為**(只讀腳本,未執行):目標是它自己管理的 junction 時會切到最新版(等於升級);
  預設安裝位置是含 `herdr.exe` 的一般資料夾時整個搬到 `.legacy.<亂數>` 再建 junction;不是它管理的檔案或
  junction 拒絕取代;PATH 上有不認得的 herdr 時拒絕(無法判斷更新頻道)。所以能執行的 herdr 一律不重跑它。
- **同時只有一份**:`~/.purrdr/herdr-setup.lock`。Unix 的安裝程式繼承這個鎖,主機服務被結束後它還在跑時
  也不會跑第二份。持有期間自動更新延後(與「有 Agent 工作中」同一個上限)。
- **停止、重啟時的安裝程式**:主機服務不保護它。可能被一起結束(systemd、Windows job)或留下來跑完
  (launchd);兩種都不會發布任何東西,下次安裝先清掉暫存資料夾。使用者在 app 上手動更新主機服務不受擋。
- **失敗後 10 秒內**重複要求回同一個結果(單調時鐘),不重跑。
- **伺服器要脫離主機服務**:macOS 另開 process group(launchd 重啟、移除服務時不受影響,實測);
  Linux 在 systemd unit 裡時用 `systemd-run --user --property=KillMode=process` 放進自己的 unit
  (`KillMode=process` 讓 herdr 自我更新時交接出的新行程不被收掉);Windows 脫離看門狗的 Job Object。
  看門狗舊於 raychiutw/purrdr.host#243 時不允許脫離,herdr 仍照常啟動但會跟主機服務一起結束;
  重開機或重新登入換上新的看門狗後就好(結束後 app 看到 `not_running`,可再啟動)。
- **伺服器的環境**:帶使用者登入 Shell 的 `PATH`(`<shell> -l -c '/usr/bin/env -0'`,期限 10 秒,失敗或逾時沿用
  主機服務的)。讀到指令最後印的結束標記就完成,不等輸出結束:profile 啟動的背景程序(例如 `nohup`)可能一直佔著
  stdout,那是使用者的程序,Shell 正常結束時不收程序組;之後的輸出照收照丟。只有逾時才收掉我們開的 Shell
  與它的程序組。實測:Linux 的 herdr Pane 是非登入 Shell,只靠服務的短 PATH 找不到寫在 `.profile` 的工具;
  macOS 的 Pane 是登入 Shell,不帶也找得到。`HERDR_SESSION`、`HERDR_SOCKET_PATH` 一併帶進 systemd unit;
  沒有 user bus 時 `detail` 寫明原因。
- **更新 herdr**(#575,`herdr_update.rs`):`herdr.update.check` 查版本與方式、`herdr.update` 執行、`herdr.update.status` 查進度。
  - 只執行 herdr 自己的 `herdr update`,不收參數、stdin 不是終端機。依 0.9.5 的原始碼,這時它不會結束伺服器:接得上的
    保留舊的伺服器、只換執行檔;接不上的什麼都不換並以 0 結束。所以成功與否看更新前後的 `--version`,不看結束碼;逾時的也看一次。更新後那個執行檔跑不起來就是失敗。
  - 不用 `--handoff`:它把正在執行的 Pane 交給新的伺服器,失敗時可能弄丟,由使用者自己決定。
  - 新舊接不接得上看兩項,`ping` 與清單都相同才由主機服務更新,缺一項也當成接不上:`capabilities.endpoint_protocol_generation` 對清單的 `endpoint_generation`
    (herdr 自己也比這一項,不同就不換),以及兩邊的 `protocol`(herdr 不比,照樣換掉執行檔,之後 `herdr terminal session` 拒絕連到舊的伺服器,所有 Pane 終端機都打不開)。
    Windows 也一樣比。說不出裝的是哪一版(例如 preview)時不知道它會裝哪一版,也當成接不上。接不上時回 `sessions_must_stop`,`herdr.update` 執行前再比一次;
    那時查不到清單而 herdr 正在執行,就以 `network` 失敗、不更新。裝的是穩定版卻改設成 preview 頻道的,主機看不出來,仍照穩定版的清單判斷。只看得到主機服務用的那一個 herdr;其他 session 只有 herdr 自己比的那一項會擋下。
  - 下載的完整性由 herdr 自己驗證:清單有雜湊就比對;沒有附時 macOS 與 Linux 照裝,Windows 拒絕。主機服務不另外驗證。
  - 寫不進安裝位置就先說 `needs_permission` 並給以管理員身分更新的指令,主機服務不提權;Windows 由 herdr 執行時才知道。
  - 還沒執行就做不到的(沒有安裝、套件管理工具、寫不進去、鎖被占用)只回給那次要求,不改 `herdr.update.status`,也不算進 10 秒間隔。
  - 裝在 `Cellar`、mise 的安裝資料夾或 `/nix/store` 的是套件管理工具的,只給指令;每版一個資料夾但認不出是哪一種時是 `unknown`。Homebrew 比官方慢,所以最新版看 Homebrew 的清單。
  - 工作資料夾是 `~/.purrdr/herdr-update/`,拿著鎖才能用。逾時、下次更新與主機服務啟動時,清掉它和 herdr 下載到執行檔旁邊、寫的程序已經不在的 `.herdr-update-<pid>.tmp`;
    Windows 的 herdr 下載到暫存資料夾,所以把 `TEMP` 指到工作資料夾;它不繼承鎖,所以工作資料夾記著它的程序,還在跑時不清。
  - 唯讀裝置拿到的指令,家目錄寫成 `~`。
  - 最新版本只從固定網址讀(`herdr.dev/latest.json`、`formulae.brew.sh`),每次都查、不快取;查不到就說查不到。
  - 和安裝共用鎖與 10 秒間隔;期限也相同。Windows 沒有實機驗證;macOS 與 Linux 沒有對真的 herdr 執行過更新。
- **錯誤附狀態在產生回應的那一端做**,送出迴圈不等 herdr;失敗後不再 ping(卡住的 herdr 每問一次要等到逾時)。

## 後果

- 官方安裝腳本改了最後一行的寫法,安裝會以 `verification` 失敗,要跟著改完整性判斷。
- Windows 的官方安裝腳本會把安裝資料夾寫進使用者的 PATH(登錄檔),這是它自己的行為;macOS／Linux 不改任何 shell 設定檔。
- Windows 的安裝與啟動沒有實機驗證。
- 實測範圍:macOS 以暫時主機服務加 LaunchAgent 跑完整流程(真安裝程式、暫存 `HOME`、具名 session,`kickstart -k` 與
  `bootout` 後 herdr 仍在)。Linux(Debian arm64,OrbStack)只驗官方安裝腳本與 `systemd-run` 的參數:user unit 重啟、停止後,
  放進自己 unit 的 herdr 仍在,`setsid` 開的子程序會被結束;主機服務本身在 Linux systemd 底下沒有實機跑過。
- 主機服務不能執行任意指令的限制(ADR-0010)不變,但多了一項例外:執行從固定網址下載的官方安裝腳本,
  信任範圍是 herdr.dev、TLS 與腳本指向的 GitHub Release(以清單的 SHA-256 驗);沒有另外驗腳本簽章(官方沒有提供)。
- herdr 沒有開機自動啟動:主機重開後狀態是 `not_running`,由 app 再要求一次。
