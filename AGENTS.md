# AGENTS.md

## 開發流程

- 不直接 commit 到 `master`:開 feature branch,push 後開 PR,CI 三平台全綠後以 **merge commit** 合併(不 squash)。
- 文件、註解、commit message 用繁體中文(台灣用語),技術名詞保留英文。
- 功能開發走 Matt Pocock 流程:`/grill-with-docs` 釐清需求(術語與決策寫在所屬 repo 的 `GLOSSARY.md`／`docs/adr/`,三個 repo 各自定義、ADR 各自編號;跨 repo 引用寫 `repo#ADR-編號`)→ `/to-spec` 開 spec issue → `/to-tickets` 拆成標 `ready-for-agent` 的 ticket(以 blocked-by 標依賴)→ `/implement`(單張)或 `/implement-spec`(整份 spec,一條 integration branch)以 `/tdd` 實作 → `/code-review` → 依 `/pr` 寫 PR。Bug 先 `/diagnosing-bugs`;設計疑問先 `/prototype`;進來的 issue 用 `/triage` 分類。

## 建置與測試

需要 Rust stable,workspace 在 `host-service/`:

```sh
cd host-service
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run -p protocol-codegen        # 改了 protocol/host-service.schema.json 後重新產生型別
```

主機服務的整合測試合成 `host-service/service/tests/main.rs` 一個執行檔(#286),Windows CI 不必逐一連結上百個執行檔：

- 新的測試檔要在 `main.rs` 加 `mod`,裡面以 `use crate::support;` 取用共用模組。漏加會被 `test_targets` 測試擋下。
- 跑單一檔用 `cargo test -p purrdr-host-service --test main <檔名>::`。
- 以下兩種仍是獨立執行檔，在 `Cargo.toml` 另列 `[[test]]`:
  - 把測試執行檔本身當成假程式的(`harness = false`)。
  - 斷言整個行程共用的狀態、會被同行程其他測試干擾的，例如 `transcript_large` 的 `BYTES_READ`。

## 在真主機上跑暫時的主機服務

實機測試時以 ssh 前景跑一份暫時的主機服務(raychiutw/purrdr.host#88):

- 用**複製出來**的執行檔、獨立的 `--state-dir`(放暫存資料夾，名稱帶可辨識標記)與另一個埠，並覆寫 `HOME`／`USERPROFILE` 指到暫存資料夾。不要直接執行 `~/.purrdr/host-service/bin/` 那份：它會被當成安裝好的主機服務而啟動自動更新，可能停掉正式服務;不覆寫家目錄則會動到共用的 `~/.purrdr/push-sender`。
- **Windows:殺掉本機 ssh 不會結束遠端程序。** Win32-OpenSSH 在沒有 pty 的 session 異常結束時不結束子程序樹，主機服務也收不到 stdin EOF,會一直佔著埠。測試結束一定要明確清理。
  - 用 `purrdr-host-service-background.exe` 時有**看門狗**(0.18.0 起):`<state-dir>/running.json` 的 `pid` 是**子程序(服務)**,不是看門狗;`<state-dir>/watchdog.json` 的 `pid` 才是看門狗。只殺 `running.json` 的 pid 會在約 5 秒後被看門狗拉起。要先寫 `stop-requested` 標記(看門狗重啟前會檢查),再結束兩個程序,最後以指令列標記掃一次(含 Git Bash 的 `bash.exe` 外殼):

    ```powershell
    $state = "$env:TEMP\purrdr-test-<標記>\state"
    New-Item -ItemType File -Force "$state\stop-requested" | Out-Null   # 先要看門狗別重啟
    foreach ($file in "watchdog.json", "running.json") { if (Test-Path "$state\$file") { Stop-Process -Id (Get-Content "$state\$file" | ConvertFrom-Json).pid -Force -ErrorAction SilentlyContinue } }
    Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like '*purrdr-test-<標記>*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
    ```

    (先殺看門狗再殺子程序也行;子程序在 Job Object 裡,看門狗一結束它就跟著結束。)
  - 暫時主機服務若用 `purrdr-host-service.exe`(非 background)則**沒有看門狗**,只需結束 `running.json` 記的 pid 並掃指令列標記。
- `ssh -tt`(配置 pty)時關閉連線會連帶結束遠端程序，但 DefaultShell 是 Git Bash 時遠端指令的參數會被吃掉，不當成標準做法。
- 只結束自己啟動、指令列含自己標記的程序;不碰正式服務(預設埠 47820、`~/.purrdr/host-service/`)。

## herdr 狀態與代為安裝(`herdr_setup`,raychiutw/purrdr.host#432,ADR-0040)

- herdr 能不能用只在 `herdr_setup::readiness` 判斷(握手、錯誤的 `herdr_state`、`herdr.setup`、`purrdr status` 共用),不要另寫一份。
- `hello` 沒帶 `accepts_herdr_state` 的 app,回應必須與以前相同。
- 送出迴圈不可等 herdr(或任何外部程序);回應要附的東西在產生回應那一端(`Outbox`)附上。
- 「已安裝」是能執行(`--version` 成功),不是檔案存在;假 herdr 腳本要處理 `--version`(成功的結果會記到檔案變了為止)。只有確定沒裝或我們中斷的安裝才可安裝(`herdr_setup::decide`);其餘判斷不了一律 `unknown`。安裝位置上不是我們放的檔案絕不覆蓋、刪除。
- 會走到登入 Shell 的測試一律注入假的(`Host::start_cli` 預設就放);`HerdrSetupOptions.home` 有值時所有子程序的 `HOME` 都換掉並清掉 `ZDOTDIR`、`XDG_*`(`every_child_of_a_setup_gets_the_test_home` 守門)。
- 安裝程式只有 `OfficialInstaller` 的兩個固定網址;測試用 `HerdrSetupOptions.installer` 換假腳本(整合測試預設一律不下載)。
- **實機驗證真安裝程式**:只能用暫存 `HOME` 加具名 session(`--session`)跑暫時的主機服務,做完 `herdr --session <名> server stop`。
  絕不對真正的家目錄或預設 session 測。主機服務的 herdr 搜尋包含 `/opt/homebrew/bin`,本機裝過 herdr 時啟動的是那一份。

## 連接 Orca(`orca`,raychiutw/purrdr.host#448、spec #438)

- `purrdr orca connect | status | disconnect`;沒有配對就不建立任何連線。監督者(`orca/supervisor.rs`)每 5 秒重讀 `<state-dir>/orca-pairing.json`,並把狀態寫到 `orca-status.json` 給 `status` 看(超過 20 秒沒更新就當作服務沒在執行)。
- 配對連結是長期憑證(不會過期、可重複使用):只從 stdin 收,不進參數、log、稽核與錯誤訊息。只收手機範圍、位址是回送位址的連結;連上後另以 Orca 回報的 `deviceScope` 再查一次。
- 加密只實作 E2EE v2 直連加 `aes-256-gcm`(1.4.319 與 2026-12-22 的 `main` 都有),格式以 `fixtures/orca-1.4.319/handshake.json` 守門。不退回舊的加密格式,Orca 不認得就是「版本不相容」。
- 不要用 `appVersion` 判斷功能,看協定版本範圍(要涵蓋 3)與能力清單(`OrcaFeatures`)。
- 配對失效與版本不相容每 5 分鐘才重試:Orca 會統計連續被拒的登入。
- 送訊息與停止(`orca/actions.rs`,#450)的規則:
  - 送訊息一律帶 `delivery: "queue-if-active"`。不帶時 Orca 預設插進正在進行的那一輪。
  - 摘要帶 `awaitsAnswer` 時不送:Orca 會把下一則訊息當成那個提問的答案。
  - 只有 Orca 明確拒絕(`ok:false`,或四種參數與權限錯誤)和確定沒寫上連線的(`CallFailure::NotSent`)才回 `Err`;其餘錯誤、逾時、斷線都回 `Unproven`。`agent_session_operation_unknown` 是 Orca 自己也不確定,不算拒絕;例外是 `details.reason` 為 `rewindUnconfirmed`:Orca 在寫入前就擋下,確定沒有送出,算拒絕。
  - `clientOperationId` 由請求鍵算出,Orca 以它去重;內容指紋的格式以 `tests/orca_actions.rs` 裡用 Orca 原始碼算出的值守門。
- 回答核准與提問(`orca/requests.rs`、`orca/answers.rs`,#451)的規則:
  - 等待中的請求只從 `agentSession.currentRequests` 讀:內容完整,不受手機範圍的 256／512 bytes 摘錄影響,子 Agent 的也在裡面。訂閱與歷史裡的項目可能是縮短的,不拿來給人核准。
  - 看不完整的不放進 `requests`(Claude 的 `detail` 超過 4000 字會被 Orca 截斷、Orca 自己的截斷註記、沒有 `detail`、不認得的 `subject`、預填的答案)。沒有任何可回答的請求時收回 `answer` 能力;app 看到 `blocked` 而沒有 `answer` 就請使用者到 Orca。
  - 回答前重讀一次並核對 itemId 與 revision,不看 fence。成功後再用 `agentSession.item` 讀回:別人已選同一個選項、或 Orca 沒能把答案交給 Agent(`<itemId>#delivery` 那一列),Orca 都回 `ok:true`。
  - 這個 Orca 不收我們的回答時(`invalid_argument` 或沒有這個方法),這條連線不再宣告 `answer`。
  - 指紋用的方法名是 `agentSession.respondTo:approval` 與 `agentSession.respondTo:question`,不是 RPC 名。
- 終端機 Agent(`orca/terminals.rs`,#452)的規則:
  - 以 `paneKey`(`tabId:leafId`,兩段都可能是 UUID)識別。它超過推播後台的長度上限,對外的 key 是 `terminal:` 加上由 `paneKey` 算出的固定短值;`paneKey` 只留在 adapter 內,接上時從目前的清單對回。handle 會失效,每次接上都用 `terminal.list` 重找,不存起來。
  - `terminal.subscribe` 與 `terminal.send` 一律不帶 `viewport`:帶了會改桌面終端機的尺寸,離開後不一定還原。
  - 可輸入用 `client.type: "mobile"`,唯讀用 `"desktop"` 而且不可以呼叫 `terminal.send`:手機類型的訂閱就有輸入資格。
  - 同一個終端機、同一種權限共用一條訂閱。Orca 只記最後一條手機訂閱,各開一條時先離開的會帶走別人的輸入資格。
  - 畫面從二進位串流還原,不用 `terminal.read`(會濾掉空行)。二進位與文字 frame 共用加密的計數器,每一則都要解開,否則之後全部解不開。
  - `terminal.send` 帶 `requireWriteSettlement`;`runtime_error` 分不出有沒有寫入,當成 `Unproven`。
- 終端機 Agent 的回答、送訊息、停止(`terminal_agent.rs`、`terminal_prompt.rs`、`orca/prompts.rs`,#452)的規則:
  - 判讀畫面與決定按鍵只用 herdr 那一份(`screen_prompt`、`screen_answer`、`claude_composer`、`agent_stop`),這裡只加送鍵前後的確認。選項編號一律從當下的畫面讀。
  - 判讀用的訂閱只用 `View`,而且只在 `blocked` 時存在。動作也先用 `View` 走一遍,確定要送鍵才改用 `Control`,並從頭再判斷一次。
  - 數字與 Enter 分開送:Codex 0.178 按數字只移動游標,0.173 按數字就送出,連著送的 Enter 會核准下一個請求。游標已在那一項時只按 Enter。
  - 選單消失或換成別的,連續兩次讀到才算回答成功;其餘是 `Unproven`,不補按鍵。
  - 請求的 `key` 每次出現都不同,`revision` 由畫面內容算出:同樣的核准再問一次是新的請求。
  - 送訊息只在 `claude_composer` 讀得出、而且是空的輸入框時打字,看到輸入框裡只有這則訊息才按 Enter。`!` 開頭與控制字元不打(會變成 shell 指令或按鍵)。
  - 同一個終端機的動作經 `Turns` 一個接一個做;主機回答時監看不判讀。
- 終端機 Agent 的對話(`orca/terminal_conversation.rs`、`orca/native_messages.rs`,#453)的規則:
  - 用 `nativeChat.*`,不用 `agent.read`(最多 50 則、每段 1200 字、沒有游標與工具內容),也不退回它。已對真的 Orca 1.4.319 測過 Claude Code 與 Codex;repo 裡沒有錄製檔。
  - 對應只在 `Chats::set_tabs`:分頁的 `agentStatus` 要 `paneKey` 與 `orcaSessionId` 都和清單相符,而且兩邊都只有一列用這個識別碼;其他情形一律不宣告 `read`。`READABLE_AGENTS` 是 Orca 讀得了的 Agent。
  - 每次讀、重讀與開始訂閱前都重做一次對應(`locate`),不用快取的識別碼。清單只在這次沒問到時沿用上次的對應。
  - Orca 沒有對應的能力旗標。每條連線先以不存在的訂閱呼叫一次 `nativeChat.unsubscribe`(沒有副作用),回 `method_not_found` 或 `forbidden` 就整條連線不宣告 `read`;之後讀取被這樣拒絕也一樣。
  - `transcriptPath` 只在用識別碼回 `notFound` 時才帶,而且只帶 Orca 這次給的值。app 給的值只有翻頁位置(解析成整數)會傳給 Orca。
  - 訂閱一定帶自己的 `subscriptionId`:不帶時取消訂閱會停掉這條連線的全部訂閱。
- **實機驗證**:Orca 用獨立的 `HOME` 與 `ORCA_USER_DATA_PATH`,`orca serve --bind 127.0.0.1 --port <空的埠>`,連結用 `orca pair --mobile --address 127.0.0.1`。

## 協定訊息的特性(`message_traits`,raychiutw/purrdr.host#444)

- 每種 app 訊息的特性只在 `MessageTraits::of` 宣告,漏掉訊息或任何一項都編譯不過;`connection.rs` 不另外列訊息清單判斷。寫入類只看 schema 的 `x-write`。
- `WithoutHerdr`:`Unavailable` 是 herdr 連不上或跑不起來時會回 `herdr_unavailable`;其他(用不到 herdr、自己降級、回別的錯誤碼、沒有回應)都是 `Handled`。宣告 `Handled` 卻回 `herdr_unavailable` 時,debug 版會失敗。
- `WriteAudit::RefusedOnly`:收到時只記被唯讀拒絕的,允許的由處理端記。
- `message_traits/baseline.json` 是集中宣告前錄下的特性。新訊息不必加;刻意改變既有訊息的特性時才一起改。

## 回答 Agent 請求(`agent_answers`,raychiutw/purrdr.host#445)

- hook、畫面判讀、Codex daemon、Antigravity 送鍵要走哪一種,只在 `AgentAnswers` 依請求的 `Content` 決定;`connection.rs` 只把訊息交給 `permission`／`question` 並把結果轉成協定訊息,不看 Agent 種類或請求來源。
- `typing_pane` 回主機要送鍵的 Pane,呼叫端在執行回答之前先排隊鎖住它。
- 沒有證明就不能回採用:`PermissionAnswered.outcome` 是 `None` 代表只交給 Agent、沒有確認;`Unconfirmed` 與 `TimedOut` 是送了但無法證明。
- 唯讀裝置由 `connection.rs` 依 `x-write` 在進來之前擋掉,這個 module 不再判斷。

## Agent 來源(`agent_source`、`agent_sessions`,ADR-0042、raychiutw/purrdr.host#446)

- 一個工具一個 `AgentSource` adapter;規則寫在 ADR-0042,新的 adapter 要在 `tests/agent_source_contract.rs` 實作 `Rig` 並通過同一組契約。記憶體來源只在 `tests/support/`。
- 其他來源的 Agent、狀態與事件只給 hello 帶 `accepts_agent_sources` 的連線;沒帶的連線收到的內容不能變。
- app 給的對話參照只經 `ConnectionSessions::conversation` 解析,不要另外拿 app 傳來的值去問來源。
- 等來源回答的工作不放在依序通道(`source_conversations`)。
- 對其他來源做動作只經 `ConnectionSessions`(`act`、`answer_permission`、`answer_question`),它核對清單、版本與能力;`act` 的 `Err` 一定是什麼都沒做。同一個請求鍵只做一次可用 `ActOnce`。
- 其他來源的終端機只經 `ConnectionSessions`(`attach_terminal`、`read_terminal`、`write_terminal`);串流在 `source_terminal`,畫面與寫入在 `agent_terminal`,不混用 herdr 專用的 `TerminalModels`。
- 新訊息帶 Pane 識別碼時,在 `PaneScope::of` 宣告只適用 herdr 還是任何來源。
- 其他來源等著的核准與提問在 `source_requests`;主機不代答,不要加任何自動回答的路徑。

## Agent 整合(herdr integration,raychiutw/purrdr.host#169)

沒有裝 herdr 的 Agent 整合時 herdr 不會回報 `agent_session`，app 的聊天讀不到對話。主機服務以 `agent_integration.status`／`install`／`restore` 代使用者查詢、安裝、還原(對應 `herdr integration status|install|uninstall <target>`，不帶 `--session`，與 herdr 伺服器無關)。`install`／`restore` 標 x-write，唯讀裝置被拒;`status` 唯讀。agent 只接受 `claude`、`codex`、`grok`、`agy`、`pi`、`omp`(`agy` 對 herdr 的 `antigravity-cli`)，其他回 `invalid_message`，不會把 app 給的字串交給子行程。

**實測(herdr 0.9.5，macOS，隔離的家目錄:`HOME`／`XDG_CONFIG_HOME` 指到暫存資料夾、`--session purrdr-test-169`，絕不碰真的 `~/.claude` 等)。** 以下是 app 同意畫面要照實列出的檔案變動，install 前先查該 Agent 的設定資料夾存在(不存在直接失敗、不建立):

| Agent | install 新增／修改 | uninstall 後的殘留 |
| --- | --- | --- |
| claude | 新增 `~/.claude/hooks/herdr-agent-state.sh`(可執行);修改 `~/.claude/settings.json`(加一筆 `SessionStart` hook，使用者原有的鍵與 hook 保留) | 空的 `~/.claude/hooks/`;`settings.json` 留下 `"hooks":{}`(使用者原有的鍵保留) |
| codex | 新增 `~/.codex/herdr-agent-state.sh`、`~/.codex/hooks.json`;修改 `~/.codex/config.toml`(加 `[features] hooks = true`) | `hooks.json`(內容 `{"hooks":{}}`);`config.toml` 的 `[features] hooks = true` 不移除(herdr 輸出「left codex config unchanged」) |
| grok | 新增 `~/.grok/hooks/herdr-agent-state.sh`、`~/.grok/hooks/herdr.json` | 空的 `~/.grok/hooks/` |
| agy | 新增 `~/.gemini/config/hooks/herdr-agent-state.sh`、`~/.gemini/config/hooks.json` | 空的 `hooks/`、`hooks.json` |
| pi | 新增 `~/.pi/agent/extensions/herdr-agent-state.ts` | 無 |
| omp | 新增 `~/.omp/agent/extensions/herdr-omp-agent-state.ts` | 無 |

- 所有路徑在家目錄底下(Windows 也是);herdr 也有其他 Agent 的整合(copilot、devin、droid…)，Purrdr 目前只代裝上面六種。
- 重複 install 不再改任何檔案(idempotent);只註冊 `SessionStart` 的 session hook。
- herdr 的 `uninstall` **不分誰裝的都移除**(連沒有版本標記的使用者舊檔也會刪)，所以 Purrdr 自己的安裝紀錄 `~/.purrdr/agent-integration/journal.json`(`entries[{agent, before_state, before_version?}]`，裝之前的狀態)是還原的唯一依據:只還原 `before_state` 為 `not_installed` 的;原本就裝了(`current`／`outdated`，使用者自己裝的)不執行 uninstall，只清紀錄。
- 對 agy，`agents.installed` 看的是 `~/.gemini/antigravity-cli`，herdr 整合則要 `~/.gemini/config` 存在，兩者不同:Agent 偵測有裝不代表整合能裝，要以 install 的 `agent_integration_agent_not_found` 為準。
- 已經在跑的 Agent 不會補送 session，所以 install 成功回 `restart_required: true`。

**`herdr integration status` 輸出格式**(一個整合一行，結束碼 0;每行 `<名稱>[ (標註)]: <狀態> (<路徑>)`):

```
claude: current (v11) (<家目錄>/.claude/hooks/herdr-agent-state.sh)
claude: outdated (v3 < v11) (…)        # 已安裝但舊
claude: outdated (legacy < v11) (…)    # 檔案沒有版本標記(舊版或使用者自己的檔案)
omp: not installed (…)
letta (experimental): not installed (…)
```

herdr 沒列出的 Agent 回 `unsupported`。`--outdated-only` 只在有過時的整合時印一行提示到 stderr，不是狀態資料，Purrdr 不用。

**失敗輸出與錯誤碼對照**(實測文字，分類依這些字串;錄在 `fixtures/herdr-0.9.5/integration-cli/`):

| 情境 | herdr 輸出(stderr，結束碼) | 錯誤碼 |
| --- | --- | --- |
| herdr 找不到 | 子行程啟動失敗(NotFound) | `agent_integration_herdr_not_found` |
| herdr 太舊沒有 integration 指令 | `unknown command: …`(2) | `agent_integration_herdr_too_old` |
| Agent 設定資料夾不存在 | `claude directory not found at …. install claude code first`(1) | `agent_integration_agent_not_found` |
| herdr 沒有這個 Agent 的整合 | `unknown integration target: …`(2) | `agent_integration_unsupported` |
| 權限不足 | `Permission denied (os error 13)`(1;不含路徑) | `agent_integration_permission_denied` |
| 設定檔壞了等其他 | `failed to parse …/settings.json: key must be a string at line 1 column 2`(1) | `agent_integration_failed` |

錯誤 message 是 herdr 輸出的安全摘要:去掉控制字元、家目錄換成 `~`、多行以 ` / ` 連接、最多 400 字元。安裝失敗不留半套安裝紀錄。

**真機才能確認的缺口:** (1) 沒有舊版 herdr 可測，「太舊」是依「`unknown command`」這個文字判斷(`herdr frobnicate` 的輸出當近似);(2) Windows 的 herdr 輸出沒實測，status 的解析與家目錄相對路徑有以 Windows 格式字串(`C:\…`、CRLF、路徑含括號)的單元測試，權限不足另認 `Access is denied`;(3) 每個 Agent 實際的 hook 內容是否讓 herdr 開始回報 `agent_session` 需在真的 Agent 上確認，這裡只驗證檔案變動與狀態。

## 啟用 Agent(`agent_activation`,raychiutw/purrdr.host#378、spec #377,ADR-0033)

app 只送「這支裝置啟用／停用某種 Agent」,主機記錄啟用裝置(`agent_activation.enable`／`disable`／`register`,寫入類;`status` 唯讀;`welcome.features` 有 `agent_activation`)。第一支啟用才裝該 Agent 需要的設定,最後一支停用或被撤銷才還原,只算已配對、已核准、未撤銷的裝置(不看連線)。實作:`agent_activation.rs` 是純值狀態機與持久化(`<state-dir>/agent-activations.json`),`agent_setup.rs` 是執行器縫(`AgentSetupExecutor`;`items_for` 是每種 Agent 的項目表,目前 Claude Code 是 Agent 整合加 hook、其他種類只有整合)與訊息處理。撤銷後以 `AgentSetup::reconcile` 對帳(三條撤銷路徑都呼叫;主機上 `purrdr revoke` 在下一次請求對帳)。測試 `tests/agent_activation.rs` 用記錄呼叫的替身(`start_service_with_agent_setup`),不碰真的設定。

## Codex 標題帶 thread ID(`codex_pane_title`,raychiutw/purrdr.host#229,`purrdr.host#ADR-0028`)

主機服務把 Codex 的 Pane 對到 thread 靠 Pane 標題裡的 thread ID,所以要 Codex 的 `config.toml` 讓標題帶 `thread-id`。主機服務以 `codex_pane_title.status`／`install`／`restore` 代使用者查詢、加入、還原(`install`／`restore` 標 x-write,唯讀裝置被拒;`status` 唯讀)。直接改 `${CODEX_HOME:-~/.codex}/config.toml`,**不用 `-c`**(帶 `-c` 的 Codex 不連 daemon)。實作在 `host-service/service/src/codex_title_setting.rs`(`codex_pane_title.rs` 是 #228 的 Pane→thread 比對邏輯,別混)。

**實測(Codex 0.174.0,macOS,隔離的家目錄:`HOME`／`CODEX_HOME` 指到暫存資料夾,以 pty 讀 Codex 寫出的 OSC 標題,`--no-daemon`)。**

| `config.toml` 的 `[tui] terminal_title` | Codex 寫出的標題 |
| --- | --- |
| 沒有這個鍵 | `proj-demo`,工作中前面多一個轉圈字元(與 `["spinner","project"]` 相同) |
| `["project"]` | `proj-demo`(沒有轉圈) |
| `["spinner","project"]` | 同「沒有這個鍵」 |
| `["spinner","project","thread-id"]` | `proj-demo \| 01a24c81-9ffe-72b2-98cc-268c7...`(ID 前 29 字元加 `...`) |
| `[]` | 沒有標題 |

所以**沒有 `terminal_title` 鍵時預設是 `["spinner","project"]`**:只寫 `["thread-id"]` 會讓標題少掉使用者原本看到的專案名與轉圈,安裝時改寫 `["spinner","project","thread-id"]`。另外實測到 Codex 第一次啟動會自己改寫 `config.toml`(加 `[tui]` 與子表),所以主機服務只做最小的文字插入／刪除,不重寫整份檔案。

- **安裝**會改(都在 Codex 設定資料夾底下;`CODEX_HOME` 有設就用它,沒設才是 `~/.codex`):
  - 修改(或新增) `config.toml`:`[tui] terminal_title` 陣列最後加一項 `"thread-id"`;沒有這個鍵就在 `[tui]` 底下(沒有 `[tui]` 就在檔尾新增)寫入 `terminal_title = ["spinner", "project", "thread-id"]`。使用者其他的鍵、註解、順序、換行風格(LF／CRLF)原樣保留(以 `toml` 解析出的位置做文字插入;改完重新解析,與預期結構逐項比對,對不上就不寫)。
  - 新增 `~/.purrdr/codex-pane-title/journal.json`(安裝紀錄)。
  - Codex 設定資料夾不存在:失敗(`codex_pane_title_config_not_found`),不建立任何東西、不留紀錄。資料夾在但沒有 `config.toml` 則新建。
- 重複安裝不再改檔(idempotent);設定裡已有 `thread-id`(使用者自己設的,或之前裝過)不改檔,沒紀錄時記成「使用者自己設的」。
- **還原**只移除我們加的那一項(最後一個 `"thread-id"`),依安裝紀錄:加之前就有 `thread-id` 的只清紀錄、不動檔案(`user_configured`);沒有紀錄(`not_installed_by_purrdr`)或設定裡已經沒有(`already_removed`)也只清紀錄。原本沒有 `terminal_title` 鍵而由 Purrdr 寫入的,還原後留下 `["spinner", "project"]`(與沒有鍵時的預設標題相同,行為不變)。
- 錯誤碼:`codex_pane_title_config_not_found`(資料夾不存在)、`codex_pane_title_config_unsafe`(不是合法 TOML,或 `tui` 不是表、`terminal_title` 不是字串陣列、改完比對不符;檔案原封不動)、`codex_pane_title_permission_denied`、`codex_pane_title_failed`;安裝紀錄壞了或寫不進去回 `host_write_failed`。訊息是安全摘要(去控制字元、家目錄換成 `~`、最多 400 字元)。舊版 app(< 0.56.0)收到 `codex_pane_title_*` 時降成 `internal_error`(message 不變)。失敗不留半套紀錄(先寫紀錄再改設定,改設定失敗就把紀錄還原成原樣)。
- 已經在跑的 Codex 不會更新標題,install 成功回 `restart_required: true`。
- **已知缺口:** `terminal_title` 放多個項目時,專案名很長是否把 thread ID 擠掉(標題長度上限)沒實測;Windows 的標題格式已以真 Codex 實測(ADR-0028),設定檔寫入的路徑與 CRLF 另以單元／整合測試涵蓋;啟動器依這份設定決定要不要省略 `--no-daemon` 見下一節。

## Codex 啟動器與共用 daemon(raychiutw/purrdr.host#230、#261,ADR-0028)

- 啟動器在 herdr Pane 裡預設加 `--no-daemon`。`${CODEX_HOME:-~/.codex}/config.toml` 的 `[tui] terminal_title`(或根層的 `tui.terminal_title`)含 `thread-id` 時才省略、連共用 daemon,而且只在下面兩種情況:
  - **macOS:** POSIX 啟動器(`~/.local/bin/codex`)。
  - **Windows:** PowerShell 啟動器(`codex_profile.rs` 寫進 profile 的 `codex` 函式),而且要**非提升權限**,因為提升權限的終端機起不了 Windows daemon,Codex 會直接拒絕。提升狀態由區塊內的 `Test-PurrdrElevated` 函式以真實的 `WindowsPrincipal` 偵測,偵測拋例外時視為提升權限(保守,維持 `--no-daemon`);沒有任何環境變數能關掉這個判斷。測試在 dot-source profile 後覆寫該函式來指定提升狀態(測試程式內的 `PURRDR_CODEX_ELEVATED=0/1` 只是轉成函式覆寫的記號,不會傳給 PowerShell)。
- **Linux 維持 `--no-daemon`:** 只有單一 `codex` 執行檔(沒有完整套件)時，不帶 `--no-daemon` 的 Codex 會立刻以 1 結束(`this CLI has no complete local package`,#261 實測)。POSIX 啟動器是 `exec`,看不到結束碼，沒辦法退回。
- 使用者自己帶的 `--no-daemon` 照舊保留。
- **非互動子命令不做標題檢查:** `exec`、`review`、`login`、`mcp`、`app-server` 等(清單是 `codex_profile.rs` 的常數 `NON_INTERACTIVE_SUBCOMMANDS`,sh 與 PowerShell 兩份啟動器腳本都由它組出;`codex_launcher.rs` 的測試另以字面值守門,改清單要連測試的字面值一起改)不看標題、不寫標記。旗標帶值放在子命令前(例如 `codex -m o3 exec`)會被當成互動式啟動,30 秒後可能誤寫標記(安全方向:退回 `--no-daemon`)。
- **設定沒生效的退路:** 省略 `--no-daemon` 時,啟動器在背景每秒以 `herdr pane get` 看這個 Pane 的 `terminal_title`,最多 `PURRDR_CODEX_TITLE_WAIT` 秒(預設 30);看到可解析的 thread ID(`8-4-4-4-` 加第五組前 5 個字元)就清掉標記並結束;逾時仍沒有就寫 `~/.purrdr/codex-launcher/title-unverified`,之後啟動回到 `--no-daemon`。標記比 `config.toml` 與 Codex 執行檔都新才生效,所以使用者改設定或升級 Codex 後會再試一次;移除啟動器時連同資料夾刪除。Codex 先結束、Pane 不見、找不到 `herdr` 都不下結論、不寫標記。
- **Windows 的差異:**
  - 標題檢查是 `Start-Job` 背景工作。Codex 還在跑由 `~/.purrdr/codex-launcher/launch-<guid>` 檔案表示，Codex 結束後由函式的 `finally` 刪掉。
  - Codex 以非 0 結束、而且沒看過帶 thread ID 的標題時，也寫標記，例如沒有 daemon 套件的 Codex,第二次啟動就會退回 `--no-daemon`。
  - 標題仍等於啟動前 shell 的視窗標題時(Codex 停在「Update available」、信任 hooks、sandbox 設定等選單)不計時。實測選單期間 herdr 的 `terminal_title` 是 shell 的，與 `$Host.UI.RawUI.WindowTitle` 相同。暫停有上限 `$pauseCap`(`$wait` 的 4 倍、至少 120 秒):標題一直等於 shell 標題超過上限(Codex 不改標題)就當作沒生效、照常寫標記,維持「最多等 `$wait` 秒」的退路。上限內的選單不誤判。行為只能在 Windows 驗證(macOS 無 PowerShell,單元測試只比對區塊文字)。
- 取捨:`codex resume` 的選單、信任資料夾或升級提示可能讓標題在 30 秒內還沒有 thread ID,macOS 會誤判成沒生效而退回 `--no-daemon`(安全方向，只是少了即時層與核准，刪標記檔或改設定即可再試)。Windows 已用上面的 shell 標題判斷避開。
- **實測(Codex 0.174.0 + herdr 0.9.5,macOS,隔離環境):** 設定含 `thread-id` 時 TUI 不帶 `--no-daemon` 且連上 daemon;同資料夾兩個 Pane 標題前綴不同且各自在 `thread/loaded/list`;`/new` 後標題換成新 thread;`resume` 後標題是被 resume 的 ID;以 `-c` 蓋掉標題(標題沒有 ID)會寫標記,下次啟動回到 `--no-daemon`。
- **實測(codex-cli 0.173.0 + herdr 0.9.5,Windows 11 非提升權限，隔離環境,#261):** 兩個 Pane 的 Codex 命令列都沒有 `--no-daemon`,標題各帶自己的 thread ID 且都在 `thread/loaded/list`;`/new` 後標題換成新 thread;`codex resume <id>` 後標題是被 resume 的 ID;停在「Update available」選單 40 秒不寫標記，選掉後看到 ID;Codex 結束後 `launch-*` 都清掉。

## Pane 終端機重播的歷史來源(raychiutw/purrdr.host#408)

重播(`pane.terminal.replay`)的歷史有兩個來源,都存在 `terminal_model.rs` 的 per-Pane model:(1) frame 差異累積(`apply_frame`:比對更新前後的畫面推「往上捲了幾行」,沒人開串流或兩次更新之間捲過一整頁以上會漏);(2) **讀完整 scrollback**(`scrollback.rs` 的 `ensure_history`,組重播前呼叫,best-effort)。

- **herdr 0.9.5 實測**:`pane.read source=recent` 只回一小段,且結尾是畫面上最後一個非空列(尾端空白列被裁),無法與 model 的畫面對齊,所以不用它;更早的歷史只能 `pane.scroll {offset_from_bottom}` 後 `pane.read source=visible format=ansi strip_ansi=false` 一頁一頁讀。`pane.get`／`pane.scroll` 回 `scroll {offset_from_bottom, max_offset_from_bottom, viewport_rows}`,herdr 自己的 scrollback 有上限(實測 `seq 1 20000` 只留 9,188 列),我們再限 10,000 行與每個 model 20 MiB(`history_limit`)。
- **流程**:`pane.get` 取原捲動位置與 `max`;model 歷史已 >= min(max, 上限) 就不翻頁(歷史快取在 model,同一個 Pane 不重複翻頁)。否則在獨立 task(呼叫端取消也會做完)由上而下逐頁 `pane.scroll` + `pane.read`,每頁以 alacritty 獨立解析成列(`parse_page`,列數或寬度對不上就放棄),列的絕對位置 = 這頁頂端的位置(`max − offset`)加列號,靠位置拼接去重。結束(成功、失敗、逾時 20 秒)一律 `pane.scroll` 還原成原位置,還原失敗重試 3 次、仍失敗記一行診斷(`eprintln`,不含內容)。同 target 單一進行(`history_lock`,鎖的生命週期涵蓋到翻頁結束:`release_missing` 不會收掉還被持有的鎖)。
- **頁界用內容驗證,不只看數量**:scrollback 已滿時新輸出把最舊的列擠掉、`max` 不變,絕對位置整批偏移;捲動與讀取之間有輸出頁內容也會偏移。所以相鄰兩頁重疊 2 列比對文字、讀完後再讀一次第一頁比對;對不上就整個重來(上限 3 次,超過放棄 `OutputKeptArriving`)。**限制**:重疊的列全是空白或內容完全相同(進度條、重複輸出)時比對不出偏移,但錯位的只是這些相同的列,其餘列不受影響。scrollback 只是變長(`max` 變大、沒有擠掉)時已讀到的列位置不變,以新長度繼續補讀,不重來。還原捲動後再查一次 `max`,變大就接著補讀尾端(最多 3 輪;一直在輸出時接縫處可能缺幾列,實測 Pane 每秒印 33 行時缺 5 到 7 列,仍比整段歷史都沒有好)。
- **翻頁期間的 frame**:`pane.scroll` 會讓每個 observe／control 串流收到捲動後 viewport 的差異 frame,還原時再收到差異 frame(連續的差異鏈)。閘門 `HistoryPhase`(`Reading` → `Settling` → `Idle`):非 `Idle` 時 model 照吃 frame(差異鏈才會一致)但 `apply_frame_detecting(detect_history=false)` 不推算捲出的列,串流不外送(`Fed::Hold`)。還原後以 `pane.read visible text` 與 model 畫面比對(25 ms 間隔、最多 40 次),追上才放行,所以重播帶的是還原後的真實畫面。**放行後每條被擋過畫面的串流補送一則完整畫面**,否則手機接不上被擋下的差異:`ModelFeed::route` 在放行後第一則 Forward 的 frame 改送包含它的 model 完整畫面(seq 用這則的);放行後遲遲沒有新 frame 時由 `relay` 監聽 `TerminalModels::subscribe_history_end` 補送(seq 用最後被擋下那則,此時還沒有更新的 frame 送出,所以 seq 單調不倒退)。
- **`ReadGuard`**:翻頁期間持有,Drop(正常以外的結束:panic、task 被終止)時盡力還原捲動、等 model 追上、放行閘門並放開鎖(交給收尾 task),所以閘門不會卡在 `Reading`。
- **裝入前檢查欄寬**:`finish_history_read` 比對 model 目前欄寬與讀取時一樣才裝入(翻頁期間可能被另一支手機 resize),不同就丟棄(`Abandon::Resized`)。
- **失敗退避**:放棄後一段時間不再翻頁(`BackingOff`),免得每次重連都翻頁到逾時。確定不會自己好的 5 分鐘:herdr 回錯誤或回應格式不對(不認得 `pane.scroll` 或這個 id)、頁面**連續兩次**解析對不上;暫時性的 30 秒:herdr 連不上或逾時、翻頁期間欄寬變了、輸出追不上、讀取逾時、第一次頁面對不上;讀取 task panic 或被終止 10 秒。成功讀取後清掉該 target 的退避與連續失敗次數。
- **期間有新輸出**見上。放棄、herdr 請求失敗(含 target 不是 herdr 認得的 pane id)時歷史維持 model 原本累積的(不比以前差)。alternate screen 不讀。
- **已知限制**:翻頁期間桌面 herdr 與其他控制端的捲動位置會被改動(讀完還原,期間使用者自己捲動會被蓋掉);兩個請求之間剛好擠掉的列、與最後一次檢查後到畫面定下來之間捲出去的列,只能用內容比對與補讀盡量縮小,不能完全消除;scrollback 已滿又持續高速輸出時頁界一直偏移,重來幾次後放棄;Pane 起始就停在非 0 的捲動位置時,model 的畫面是那個捲動後的 viewport(既有行為)。
- 測試:`scrollback.rs` 的單元測試用記憶體假 Pane(會依捲動位置對 model 推 frame),涵蓋沒人開串流、慢輸出之後一次捲過整頁、10,000 行上限、位置還原(成功、失敗、呼叫端取消、panic)、frame 不外送、model 追上畫面才放行、期間新輸出(變長、scrollback 已滿的擠掉、讀取之間偏移、還原當下才捲出)、欄寬改變、失敗退避、還原重試;`pane_terminal.rs` 用 `cat` 當 herdr 驗證放行後補送完整畫面;真 herdr 實測用 `#[ignore]` 的 `real_herdr_full_scrollback`(`PURRDR_REAL_HERDR_SESSION`、`PURRDR_REAL_HERDR_PANE` 指到自己開的測試 session)。

## 發行

- 升 `host-service/service/Cargo.toml` 的 version(`Cargo.lock` 用 `cargo update -p purrdr-host-service --offline` 同步),並在 `host-service/CHANGELOG.md` 最上面加 `## <版本>` 一段給一般使用者看的更新說明(CI 會檢查)。
- 合併進 `master` 且改到 `host-service/`(不含 md)但**沒升版號**時,Release workflow 自動發 `<下一個正式版>-beta.N` 的 prerelease(先 draft、檔案傳完才公開、不標 Latest),只留最近 20 個;「下一個正式版」是已發行最高正式版(或 Cargo 版號,取較大者)升次版號。版號與清理邏輯在 `scripts/host-service-beta.sh`,測試 `scripts/tests/host-service-beta-test.sh`。`release/*` 不發 beta;正式版(含 `release/*` 的修正版)版本高於已發行的所有正式版才標 Latest(raychiutw/purrdr.host#189,`purrdr.host#ADR-0001`)。
- **版號只增不減**(purrdr.host#368,使用者 2026-12-17 決定,全部 repo 一致;起因 purrdr.ios#1429 打了舊版 tag 後 Beta 版號往回跳):正式版與 beta 共用一條遞增序列。beta 是「下一個正式版」的 prerelease(`0.28.0-beta.N`),依 semver 低於 `0.28.0`,所以正式版接續它;beta 序號取 `run_number`(全 workflow 單調遞增,跨基底也不歸零)。守門在 `scripts/host-service-beta.sh guard <版號> <分支>`,與產生 beta 版號的 `next` 共用同一個 `highest_base`／`ver_ge`:發行的版號不得低於已發布的最大版號(正式版與 beta 基底一起比);所有分支(含 `release/*`)一律比全域最大版號,舊線修正也一律往上發(0.28.0 已發,修 0.27 就發 0.28.1;使用者 2026-12-20 決定,`docs/adr/0034-version-monotonic.md` 更新 ADR-0001 的舊線修正規則);beta 的基底必須高於已發行的最高正式版。Release workflow 在 version job(建置前)與建立 Release 前(用最新清單,涵蓋建置期間別的 run 先公開)各跑一次,倒退就失敗。`next` 遇到已有更高的 beta 基底(例如正式版被撤回)也沿用它、不往回跳。重跑同一個 run 沿用同一個版號,不會更小;兩條流程並行由 `concurrency` 與公開前的 guard 擋。測試 `scripts/tests/host-service-beta-test.sh`(含 mutation:把守門改壞測試必須轉紅)與 `host-service-release-test.sh`(檢查兩處都有呼叫)。
- 合併進 `master` 後 Release workflow 自動建置、簽章、公證並發行，Release 頁面的「本版更新」取自那一段。
- README 只寫用途、主要功能與安裝;其餘細節放安裝說明網頁或這份文件。
