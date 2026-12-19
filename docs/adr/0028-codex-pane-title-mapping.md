# ADR-0028:Codex Pane→thread 對應以 Pane 標題裡的 thread ID 為準

日期:2026-12-06
狀態:已決定(raychiutw/purrdr.host#217;實測於 Codex 0.174.0 + herdr 0.9.5,macOS)。

## 背景

Codex 0.157.0 起,TUI 預設連同一使用者的**共用 daemon**。SessionStart hook 由 daemon 執行,繼承的是最先啟動它的那個 Pane 的環境,herdr 因此把其他 Pane 的 session 報成那個 Pane(認錯)。Codex 的 hook 輸入、rollout `session_meta`、daemon 的 `Thread` 都沒有 client 或 Pane 資訊。上游已有 herdrdev/herdr#4649、openai/codex#48500 在追,維護者表態 herdr 無法可靠修,等 Codex。

目前啟動器預設加 `--no-daemon`(raychiutw/purrdr.host#147、#165,見 GLOSSARY「共用 daemon」),所以 Purrdr 開的 Codex Pane 拿不到即時層(#206)與手機核准(#211)。使用者自己打 `codex` 的 Pane 沒有這個保護,現在就可能被認錯。

## 決策

- **對應依據只有一個:Pane 終端機標題裡的 thread ID 前綴。** Codex TUI 可把 thread ID 寫進自己 Pane 的標題(`config.toml` 的 `tui.terminal_title` 含 `thread-id`);標題是該 Pane 自己的 TUI 寫的,不會像環境變數被別的 Pane 繼承。主機服務讀 herdr 回報的 Pane `terminal_title`,與 daemon 的 `thread/loaded/list` 比對。**不用** cwd、啟動時間等推測(同資料夾多 Pane、`/new`、`resume` 時分不出來)。
- **只有明確對到才覆蓋,有歧義才拿掉,沒有證據就不動。** 標題的 thread ID 前綴恰好對到 daemon 已載入的一個 thread:`agent_session` 改成它。標題有 ID 但對到多個 thread(或標題裡有多個不同的 ID):確定是連 daemon 的 Pane 卻分不出是哪一個,拿掉 `agent_session`(未綁定,寧可不對應也不認錯)。標題的 ID 對不到任何已載入的 thread(例如 daemon 重啟後該 thread 被卸載)也算「沒有證據」,維持 herdr 的值:這與 `--no-daemon` 的 Pane 無法區分,取捨是寧可偶爾沿用 herdr 的錯值,也不讓預設設定下的 Codex 對話消失。標題沒有 thread ID,或它對不到任何已載入的 thread:沒有證據,**維持 herdr 回報的值**,因為以 `--no-daemon` 跑的 Pane 由 TUI 自己跑 hook,herdr 的值是對的,拿掉會讓預設設定下所有 Codex 對話讀不到。代價:沒有加標題設定、又連 daemon 的 Pane 仍可能被 herdr 認錯(與現狀相同),要靠標題設定才會改善。
- **兩個 Pane 對到同一個 thread 時,兩邊都未綁定。** 其中一個的標題可能是舊的(`/new` 後尚未更新)或被抄走,不能讓兩個 Pane 同時顯示同一段對話。
- **問 daemon 有上限、失敗後退避。** 整個查詢(連線、握手、翻頁)最多 2 秒;失敗或逾時後 10 秒內不再問,維持 herdr 的值,避免卡住的 daemon 拖慢每一次快照。查詢放在共用的快照讀取裡,同時要快照的請求只問一次。
- **不快取。** 每次都讀 Pane 當下的標題;`/new`、`resume` 之後標題跟著變,對應也跟著變,不需要特別處理。daemon 裡沒有 Pane 的 thread(`/new` 留下的舊 thread、ephemeral thread)忽略,以 Pane 標題為準;比對用 `thread/loaded/list`,不用 `thread/list`(rollout 落地前是空的)。
- **修正放在主機服務讀 herdr 快照的那一處。** 主機服務唯一請求 `session.snapshot` 的地方(`HerdrState`)在讀到快照後,若有 Codex Pane 的標題帶 thread ID,才向 daemon 要已載入清單並更正 `agents` 與 `panes` 的 `agent_session`;連不上 daemon 就維持 herdr 的值。核准、即時層、`transcript.locate` 與 app 看到的 Pane 因此一次都對,不等上游。
- **標題設定要使用者同意。** 在 `config.toml` 的 `tui.terminal_title` 後面加 `thread-id`,流程比照 Agent 整合(`agent_integration`):先列出會改的檔案、取得同意才改、寫還原紀錄,還原只移除我們加的那一項,使用者原有設定保留。不用 `-c` 注入:帶 `-c` 的 Codex 不連 daemon(實測)。
- **啟動器依設定決定。** 啟動時檢查 `config.toml` 有 `thread-id` 標題才省略 `--no-daemon`、連 daemon;沒有就維持 `--no-daemon`(現狀)。macOS(raychiutw/purrdr.host#230)與 Windows 非提升權限的終端機(#261、PR #263)開放;Linux 維持 `--no-daemon`(只有單一 `codex` 執行檔時不帶 `--no-daemon` 會直接以 1 結束,啟動器是 `exec` 看不到結束碼沒辦法退回)。細節見 AGENTS.md「Codex 啟動器與共用 daemon」。
- **標題沒生效就退回。** 省略 `--no-daemon` 後,啟動器在背景最多看 30 秒 Pane 標題(`herdr pane get`):沒出現可解析的 thread ID(Codex 升版改格式、標題預算被前面的項目吃掉等)就寫標記檔,下次啟動回到 `--no-daemon`;標記比設定或 Codex 執行檔舊就忽略(改了設定、升了版會再試)。取捨:剛啟動時的選單或提示可能讓標題暫時沒有 ID 而誤判,方向是安全的(退回現狀)。

## 實測依據(隔離的家目錄與獨立 herdr session)

- `config.toml` 設 `tui.terminal_title = ["thread-id"]`、不帶 `-c`:Codex 連 daemon,標題含 ID。帶 `-c`:標題一樣有 ID,但不連 daemon。
- 標題被 Codex 截斷成 ID 前 29 字元加 `...`(共 32 字元);herdr 原樣保留。
- 同資料夾兩個 Pane:標題前綴不同,各自對得上 daemon thread。
- `/new`:標題在 0.5 秒內變成新 thread 的 ID;舊 thread 仍留在 daemon。
- `codex resume <id>`:標題是被 resume 的 ID。結束 Codex 後標題回到 `null`。
- 剛啟動、未送訊息時標題就已含 ID。
- 前綴唯一性:thread ID 是 UUIDv7,前 29 字元約含 46 位元隨機;連續建立 40 個 thread 無重複。46 位元是上限:部分 UUIDv7 實作把 `rand_a` 當同毫秒內的遞增計數器而非隨機值,同毫秒批次建立 thread 時前綴可能相撞;相撞時對到多個 thread,依規則處理為未綁定(安全,但批次啟動時會暫時失去即時層)。同一毫秒內碰撞沒有實測。

## 威脅模型:標題不是安全邊界

Pane 內任何程式(包含 Agent 跑的指令、`cat` 出來的檔案)都能用終端機跳脫序列改寫該 Pane 的標題,把自己對應到別的 thread。「標題不會像環境變數被別的 Pane 繼承」只防住繼承,防不住偽造。所以:

- 這個對應修的是 herdr 的**誤認**(善意情境),不是對抗**惡意**程式的授權機制。偽造者本來就是同一個使用者、能操作同一台主機;手機核准仍由使用者本人按下。
- 偽造造成的最壞結果是 app 把別的 Pane 的即時層與核准卡顯示在這個 Pane 底下(使用者看錯 Pane),而不是讓偽造者自己通過核准。核准卡仍帶 daemon 回報的指令內容與 `cwd`,使用者核准前看得到實際要執行什麼。
- 因此 ADR 不把這個對應當成授權依據;若日後要把它用於授權,必須另加交叉驗證(例如比對 daemon thread 的 `cwd` 與 Pane 的 `cwd`)並另開 ADR。

## 已知缺口

Codex 忙碌時標題是否被改寫、`terminal_title` 放多個項目時 29 字元預算是否改變,尚未實測。啟動器行為開放 macOS(#230)與 Windows 非提升權限的終端機(#261),都已以真 Codex 驗證(兩個 Pane、`/new`、`resume`);Linux 維持 `--no-daemon`。

**Linux(2026-12-07 實測,WSL Ubuntu、codex-cli 0.173.0 完整套件、herdr 0.9.5、隔離的家目錄與 herdr session、假 API key,#240):**

- 已驗證：標題格式為 `專案 | <thread ID 前 29 字元>...`,與 macOS 一致;同資料夾兩個 Pane 的 ID 前綴不同，且都在 `thread/loaded/list` 裡;`/new` 後標題即時更新。
- control socket 是 symlink:`$CODEX_HOME/app-server-control/app-server-control.sock -> /tmp/codex-daemon-<uid>/<hash>`,daemon 重啟後會換 hash。連 unix socket 時 kernel 會跟著 symlink 走，主機服務不受影響。
- 只有單一 `codex` 執行檔時起不了 daemon(`this CLI has no complete local package`),要 npm 版或 `codex-package-*` 的完整套件。
- 啟動器在 macOS 與 Windows(非提升權限)省略 `--no-daemon`,Linux 維持 `--no-daemon`(#261、PR #263,以實作為準)。

**Windows(2026-12-06 實測,herdr 0.9.5、codex-cli 0.173.0、提升權限的 ssh 工作階段與 herdr Pane、隔離的 `HOME`/`CODEX_HOME`、假 API key):**

- 已驗證:標題為 `專案 | <thread ID 前 29 字元>...`,與 macOS 一致;同資料夾兩個 Pane 的 ID 前綴不同;`/new` 後標題即時更新;專案名 75 字元時專案名被截短、thread ID 不被擠掉;中文加空格的資料夾名在 herdr 的 JSON 保留 Unicode。
- 提升權限的終端機(ssh、系統管理員 PowerShell)不能起 daemon:Codex 回 `start the Windows daemon from a non-elevated terminal; shared clients must not inherit administrator privileges`。
- **非提升權限補測(同日,排程工作 `/rl LIMITED`,已刪)**:
  - daemon 能啟動,control socket 為 `%CODEX_HOME%\app-server-control\app-server-control.sock`(Windows AF_UNIX)。
  - daemon 在跑時不帶 `--no-daemon` 開 TUI:標題 `proj-a | <ID 前 29 字元>...`,且該 ID 在 daemon 的 `thread/loaded/list` 裡,即 TUI 有連到共用 daemon。
  - daemon 不在時開 `codex`:TUI 自動起 daemon(繼承 herdr Pane 的環境),TUI 結束後 daemon 仍在。
  - 兩個 Pane 的 ID 不同且都在 loaded 清單;`/new` 約 1 秒內標題更新;`resume` 標題為被 resume 的 ID(含 daemon 重啟後)。
- 仍未驗證:herdr `agent_session` 在共用 daemon 下的錯認(Codex 的 SessionStart hook 要送出第一個 prompt 才觸發,測試未送 prompt)。
- 主機服務在 Windows 連 daemon(2026-12-07,#242):以 WinSock 原生 AF_UNIX 連 control socket(包成 tokio 的 `TcpStream`),即時層、核准與 `thread/loaded/list` 共用。先前 Node 的 `net.connect` 回 EACCES,是因為 Node 在 Windows 把路徑當成 named pipe。
- 觀察:Codex 啟動時的「Update available」選單與 Windows sandbox 設定選單會讓標題暫時為空,#230 的 30 秒標題檢查可能誤判成沒生效(結果只是退回 `--no-daemon`)。
- 結論(更新於 2026-12-07,#261):Windows 的 PowerShell 啟動器在非提升權限、設定含 `thread-id` 時改連共用 daemon,退路與 macOS 相同，詳見 AGENTS.md「Codex 啟動器與共用 daemon」。

**Windows 送出 prompt 後的錯認(2026-12-07 實測，非提升權限、隔離環境、herdr 的 Codex 整合 v10,#261):**

- daemon 在 herdr 外啟動時，SessionStart hook 由 daemon 執行，讀不到 `HERDR_ENV`／`HERDR_PANE_ID`,所以**所有 Pane 都沒有 `agent_session`**。
- daemon 由 Pane 1 的 TUI 自動啟動時(繼承 Pane 1 的環境),Pane 2 送出 prompt 後，Pane 2 的 thread 被報到 **Pane 1**;Pane 1 再送出 prompt,就被蓋回自己的 thread。**Pane 2 一直沒有 session**。
- 兩種情況下，標題都一直帶著各自正確的 thread ID 前綴，主機服務的標題對應會更正錯的值，也會補上缺的值。
- 啟動時的「信任 hooks」「Windows sandbox 設定」「Update available」選單等著選的時候，標題是 shell 自己的(`powershell.exe` 的路徑)。其中「Update available」每次啟動都會出現。PowerShell 啟動器在這段期間不計時，以免誤判。

## 更新(2026-12-19,#379、ADR-0033):標題設定改由「啟用 Codex」一併開啟

先前「標題設定要使用者同意、app 逐項詢問」的做法已被取代:手機啟用 Codex 時,主機服務依啟用登記(ADR-0033)把 Agent 整合與 Codex 標題設定(`codex_pane_title`)一起裝好,**不另詢問**;最後一支啟用的裝置停用或被撤銷時才還原。

- 安裝與還原仍沿用本 ADR 的規則與安裝紀錄:只加、只移除 Purrdr 加的那一項 `thread-id`;使用者自己設的不動;還原只動 Purrdr 加的部分。
- 單項失敗不影響其他項:`config.toml` 不是合法 TOML、`terminal_title` 的形狀無法安全修改時,該項回報 `locked`(原因碼 `settings_locked`),不寫檔;權限或寫入失敗回報 `failed` 與原因碼(`codex_pane_title_permission_denied`、`codex_pane_title_failed`…)。啟用紀錄照留。
- 舊的 `codex_pane_title.*` 訊息保留給舊版 app(協定只增不改)。
