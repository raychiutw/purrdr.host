# Codex 共用 app-server daemon 錄製(raychiutw/purrdr.host#197)

錄製時的 Codex 版本:**codex-cli 0.174.0**(Homebrew,macOS arm64;daemon 為同版 `codex app-server --listen unix://`)。
升級 Codex 後要重錄並換資料夾名,不要就地改檔。

這份 fixture 給 `host-service/service/tests/support/codex_app_server.rs` 的 `FakeCodexAppServer` 重播,是 Codex 即時層的唯一新測試切面。

## 檔案

| 檔案 | 內容 |
| --- | --- |
| `01-thread-resume-and-agent-message.ndjson` | `initialize`、`thread/start`、`turn/start`,`item/agentMessage/delta` 串流到 `turn/completed`;之後第二個 client 以 `thread/resume` 加入同一個執行緒(回應內含完整 turns) |
| `02-approval-user-input-and-preempt.ndjson` | 兩個 client 都 `thread/resume` 同一個執行緒。(1) `item/commandExecution/requestApproval`(`echo hello`,`approvalPolicy: untrusted`)兩端都收到,A 回 `accept`,雙方收到 `serverRequest/resolved`;(2) Plan 模式下 `item/tool/requestUserInput`(isBlocking)兩端都收到,**B 搶先回答**,雙方收到 `serverRequest/resolved`,A 之後才送的遲到回覆沒有錯誤回應、也不影響後續事件 |

每行一則 JSON:`{"t": 相對秒數, "client": "A"|"B", "dir": "c2s"|"s2c", "msg": <JSON-RPC 訊息>}`。`client` 是錄製時的連線名;`s2c` 同一則廣播會各有一行(每個 client 一行)。

## 真實錄製與手工構造

**全部是真實錄製,沒有手工構造的訊息。** 但錄的不是 Codex TUI,而是**自己寫的腳本 client**(`purrdr-fixture-recorder`)直接連 daemon 的 unix socket,講與 TUI 相同的 app-server 協定(WebSocket 承載的 JSON-RPC)。理由:TUI 需要 pty 互動、難以排程「另一端搶先回答」;daemon 對所有 client 一視同仁,線上往來與 TUI 連線時同格式。尚未驗證的差異:TUI 實際送出的 `initialize` 參數與 `thread/resume` 選項(如 `excludeTurns`)可能與腳本不同,Codex 即時層實作時需要用真 TUI 對照一次。

- 傳輸:`unix://` 的 control socket 是 **WebSocket(`GET /` 升級)**,每個文字 frame 一則 JSON-RPC,訊息沒有 `"jsonrpc":"2.0"` 欄位(server 端回的訊息不帶)。
- `item/tool/requestUserInput` 要在 `turn/start` 帶 `collaborationMode: {mode: "plan", settings: {model}}` 才會出現。
- server 發起的請求(核准、提問)的 `id` 從 0 起算,每個連線共用同一個 id(同一則請求廣播給所有已 `thread/resume` 的 client)。
- 另一端已回答後,`serverRequest/resolved`(`params.requestId`)廣播給所有 client;之後再送來的回覆被靜默忽略。

## 清洗(提交前)

- 移除與帳號相關的通知:`account/updated`、`account/rateLimits/updated`、`turn/moderationMetadata`。
- 取代欄位:`userAgent`(含主機與 OS 版本)、`serverName`(主機名)、`installationId`、`codexHome` 與所有路徑(換成 `/tmp/codex-fixture-home`、`/tmp/codex-fixture-work`)。
- 所有 UUID(thread、turn、item、session id)依出現順序換成 `00000000-0000-4000-8000-0000000000NN`,同一個 id 前後一致。
- 錄製用隔離的 `CODEX_HOME`(只複製登入檔、錄完整個刪除)與空的工作資料夾,提示詞為無害的測試句;Codex 回覆內容與其內建提示詞原樣保留。

## `agy acp` 能否接手 `--conversation`

**結論:能力上可行,端到端未驗證。**

- `agy acp`(Antigravity 1.5.21)本身**沒有** `--conversation` 旗標;`--conversation`／`-r`／`--resume` 是 `agy` 互動模式的旗標(「以 ID 續接先前的對話」)。
- `agy acp` 的 `initialize` 回應宣告 `loadSession: true`,`sessionCapabilities` 含 `resume`、`load`、`list`、`close`,所以以 ACP 的 `session/load`／`session/resume` 帶 session id 接手既有對話,是協定上提供的路徑。
- **已實測(2026-12-05,使用者同意讀取 agy 資料,Antigravity 1.5.21):**
  - ACP 的 `session/list` 回傳的 `sessionId` 與 `agy conversations list` 的對話 ID **相同**(例如 `2127a24b-d4b0-41bf-9423-613618b72895`、`e06bfc7d-d084-46fa-b35d-fa955eb81586` 兩邊都出現)。
  - 對既有對話送 `session/load`(帶該對話的 `sessionId` 與它原本的 `cwd`)會**重播完整歷史**:以 `session/update` 通知依序送出 `user_message_chunk`、`tool_call`(含 `args` 與 `status`)、`agent_message_chunk`。載入後該對話的修改時間沒有變(唯讀)。
  - 注意:`session/list` 的 `cwd` 對沒有紀錄 cwd 的對話,會回報成目前的工作目錄(曾見到一筆標題為既有對話、`cwd` 是呼叫當下的資料夾);`session/load` 要帶對話原本的 `cwd` 才符合。
- 結論:`agy acp` 能以 ACP 的 `session/load` 接手 `agy` 的既有對話並讀到歷史;即時續接(`session/resume` 後送 `session/prompt`)沒有實測,因為那會產生新的模型呼叫與對話變動。
