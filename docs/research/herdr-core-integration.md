# Purrdr 能不能接 herdr-core(`hc`)?

調查日期：2026-12-12。只引用 herdr-core、herdr-app、herdr 與 purrdr.host 的原始碼與文件,以及本機**唯讀**指令的輸出;每項結論附來源。**沒有改任何既有檔案,沒有 run／send／kill／attach 任何東西。**

標示：**事實** = 從原始碼、文件或本機輸出直接看到;**推測** = 依事實推論、還沒實測;**未驗證** = 沒找到第一手證據。

## 版本與來源前綴

| 前綴 | 對象 | 版本 |
| --- | --- | --- |
| `core:` | [herdrdev/herdr-core](https://github.com/herdrdev/herdr-core)(`hc`) | master `fd5e917f`(2026-12-11),`Cargo.toml` 版號 0.1.23 |
| `app:` | [herdrdev/herdr-app](https://github.com/herdrdev/herdr-app)(桌面版 Herdr.app) | master `3b155aa7`(2026-12-11) |
| `herdr:` | [herdrdev/herdr](https://github.com/herdrdev/herdr)(現在 Purrdr 接的 `herdr server`) | master `fc0f99a5`(2026-12-05),本機 `herdr 0.9.5` |
| `host:` | 本 repo | master `e8921669`(0.24.0) |
| 本機 | `hc 0.1.23`(`~/.local/bin/hc` → `~/.local/share/herdr-core/current/...`,今天 07:39 已由 0.1.17 更新)、`herdr-app 0.1.21`、core 執行中 | — |

路徑可直接接到 `https://github.com/herdrdev/<repo>/blob/<commit>/<路徑>`。以 shallow clone 讀取，沒有執行。

## 結論摘要

- **可以接,而且 core 的對外介面比 herdr 的 socket API 更適合第三方 client**:有 OpenRPC 規格、`hc connect` 把協定接到 stdin/stdout、`hello` 帶 `generation`／`version`／`methods`／`features`、並有 CI 測試保證「API 只增不減」(`core:schema/README.md:5-20`)。第一方桌面 App 就是這樣當 client 的(`app:src/hc.rs:239-241, 369`)。
- **但它是 preview**(「protocol generation 1, version 0.x」,`core:schema/README.md:12`),**而且沒有任何認證**(`core:docs/security.md:24`)。穩定度與 herdr 0.9.x 的 socket API 同級,不是更差也不是更好;差別在 core 有明文的相容規則。
- **能力上不是一對一替換。** core 只有「terminal」這一層:沒有 workspace／tab／pane／worktree、沒有 agent 概念、沒有 plugin、沒有 `session.snapshot`。Space／tab／版面是 **Herdr.app 自己存在 core 的一份文件(`doc.get herdr-app`)裡**(`app:src/mirror_sync.rs:77`),格式是 App 私有的、沒有公開承諾。
- **最大缺口是 agent 狀態怎麼來**。core 只信 OSC 7501,不認 Claude／Codex、不裝 hook、「不接受 per-agent integration」(`core:CONTRIBUTING.md:5`)。Purrdr 現在靠的 `herdr integration install` 與 `HERDR_PANE_ID` hook 在 core 上都不存在,要自己讓 Claude／Codex 送 OSC 7501(**未驗證可行,見〈需要實測〉**)。連帶地 `agent_session`(對話紀錄定位)、權限請求對應 Pane 也要換機制。
- **最大的好處**:`terminal.attach` 給的是**真正的 PTY 原始位元組**(含首次繪製、輸入模式),herdr 的 `terminal session observe/control` 給的是「viewport 差異 frame」、拿不到輸入模式與歷史(ADR-0025 的已知限制,`host:docs/adr/0025-pane-terminal-replay-model.md`)。另外**遠端機器(`vps/t7`)免費**:core 自己用 SSH 把遠端 terminal 併進同一份清單與事件流(`core:docs/machines.md:20-60, 111-130`)。
- **建議**：在 host-service 的 herdr 層上方抽一個 `AgentHostBackend` 介面,先做 core backend 的**唯讀子集**(列 terminal／狀態／事件／讀畫面／串流／送鍵),結構操作(建 workspace／tab、worktree)與 agent 對話紀錄對應分階段做。app 協定不必動(`pane_id` 本來就是字串),但 **`pane_id` 驗證規則要放寬**(core 的遠端位址有 `/`,現行 `is_valid_target` 會擋掉)。細節見〈建議〉。

---

## 1. Purrdr 實際用了 herdr 的哪些能力(自行回原始碼核對)

> 另一份研究(`/Users/ray/Projects/orca/docs/research/orca-api-for-purrdr.md` §1)列過一張清單。下面是我重新 grep 的結果,方法名稱與出處一致;補上它沒寫到的兩點(`session.snapshot` 實際讀了哪些欄位、`events.subscribe` 之外的事件用途)。

### 1.1 通道

| 通道 | 用途 | 來源 |
| --- | --- | --- |
| herdr 本機 socket(NDJSON,每請求一條連線;訂閱連線保持開著) | 查詢、操作、事件 | `host:host-service/service/src/herdr_client.rs:1-4, 62-80` |
| 子行程 `herdr terminal session observe|control <target>` | Pane 即時終端機串流;常駐觀察者(每 Pane 一個,上限 16) | `host:host-service/service/src/pane_terminal.rs:1-2, 69`;`host:docs/adr/0025-pane-terminal-replay-model.md` |
| 子行程 `herdr integration …` | 代裝 Claude／Codex 等狀態整合 | `host:host-service/service/src/agent_integration.rs:259-290` |
| herdr plugin(`pane.agent_status_changed` → `notify.sh`) | 推播的備援路徑 | `host:host-plugin/herdr-plugin.toml` |
| 環境變數 `HERDR_ENV`／`HERDR_PANE_ID` | Claude hook、Codex 啟動器辨識所在 Pane | `host:host-service/service/src/claude_hook.rs:40-41`;`codex_launcher.rs:5, 35, 93` |

認證:herdr socket 無 token,靠檔案權限(同使用者)。

### 1.2 用到的 socket 方法

由 `grep` 全部 `host-service/service/src` 得到(次數為字串出現次數):

| 類別 | 方法 | 出處 |
| --- | --- | --- |
| 健康檢查 | `ping` | `connection.rs`(3 處) |
| 全貌 | `session.snapshot`(讀 `workspaces`／`tabs`／`panes`、`agent`、`agent_status`、`agent_session`、`cwd`、`label`、`layouts[].panes[].rect`、`scroll.viewport_rows`) | `herdr_state.rs:1-4, 22, 70-110`;`host:docs/adr/0025-…md`(rect 的用途) |
| 事件 | `events.subscribe`(`pane.created`／`pane.closed`／`pane.agent_status_changed`)、`events.unsubscribe` | `herdr_state.rs`、`herdr_client.rs:61-63` |
| 讀畫面 | `pane.read`(`source: visible|recent`、`format: text|ansi`、`lines`) | `pane_screen.rs:22-60` |
| 送輸入 | `pane.send_text`、`pane.send_keys` | `connection.rs` |
| Agent | `agent.prompt`(可帶 wait)、`agent.wait`、`agent.get`、`agent.start` | `connection.rs`、`agent_observer.rs`、`structure_operations.rs` |
| 結構 | `workspace.create/rename/close`、`tab.create/rename/close`、`worktree.create` | `structure_operations.rs` |
| 其他 | `pane.process_info`(純 shell 是否 idle)、`pane.report_metadata`(在場回報) | `shell_activity.rs`、`pane_presence.rs:1-60` |

### 1.3 不靠 herdr socket、但依附 herdr 身分的功能

- 對話紀錄:用 herdr 回報的 `agent_session` 定位 Claude／Codex 的 transcript 檔(`host:host-service/service/src/transcript.rs:1-3`)。
- 權限請求／提問卡:Claude 用 Purrdr 自己的 hook,Codex 連 Codex daemon;都用 `HERDR_PANE_ID` 或 Pane 標題對回 Pane(ADR-0028)。
- 推播:主機服務自己送(`direct_push.rs`),herdr plugin 只是備援。**主機服務的常駐 Agent 觀察者已經是推播與 Send When Done 的主要來源**(`host:docs/adr/0012-host-service-resident-agent-observer.md`),所以 plugin 缺席對 core 不是阻礙。

---

## 2. herdr-core 的對外介面

### 2.1 連線、協定與認證

- **事實**:Unix 用 Unix socket、Windows 用 named pipe;預設路徑 `$XDG_RUNTIME_DIR/herdr-core/<session>.sock`,否則 `/run/user/<uid>/herdr-core/`,再不然 `~/.local/state/herdr-core/<session>/`;`HC_SOCKET` 可覆寫,`HC_SESSION` 選另一個 core(預設 `default`)(`core:docs/security.md:62-80`)。本機實際在 `~/.local/state/herdr-core/default/default.sock`(`ls` 確認)。
- **事實**:`hc connect` 把同一個協定接到 stdin／stdout,`ssh box hc connect` 就是遠端 core(`core:schema/README.md:23-26`)。Herdr.app 就是 spawn `hc connect` 當子行程,不自己找 socket(`app:src/hc.rs:369-380`)。
- **事實**:預設是 **plain mode**:JSON-RPC 2.0、一行一則,「Any language or `socat` works」。`hello {"framed":true}` 之後切到 **framed mode**,每個 frame 是 `[channel u32][kind u8][len u32][payload]`,最大 16 MiB;channel 0 走 JSON-RPC,其他 channel 走串流位元組(`core:schema/README.md:28-62`)。**`terminal.attach` 與上傳只能在 framed mode 用**。
- **事實**:錯誤是 JSON-RPC error,`data.kind`(如 `not_found`、`conflict`、`unavailable`、`needs_update`)是穩定的(`core:schema/README.md:36-40`)。
- **事實:沒有認證。**「There is no separate API password or per-client permission check. Other programs running as your account are part of the trust boundary.」Unix 靠 state／socket 目錄 0700;Windows 靠 named pipe ACL(`core:docs/security.md:18-33`)。Core 不是 sandbox,能連就能跑指令、讀寫檔(`core:docs/security.md:3-4`)。這與 herdr socket 同級,Purrdr 的裝置核准(ADR-0026)與 `no_command_execution` 邊界要繼續擋在前面。
- **事實(嚴重性要注意)**:core 的 API 有 `machine.exec`、`file.read/write/edit`、`machine.add`、`network.*`、`server.stop`(`core:schema/hc.openrpc.json` 的 methods)。Purrdr 的 backend 必須**白名單**只呼叫需要的方法,不能把 core 當成 passthrough,否則會破壞 ADR-0010 的窄 API 界線。

### 2.2 文件與相容性承諾

- **事實**:`core:schema/hc.openrpc.json` 是全部 36 個方法的 OpenRPC + JSON Schema,由 Rust 型別產生,過期測試會失敗;`hc schema` 與 `rpc.discover` 回同一份(`core:schema/README.md:1-12`)。本機 `hc schema` 回 `version 0.1.23`、36 個方法(實測)。
- **事實**:相容規則寫得很具體:`released.openrpc.json` 記錄上次發行的 API,「a test fails on any change that would break a client of it: a removed method, param or result field, a new required input, an input that accepts less, or an answer that can carry a new kind of value」。真要破壞要換 protocol generation(`core:schema/README.md:14-20`)。**這比 herdr socket API 的承諾明確**(Purrdr 現在靠 `unknown variant` 錯誤字串判斷方法不存在,`host:host-service/service/src/herdr_client.rs:29-35`)。
- **事實**:能力協商有現成機制:`hello` 回 `generation`、`version`、`methods[]`、`features[]`(本機:`framed attach events status shell resize_notifications automatic_input restart_environment put_chunks`)。App 的做法:鎖 `GENERATION = 1`、宣告 `USES`(需要的方法)、`core_min = 0.1.11`,缺什麼就請使用者更新(`app:src/hc.rs:239-241, 274-296`;`app:distribution/core-version`)。
- **事實**:宣告為 preview。`hc` 本身會自動更新(`hc update`、App 的 Automatic 模式會在更新後更新 core,`app:docs/security.md:46-47`);更新時 core 重啟、terminal 繼續跑,但**事件 `seq` 會重來,必須重新 snapshot**(`core:schema/README.md:220-224`)。本機 hc 今天就從 0.1.17 變 0.1.23。

### 2.3 方法一覽(36 個,`core:schema/hc.openrpc.json`)

| 群組 | 方法 |
| --- | --- |
| 核心 | `hello`、`server.status/stop/restart`、`rpc.discover` |
| Terminal | `terminal.run/list/get/kill/rm/keep/label/read/attach/send/wait/keys/interrupt/put*` |
| 事件 | `events.subscribe` |
| 文件 | `doc.get/set`(App 版面就存這裡) |
| 無 terminal 的操作 | `machine.exec`、`file.read/write/edit` |
| 機器／網路 | `machine.add/list/connect/rename/rm/access/block`、`network.*`(hosted login、invite、relay) |
| 範本 | `templates.list` |

**沒有**:workspace／tab／pane／worktree、`agent.*`、plugin、`session.snapshot`、設定 status 的方法(status 只能由程式經 OSC 7501 自己送)。

### 2.4 Terminal 記錄(`terminal.list`／`get`／事件 snapshot 共用)

本機 `hc get t4` 實際輸出的欄位:`address`(`t4`,遠端為 `machine/t4`)、`argv`、`cwd`、`cols`／`rows`、`state`(`live`／`finished`)、`pid`、`foreground{name,argv,cwd,pid}`、`keep`、`labels{}`、`name`、`parent`、`status`／`records`／`reported`／`status_ms`(OSC 7501)、`turn`、`title`、`identity`、`created_ms`、`finished_ms`、`exit_code`、`reason`、`screen`。schema 在 `core:schema/hc.openrpc.json` 的 `components.schemas.Terminal`／`Status`。

Status 欄位:`state`(`idle|working|done|blocked|error`)、`kind`(`permission|question|auth`,僅 blocked)、`progress`、`app`(如 `claude-code`)、`title`、`msg`(`core:crates/herdr-core/src/status.rs:12-30`)。

### 2.5 狀態怎麼進來:OSC 7501,且 core 只信它

- **事實**:「Core stores what it reports. It does not guess from screen text or recognize agent brands. A program that does not report status has none.」(`core:README.md:151-155`;`core:AGENTS.md:34`)。
- **事實**:格式 `OSC 7501 ; state=working:app=claude-code ST`,欄位 `state`／`kind`／`id`／`app`／`title`(base64)／`msg`(base64)／`progress`;`working`／`blocked` 在程序結束或出現新 shell prompt 時自動丟棄,`done`／`error` 保留(協定頁 <https://www.superlogical.com/rex/docs/build/program-status.md>)。herdr server 也實作同一個協定(`herdr:src/pane/osc.rs`、`herdr:src/pane/terminal.rs:47`)。
- **事實**:官方立場:「We don't add per-agent integrations or hooks … Agent-specific status support belongs in the program or its integration, not core.」(`core:CONTRIBUTING.md:5`)。範本也「do not install agents or configure their status reporting」(`core:docs/templates.md`)。
- **事實**:本機 `~/.claude/hooks/herdr-agent-state.sh` 是 **herdr server 的**整合(檢查 `HERDR_ENV`、`HERDR_SOCKET_PATH`、`HERDR_PANE_ID`,對 herdr socket 送報告)。在 core 的 terminal 裡這三個變數不存在,hook 會直接 `exit 0`。core 的 terminal 注入的是 `HC_TERMINAL_ID`(`core:crates/herdr-core/src/client.rs:343`;`core:skills/herdr-core/SKILL.md`)。
- **未驗證**:Claude Code、Codex 本身是否會送 OSC 7501。我在 herdr-core／herdr-app 原始碼與 7501 協定頁都沒有找到「某某 agent 會送」的說法;兩個 repo 裡出現 `claude-code`／`codex` 的地方都是**測試或示範腳本手動 `printf` 假造報告**(`app:scripts/notes-clips/peek.sh`)。本機也沒有任何有 status 的 terminal可供觀察(兩個 terminal 都是 zsh,`reported:false`)。

### 2.6 讀畫面與歷史:`terminal.read`

- **事實**:參數只有 `terminal`、`lines`(畫面上方的歷史行數,預設 0 = 只讀可見畫面);回傳 `{text, complete, how: screen|history|stitched, why}`(`core:schema/hc.openrpc.json`)。**只有純文字,沒有 ANSI 版本,也沒有 `source: visible|recent` 的選項**(herdr 的 `pane.read` 有,Purrdr 兩個都用,`host:host-service/service/src/pane_screen.rs:22-35`)。
- **事實(對 Purrdr 關鍵)**:全螢幕程式(TUI)在 `working`／`blocked`／`error` 時**不會被捲動讀取**,`complete:false` + `why`(`core:schema/hc.openrpc.json` 的 `ReadResult.why`;`hc --skill` 也說 history 讀取可能要捲動程式)。Claude Code／Codex 的 TUI 剛好在「需要你」時最需要讀畫面(提問卡),所以**只讀可見畫面是否完整要實測**。
- 本機實測:`hc read t5 --json` → `{"complete":true,"how":"screen","text":"…"}`。

### 2.7 即時串流:`terminal.attach`

- **事實**:回傳 `channel`,首包是「目前畫面(可選歷史)、最新 status、title,以及 `CSI ?9001`」,之後是程式的**原始輸出位元組**(已回覆過的終端機查詢會被扣掉);viewer 的按鍵直接當 DATA 寫回同一個 channel;支援 `RESIZE`／`FOCUS`／`FACTS`／`CREDIT`／`CLOSE`、`SIZE_CONTROL`(誰是 leader)與 `observe: true`(只看、不打字、不改大小)(`core:schema/README.md:65-153`)。
- **事實**:流量控制:每條串流 256 KiB credit,viewer 落後超過 4 MiB 就改送重繪,不拖慢其他 channel(`core:schema/README.md:144-148`)。
- **事實**:`core` **不替 viewer 編碼按鍵**,viewer 要自己照程式的鍵盤模式編碼(`core:schema/README.md:70-72`)。Purrdr 現在 `pane.terminal.input` 傳的是 bytes(`pane_terminal.rs:MAX_INPUT_BASE64_LENGTH`),方向一致。
- **推測(好處)**:拿到原始位元組之後,ADR-0025 那段「herdr frame 不是 PTY 輸出、沒有換行、沒有模式、歷史有缺口」的限制在 core 上會消失;headless model 可以直接吃 PTY 並解析 DECCKM／Kitty／bracketed paste 等模式(ADR-0025 當初「herdr Pane 不做,因為拿不到」)。
- **本機 CLI 沒有等價的非互動串流指令**:`hc attach` 需要 TTY(給人用),`hc events` 只有事件。要串流只能自己講 framed 協定(直接連 socket,或像 App 一樣 spawn `hc connect`)。

### 2.8 事件訂閱:`events.subscribe`

- **事實**:先回 snapshot(`seq` + 符合條件的 terminal 清單,含遠端 `machine/tN`),之後依序推 `created|lost|restarted|keep|finished|removed|status|turn|title|labels|size|foreground|doc`;`heartbeat` 每 15 秒、落後會收到 `missed` + 新 snapshot;可依 `terminal`／`children_of`／`labels`／`docs` 過濾(`core:schema/README.md:155-224`)。本機 `hc events` 實測 4 秒,收到 `{"channel":null,"seq":0,"terminals":[…]}` snapshot。
- **事實**:`status` 事件帶整份 status 與 `status_ms`;一個 turn 結束時**先送 `status` 再送 `turn`**(`app:docs/labels.md:16-30`)。「需要你」= `status.state ∈ {blocked,error}`,且 `kind` 區分 permission／question／auth(herdr 沒有 `kind`)。「完成」= `turn` 事件(turn 計數每次離開 `working` 就加一)。
- **事實**:跨 client 的「已看過」狀態是約定好的 label:`herdr.seen=<turn>`(`turn > herdr.seen` 才是 done,否則 idle)、`herdr.pinned=1`(`app:docs/labels.md`)。Purrdr 若照這個約定讀寫,手機看過後桌面版的 done 也會消失。
- 與 Purrdr 現有觀察者對照:`events.subscribe` 事件 + `terminal.list`(重連對帳)可取代 `events.subscribe` + `session.snapshot`;`seq` 隨 core 行程重來,**重連一律要重新 snapshot**。

### 2.9 送輸入、等待、中斷

| 方法 | 語意 | 注意 |
| --- | --- | --- |
| `terminal.send {text, force?, if?, wait?, timeout?}` | **貼上文字並按 Enter**;等人的未送出草稿(最多 60 秒),否則約 3 秒安靜後才送;`blocked` 時預設拒絕(`force`);`if: idle|working` 條件式;`wait` 會等這一個 turn 結束 | 沒有「只貼不送出」。回 `{turn, status, started, wait}` |
| `terminal.keys {keys[]}` | 依程式目前的鍵盤模式編碼按鍵(`enter esc up ctrl+c alt+x f5 a …`);約 3 秒安靜後送;**不等草稿** | 「約 3 秒安靜」會讓回應提問卡的延遲偏高(**待實測**) |
| `terminal.interrupt` | 有 status 的程式送 esc,否則 ctrl+c,並回報結果 | |
| `terminal.wait {output?, children?, timeout}` | long-poll,預設 180 秒就「check in」回來(`ended:false`) | 對應 `agent.wait` |
| `terminal.put` | 把檔案放到 terminal 旁邊(貼圖) | |

來源:`core:schema/hc.openrpc.json`、`hc send|keys|wait --help`(本機)。

### 2.10 建立 terminal／agent

- `terminal.run {argv|line, cwd, name, labels, keep, on, parent, …}` 建立 terminal(`on` = 遠端機器);**沒有 `agent.start`**,agent 就是「用 `argv: ["claude"]` 開的 terminal」(`core:README.md:56-62`)。`keep:true` 讓 core 在崩潰／重開機後以同樣位址補一個 shell(`core:README.md:62-72`)。
- **事實**:Herdr.app 會把「帶 `herdr.space=<id>`／`herdr.tab=<id>` label 的 terminal」顯示在對應的 space／tab,「even one you start yourself: `hc run --keep --label herdr.space=<id> --label herdr.tab=<id> -- claude`」;沒有這兩個 label 的 terminal 不會出現在 Herdr 畫面(`app:defaults/AGENTS.md:146-157`)。

### 2.11 遠端機器

- **事實**:`hc machine add vps` 之後,本機 core 把遠端 terminal 併進同一份 `terminal.list`／事件流,位址是 `vps/t7`;所有以 terminal 為對象的方法都接受 `machine/tN`;程式、檔案與歷史都留在遠端(`core:docs/machines.md:111-130`;`core:README.md:121-130`)。連線可以是 SSH 或自訂 `--via` 指令(WSL、Fly 等,`core:docs/machines.md:69-95`)。遠端 core 若沒有 hc,`machine add --install` 會複製過去。
- **事實**:認證完全交給 SSH;core 不再加一層(`core:docs/security.md:46-53`)。
- **對照**:Purrdr 現在的遠端做法是 app 對每台主機各自連一個 host-service。core 的 machine 機制可以讓**單一 host-service 看到多台機器的 terminal**,但同時代表本機 core 持有對遠端的 shell 權限,信任範圍變大(上面 2.1 的白名單更重要)。**未驗證**其行為(未實測 `machine add`,那會改使用者環境)。

### 2.12 App 的 space／tab／pane 版面在 core 還是 App?

- **事實:在 core 的文件裡,但格式屬於 App。**「Spaces, tabs and splits are stored in each machine's core document, not in the app home.」(`app:docs/security.md:22`;`app:README.md:73`)。實作:`doc.get/set {name:"herdr-app"}`,樂觀鎖(`version`,衝突回 `conflict`)(`app:src/mirror_sync.rs:77, 95`)。
- 本機實測 `doc.get herdr-app`(只讀)回 `{"spaces":[{id,name,folder,tabs:[{id,name,root:{type:"row",children:[{type:"block",content:{terminal:"t4"}}]}}]}], version:6}`。對照 `app:src/mirror.rs:10-45`:`Document{spaces[]}`→`SharedSpace{id,name,folder,tabs[]}`→`SharedTab{id,name,root:Node}`,`Node` 是分割樹,葉節點 `Content::Terminal{terminal}` 或 mod(`app:src/layout.rs:17`)。
- **事實**:焦點、zoom、最近的 space、settled tab、seen 都在**各 screen 自己**(`app:src/mirror.rs:45-60`;`app:defaults/AGENTS.md:141-146` 末句),不在 core。
- **事實**:App 另有自己的控制 socket `herdr-app.sock`(`herdr-app do space.new|tab.new|pane.split …`),要**有開著的視窗**才能用(`app:src/control.rs:1-30`;`app:docs/commands.md`)。
- **含意**:Purrdr 讀得到版面(`doc.get`)——但那份 schema 沒有公開承諾,App 自己保留「這版不認得的欄位」(`app:src/mirror.rs:22, 35`)只是為了不丟資料。**寫入**版面(建 space／tab)有兩條路:(a) 直接 `doc.set`——要實作 CAS、與桌面 App 同時寫會衝突,風險高;(b) `terminal.run` 帶 `herdr.space`／`herdr.tab` label 讓 App「領養」(文件有寫,`app:defaults/AGENTS.md:146-157`),但**App 沒開時沒人建 space**,terminal 只存在於 core。

### 2.13 Hook／環境變數與推播掛點

| herdr(現況) | core |
| --- | --- |
| `HERDR_ENV=1`、`HERDR_PANE_ID`、`HERDR_SOCKET_PATH` 注入 pane | `HC_TERMINAL_ID`(`core:crates/herdr-core/src/client.rs:343`);另有 `HC_SESSION`、`HC_SOCKET` |
| `herdr integration install`(Claude／Codex／…hook,hook 對 herdr socket 回報,帶 `agent_session_id`／`transcript_path`,見本機 `~/.claude/hooks/herdr-agent-state.sh`) | **無**;只有 OSC 7501,沒有 session id／transcript 欄位 |
| herdr plugin(`pane.agent_status_changed`) | **無 plugin 機制**(36 個方法裡沒有,CONTRIBUTING 也不收);掛點是 `events.subscribe` 的 `status`／`turn` 事件 |
| `pane.report_metadata`(側欄 token) | **無**;替代:自訂 label(`terminal.label`,「Labels suit small values that change at human speed … Use the `herdr.` prefix」,`app:docs/labels.md:60-63`),建議用 `purrdr.` 前綴 |

推播掛點:host-service 已有常駐觀察者與 `direct_push.rs`,把觀察者的資料來源從 herdr 事件換成 core 的 `status`／`turn` 事件即可;herdr plugin 路徑(`host-plugin/`)不需要對應物。

---

## 3. 對照表:Purrdr 用到的 herdr 能力 → herdr-core

圖例：**有** = 直接對應;**部分** = 能做但語意、格式或通道不同;**無** = 沒有對應。穩定度:**規格** = 在 OpenRPC 且受「只增不減」測試保護;**約定** = 文件有寫但不在規格;**私有** = 原始碼看得到、沒有承諾。

| # | Purrdr 需要的能力(herdr) | core | 介面 | 穩定度 | 說明 |
| --- | --- | --- | --- | --- | --- |
| 1 | 連線／健康檢查(`ping`) | 有 | `hello`、`server.status` | 規格 | 可同時做版本協商 |
| 2 | 列出 terminal／Pane 清單 | 有 | `terminal.list`(含遠端) | 規格 | 沒有 `pane_id`,以 `address`(`t5`/`vps/t7`)當識別 |
| 3 | workspace／tab 結構與名稱 | 部分 | `doc.get herdr-app` | 私有 | App 的資料;沒開過 Herdr.app 的 core 沒有這份 |
| 4 | Pane 版面(`rect`、分割) | 部分 | 同上,`root` 分割樹 | 私有 | 沒有 cell rect,只有比例樹;Purrdr 的常駐觀察者格數要改用 `terminal.cols/rows` |
| 5 | 全貌 snapshot | 部分 | `terminal.list` + `doc.get` | 規格 + 私有 | 兩次呼叫,沒有原子性;事件 snapshot(`events.subscribe`)是原子的但不含 doc |
| 6 | 事件:建立／關閉 | 有 | `created`／`finished`／`removed`／`lost`／`restarted` | 規格 | 多了 lost／restarted(keep 恢復) |
| 7 | 事件:Agent 狀態變化 | 有(**前提:程式送 7501**) | `status`、`turn` | 規格 | 見 #8 |
| 8 | Agent 狀態來源(Claude／Codex hook) | **無** | OSC 7501 | 約定(協定頁) | core 不裝 hook、不認品牌;需 Purrdr 自備 emitter(**未驗證**) |
| 9 | working／blocked／done 語意 | 部分 | `status.state`、`kind`、`turn`、`herdr.seen` label | 規格 + 約定 | blocked 的 `kind` 更細;「done」要自己用 `turn > herdr.seen` 推 |
| 10 | Agent 種類 | 部分 | `status.app`、`foreground.name` | 規格 | 只有程式自報的字串 |
| 11 | `agent_session`(對話紀錄定位) | **無** | — | — | 需 hook 經 `terminal.label` 寫 `purrdr.session=…`,或依 cwd 掃 transcript(有歧義) |
| 12 | 讀可見畫面(`pane.read` text) | 有(**TUI 忙碌時可能不完整**) | `terminal.read lines:0` | 規格 | `complete`／`why` 欄位會說明 |
| 13 | 讀 scrollback(`source:recent`) | 部分 | `terminal.read lines:N` | 規格 | 只有純文字;全螢幕程式靠捲動拼接 |
| 14 | 讀 ANSI 彩色畫面(`format:ansi`) | **無** | — | — | 只能從 `attach` 串流取得 |
| 15 | 畫面指紋、卡住偵測 | 有 | 以 `terminal.read` 自算;或 `events` 的 `foreground`／`title` | 規格 | 邏輯留在 host-service |
| 16 | 即時終端機串流(observe) | 有,且更完整 | `terminal.attach observe:true`(framed) | 規格 | 原始 PTY 位元組;要實作 framed 協定(frame、credit) |
| 17 | 即時終端機輸入／接管(control) | 有 | `terminal.attach` + DATA/RESIZE/FOCUS/SIZE_CONTROL | 規格 | 「takeover」對應 leader 概念;手機 resize 會影響桌面(見風險) |
| 18 | 送文字(`pane.send_text`) | 部分 | `terminal.send`(貼上 + Enter) | 規格 | 無「只貼不送」;未送草稿等待最多 60 秒 |
| 19 | 送按鍵(`pane.send_keys`) | 有 | `terminal.keys` | 規格 | 約 3 秒安靜才送(**待實測延遲**);即時打字走 #17 |
| 20 | 下 prompt 並等結果(`agent.prompt` wait) | 有 | `terminal.send wait:true` | 規格 | 回 `WaitResult`(`status`/`exit`/`timeout`) |
| 21 | 等待(`agent.wait`) | 有 | `terminal.wait` | 規格 | long-poll,180 秒 check-in |
| 22 | 條件式送出(Send When Done 的比對) | 有 | `terminal.send if:idle` | 規格 | session 比對(#11)仍要自己做 |
| 23 | 中斷 agent | 有 | `terminal.interrupt` | 規格 | herdr 沒有同名方法 |
| 24 | 建立 terminal | 有 | `terminal.run` | 規格 | |
| 25 | 建立 agent(`agent.start`) | 部分 | `terminal.run argv:["claude",…]` | 規格 | 沒有「agent 種類註冊表」;範本可用 `templates.list` |
| 26 | 建立／改名／關閉 workspace、tab | 部分 | 寫 `doc.set herdr-app`、或 `herdr-app do …`(需視窗) | 私有 | 見 §2.12 |
| 27 | `worktree.create` | **無** | — | — | 用 `machine.exec` 跑 `git worktree add` 再 `terminal.run --cwd` 可替代,但那是任意指令執行,要審 |
| 28 | 關閉／結束 | 有 | `terminal.kill`、`terminal.rm` | 規格 | |
| 29 | 純 shell Pane 閒置判斷(`pane.process_info`) | 部分 | `foreground`(name、argv、cwd) | 規格 | 約每 0.5 秒更新 |
| 30 | 在場回報(`pane.report_metadata`) | 部分 | `terminal.label` | 規格 | label 沒有 TTL;要自己清 |
| 31 | 推播掛點(plugin) | 部分 | `events.subscribe` | 規格 | 由常駐觀察者承擔(已經是主路徑) |
| 32 | 權限請求對應 Pane(`HERDR_PANE_ID`) | 部分 | `HC_TERMINAL_ID` | 約定 | hook 要改讀這個變數 |
| 33 | 遠端機器(`vps/t7`) | 有 | `terminal.* on:` / 位址前綴、`machine.*` | 規格 | 見 §2.11 |
| 34 | 認證 | 無(同級) | 檔案／pipe 權限 | — | 與 herdr 相同 |
| 35 | 找 socket | 有 | `HC_SOCKET`／`HC_SESSION`、預設路徑;或 `hc connect` | 文件 | `host:herdr_socket.rs` 的解析邏輯要另寫一份 |
| 36 | 相容性承諾 | 有(較強) | `released.openrpc.json` 只增不減測試 | 規格 | preview、0.x、generation 1 |

---

## 4. 結論:可不可以接?

**可以,而且值得接,但要當成「第二個 backend」而不是替換。**

- 唯讀與串流面(#1、#2、#6、#12、#13、#16、#17、#20-23、#28、#33)core 都有,介面有規格、有相容保證,串流還比 herdr 好。
- 「agent 身分」面(#8、#11、#14、#27)是缺口,**要靠 Purrdr 自己補**,而且 #8 能不能補得起來取決於一個沒驗證的前提(見〈需要實測〉1)。
- 結構面(#3-5、#26)只能靠 Herdr.app 的私有文件;沒有桌面 App 的人(只裝 `hc`)就只有「一排 terminal」,沒有 workspace／tab。這與 Purrdr 的資訊架構(以 workspace／tab 為主)有落差。

### 建議接法:backend 抽象層怎麼切

現況:`herdr_client.rs`(傳輸)→ `herdr_state.rs`(snapshot + 事件 + 對帳)→ 各功能模組(`pane_screen`、`pane_terminal`、`connection`、`structure_operations`、`agent_observer`…)直接用 `HerdrClient`／`herdr` JSON。要並存兩個 backend,縫應該切在**「功能模組看到的語彙」**,不是傳輸:

1. **定義 `AgentHostBackend`(host-service 內部 trait,不進 app 協定)**,語彙用 Purrdr 自己的:
   - `snapshot() -> HostSnapshot { workspaces[], tabs[], panes[ {id, terminal, cwd, agent{kind,status,session?}, size} ] }`
   - `subscribe() -> Stream<HostEvent>`(`PaneCreated|PaneClosed|AgentStatus{pane,status,kind}|TurnEnded`),並負責重連後重 snapshot
   - `read(pane, source, format, lines)`、`send_text`、`send_keys`、`prompt(pane, text, wait)`、`wait`、`interrupt`
   - `open_stream(pane, observe|control, size) -> PtyStream`(位元組 + resize + input)
   - `structure_ops`(建／改名／關 workspace、tab,worktree)——**可為 `Unsupported`**
   - `capabilities() -> {ansi_read, structure, worktree, agent_session, remote, …}`
2. **`HerdrBackend`** 把現有程式搬進去(行為不變、現有 fixture 與相容測試是回歸網);**`CoreBackend`** 新增:`terminal.list`+`doc.get herdr-app` 組成 `HostSnapshot`,`events.subscribe` 轉成 `HostEvent`,`terminal.attach` 轉成 `PtyStream`。
3. **能力缺口用現有的「功能契約」表達**:`welcome.features` 已是協商機制(`host:docs/protocol-compatibility.md`、`GLOSSARY.md` 的功能契約)。core backend 沒有的功能(例如 `worktree`、`ansi_read`)不要出現在 features,app 本來就要依 features 隱藏入口。協定只增不改,所以**新增**選填的 `backend` 欄位與 feature 名稱即可。
4. **`pane_id` 命名空間**:兩個 backend 並存時要避免撞號。建議對外 id 加前綴(例如 `core:t5`、`core:vps/t7`;herdr 沿用原樣),並**放寬 `is_valid_target`**——它現在只允許英數與 `: _ - .`(`host:host-service/service/src/pane_terminal.rs:42-50`),會擋掉 core 的遠端位址 `vps/t7`。這條驗證同時是防止被當成 CLI 選項的保護,放寬時保留「不以 `-` 開頭」。
5. **core 傳輸**:建議 **spawn `hc connect`**(同 Herdr.app),而不是自己解析 socket 路徑與 Windows pipe:版本與路徑規則由 `hc` 處理,而且 SSH 遠端 core 也用同一套。代價:多一個子行程;`hc` 找不到時要有清楚錯誤(Herdr.app 的做法:`cannot run hc connect: is herdr-core installed?`,`app:src/hc.rs:369-375`)。
6. **分階段**:(A)唯讀:列表、狀態、事件、推播、讀畫面;(B)輸入:send／keys／串流;(C)結構:建／關 terminal(`terminal.run`+label 領養);(D)對話紀錄與權限請求(需要 #8、#11 的解法)。(A)(B) 不依賴未驗證的前提也能交付(狀態欄位為空時顯示「未回報」)。
7. **agent 狀態補法(候選,未驗證)**:Purrdr 已經替 Claude／Codex／Antigravity 裝 hook(`claude_hooks.rs`、`antigravity_hooks.rs`)。core 版的 hook 在偵測到 `HC_TERMINAL_ID` 時,(i)把 OSC 7501 寫到 `/dev/tty`(狀態),(ii)`hc label $HC_TERMINAL_ID purrdr.session=<id>`(session 對應,取代 `agent_session`)。

### 缺口與風險

| 項目 | 說明 | 嚴重度 |
| --- | --- | --- |
| Agent 狀態來源 | core 不供應;Claude／Codex 是否自送 7501 未驗證;hook 寫 `/dev/tty` 是否可行未驗證 | **高**(決定「需要你／完成」推播能不能用) |
| 版面是 App 私有資料 | 沒有 Herdr.app 就沒有 workspace／tab;格式無承諾;寫入要處理 CAS 與桌面並存 | 高 |
| 無認證 + API 含 `machine.exec`／`file.*`／`machine.add` | backend 必須白名單;被攻破的 host-service 就是 shell | 高(但與現狀同級,需明文化) |
| preview 0.x | 規格有只增不減保證,但 generation 變動會要求更新;`hc` 自動更新、core 重啟後 `seq` 重來 | 中 |
| 兩套 runtime 並存 | session 不互通(本機 `hc ls` 與 `herdr pane list` 完全不重疊);使用者可能同時開兩個,UI 要分來源;同一台上 herdr server 與 core 並存的資源與混淆 | 中 |
| 手機 resize 影響桌面 | attach 的 leader 會改 terminal 大小(`core:schema/README.md:76-90`);手機要用 `observe` 或 `resumed` 避免搶走大小,但輸入時要 claim | 中 |
| 輸入延遲 | `terminal.keys`／`send` 「約 3 秒安靜」;即時輸入要走 attach DATA | 中 |
| 平台 | core 只有 Windows x86_64、Linux／macOS 的 x86_64／aarch64(`core:README.md:18-20`);Herdr.app 的 macOS 只有 Apple Silicon | 低 |
| 產品面 | `docs/labels.md` 提到「the phone app」是 Herdr 的 client、本機 `t4` 的 `identity` 是 `herdr-mobile`,可能 Herdr 官方有手機端(三個 repo 都沒找到其原始碼,**未驗證**);與 Orca Mobile 同類的定位問題 | 待產品判斷 |

---

## 5. 需要實測才能確定的項目

1. **Claude Code、Codex 在 core terminal 裡會不會送 OSC 7501?** 方法:`HC_SESSION=purrdr-test hc run --bg … claude`(隔離 session),`hc events` 看有沒有 `status` 事件。再試:hook 以 `printf '\033]7501;state=working:app=claude-code\033\\' > /dev/tty` 能不能被 core 收到(hook 子行程是否有 controlling tty)。
2. **TUI 在 `working`／`blocked` 時 `terminal.read` 的 `complete`／`why`**:能不能拿到提問卡所在的可見畫面(Purrdr 的提問卡解析靠它)。
3. **`terminal.keys` 與 `terminal.send` 的實際延遲**(「約 3 秒安靜」是上限還是固定等待),以及 `draft_wait` 在手機送出時的行為。
4. **framed `terminal.attach` 的串流延遲**:可重用 `scripts/terminal-latency.sh` 的量測法(`host:docs/terminal-latency.md`),與 herdr `terminal session control` 比 p50／p95。
5. **observe 與 leader／size 協商**:手機 attach 時桌面視窗的大小是否被改、`resumed:true` 的實際行為。
6. **事件在 core 重啟(`hc update`／`server restart`)時的表現**:訂閱連線是否斷、重連後 `created` 是否重放。
7. **遠端機器**:`hc machine add` 後 `events.subscribe` 是否真的包含 `vps/tN`、斷線重連時的 `created`／`removed` 重放(只讀文件,未實測,因為會改使用者環境)。
8. **`doc.get herdr-app` 在沒開桌面 App 時是否存在**、App 更新後格式是否改動(取一份快照做 schema 回歸)。
9. **herdr server 與 core 同機並存**時 Purrdr 的 UI 與資源行為。

## 6. 本機執行過的唯讀指令

`hc --version`、`hc --help`、`hc --skill`、`hc ls`(兩個 zsh terminal,`t4`／`t5`)、`hc get t4`、`hc read t5 --json`(只取可見畫面)、`hc events`(逾時 4 秒後結束)、`hc schema`、`hc server status`、`hc send|keys|wait|events --help`、`herdr-app --version`;另用 `hc connect` 手送 `hello` 與 `doc.get {name:"herdr-app"}` 兩個**唯讀** RPC(確認版面文件格式)。沒有 run／send／keys／kill／attach／machine／update,沒有重啟 core。

## 7. 沒能驗證的地方

- 所有「需要實測」章節的項目;尤其 #1(agent 狀態來源)與 #2(忙碌時讀畫面)。
- Claude Code／Codex 原生是否送 OSC 7501:沒有第一手證據,也沒有否定的證據。
- Herdr 官方手機 App:本機 terminal `t4` 的 `identity` 為 `herdr-mobile`、`labels.md` 提到 phone app,但原始碼不在 herdr-core／herdr-app／herdr 三個 repo(grep `herdr-mobile` 無結果),無法判斷其協定(可能就是 `hc connect` over SSH,**推測**)。
- `terminal.send` 的 draft／quiet 等待時間的實際影響、framed 串流的 backpressure 行為:只讀文件。
- 兩個 backend 並存時 `herdr` 與 core 的 OSC 7501 重複處理:未試。
