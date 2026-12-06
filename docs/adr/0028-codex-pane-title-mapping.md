# ADR-0028:Codex Pane→thread 對應以 Pane 標題裡的 thread ID 為準

日期:2026-12-06
狀態:已決定(raychiutw/purrdr.host#217;實測於 Codex 0.174.0 + herdr 0.9.5,macOS)。

## 背景

Codex 0.157.0 起,TUI 預設連同一使用者的**共用 daemon**。SessionStart hook 由 daemon 執行,繼承的是最先啟動它的那個 Pane 的環境,herdr 因此把其他 Pane 的 session 報成那個 Pane(認錯)。Codex 的 hook 輸入、rollout `session_meta`、daemon 的 `Thread` 都沒有 client 或 Pane 資訊。上游已有 herdrdev/herdr#4649、openai/codex#48500 在追,維護者表態 herdr 無法可靠修,等 Codex。

目前啟動器固定加 `--no-daemon`(ADR 之外的現行做法,見 GLOSSARY「共用 daemon」),所以 Purrdr 開的 Codex Pane 拿不到即時層(#206)與手機核准(#211)。使用者自己打 `codex` 的 Pane 沒有這個保護,現在就可能被認錯。

## 決策

- **對應依據只有一個:Pane 終端機標題裡的 thread ID 前綴。** Codex TUI 可把 thread ID 寫進自己 Pane 的標題(`config.toml` 的 `tui.terminal_title` 含 `thread-id`);標題是該 Pane 自己的 TUI 寫的,不會像環境變數被別的 Pane 繼承。主機服務讀 herdr 回報的 Pane `terminal_title`,與 daemon 的 `thread/loaded/list` 比對。**不用** cwd、啟動時間等推測(同資料夾多 Pane、`/new`、`resume` 時分不出來)。
- **寧可不對應也不認錯。** 標題沒有 thread ID、前綴對到零個或多個 daemon thread,一律「未綁定」:app 不顯示該 Pane 的即時層與核准。
- **不快取。** 每次都讀 Pane 當下的標題;`/new`、`resume` 之後標題跟著變,對應也跟著變,不需要特別處理。daemon 裡沒有 Pane 的 thread(`/new` 留下的舊 thread、ephemeral thread)忽略,以 Pane 標題為準;比對用 `thread/loaded/list`,不用 `thread/list`(rollout 落地前是空的)。
- **修正放在主機服務。** 對 Codex 的 daemon 情境,對應表由主機服務維護,不採用 herdr 回報的 `agent_session`,不等上游。
- **標題設定要使用者同意。** 在 `config.toml` 的 `tui.terminal_title` 後面加 `thread-id`,流程比照 Agent 整合(`agent_integration`):先列出會改的檔案、取得同意才改、寫還原紀錄,還原只移除我們加的那一項,使用者原有設定保留。不用 `-c` 注入:帶 `-c` 的 Codex 不連 daemon(實測)。
- **啟動器依設定決定。** 啟動時檢查 `config.toml` 有 `thread-id` 標題才省略 `--no-daemon`、連 daemon;沒有就維持 `--no-daemon`(現狀)。macOS 先做,Windows 在有實測前保持 `--no-daemon`。

## 實測依據(隔離的家目錄與獨立 herdr session)

- `config.toml` 設 `tui.terminal_title = ["thread-id"]`、不帶 `-c`:Codex 連 daemon,標題含 ID。帶 `-c`:標題一樣有 ID,但不連 daemon。
- 標題被 Codex 截斷成 ID 前 29 字元加 `...`(共 32 字元);herdr 原樣保留。
- 同資料夾兩個 Pane:標題前綴不同,各自對得上 daemon thread。
- `/new`:標題在 0.5 秒內變成新 thread 的 ID;舊 thread 仍留在 daemon。
- `codex resume <id>`:標題是被 resume 的 ID。結束 Codex 後標題回到 `null`。
- 剛啟動、未送訊息時標題就已含 ID。
- 前綴唯一性:thread ID 是 UUIDv7,前 29 字元約含 46 位元隨機;連續建立 40 個 thread 無重複。同一毫秒內碰撞沒有實測,依格式分析視為可忽略,若真的對到多個 thread,依「寧可不對應」處理為未綁定。

## 已知缺口

Windows 的標題行為、Codex 忙碌時標題是否被改寫、`terminal_title` 放多個項目時 29 字元預算是否改變,尚未實測。ADR 的啟動器行為先只在 macOS 開放。
