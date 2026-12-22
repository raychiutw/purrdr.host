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
- 上限 1 秒;herdr 不認得或逾時後 10 秒內不再查。沒有 `sessions` 資料夾就不查行程;紀錄與 herdr 相同時不跑 `ps`。
- Windows 不更正,維持 herdr 的值。

## 後果

- 協定沒有變更。`/branch` 本身 herdr 不發事件;app 在下一次 Agent 狀態事件(例如送出下一則訊息)或下一次讀 `agents.list` 時換到新 session。
  在那之前送出帶舊 `expected_session` 的寫入會回 `pane_changed`。
- Claude Code 改掉紀錄格式時退回原行為(聊天停在舊 session),不會認錯。
- Linux 的 `procStart` 格式沒有實測過。
