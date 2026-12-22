# ADR-0039:Claude 的 session 以行程自己的紀錄更正

日期:2026-12-22
狀態:已決定(raychiutw/purrdr.host#430;Claude Code 2.1.354／2.1.355 + herdr 0.9.5,macOS)。

## 背景

Claude Code `/branch` 換了 session id 與對話紀錄檔,herdr 的 `agent_session` 仍是舊的:聊天讀舊檔,之後的回覆都看不到。
`claude_fork::follow_forks`(#340)靠「分叉檔比原檔新」,但 `/branch` 之後原檔與新檔的修改時間相同,追不到。
Claude Code 在 `<設定目錄>/sessions/<pid>.json` 記著目前的 session。

## 決策

- 比照 ADR-0028,在 `HerdrState` 讀快照的那一處更正 `agents` 與 `panes`,所以 `agents.list`、對話定位與 `expected_session` 比對同一份值。
- 以 `pane.process_info` 的前景行程找紀錄。紀錄格式沒有公開文件,**全部對得上才覆蓋**:pid 相同、`kind` 是 `interactive`、
  `procStart` 等於那個 pid 目前的啟動時間(防 pid 重用;macOS 是 UTC、C locale 的 `ps lstart`,全數字時比 `/proc/<pid>/stat`)、
  session id 是合法檔名且對話紀錄檔存在。同目錄的 `*.key` 不讀。
- 上限 1 秒;查詢失敗(herdr 連不上或回錯、`ps` 失敗、逾時)後 10 秒內不再查,期間**沿用上次的更正**,不退回舊 session
  讓聊天來回跳;herdr 回報的 session 和更正當時不同(Pane 換了)就不沿用。
- 沒有 `sessions` 資料夾就不查行程;紀錄與 herdr 相同時不跑 `ps`。驗過啟動時間的行程(pid 加啟動時間)快取 30 秒;
  紀錄的 `procStart` 改了、pid 不在任何 Pane 前景或超過 30 秒就重驗。
- **補送事件**:更正讓某個 Pane 的 session 改變時,`HerdrState` 發一次通知,app 的事件訂閱轉成它訂過的
  `pane_agent_detected`(沒訂就用那個 Pane 的 `pane.agent_status_changed`),舊版 app 也會因此重讀快照。不另開輪詢:
  靠觀察者每 5 秒讀一次快照,所以 `/branch` 後最慢約 6 秒通知(查詢剛失敗時再加 10 秒)。
- Windows 不更正,維持 herdr 的值。

## 後果

- 協定沒有新訊息或欄位。通知到之前送出帶舊 `expected_session` 的寫入會回 `pane_changed`。
- 觀察者關閉時沒有定期讀快照,只有 app 自己讀快照時才會發現。
- Claude Code 改掉紀錄格式時退回原行為(聊天停在舊 session),不會認錯。
- Linux 的 `procStart` 格式沒有實測過。
