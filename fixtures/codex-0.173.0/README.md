# Codex 0.173.0 的 `update_plan`

在隔離的家目錄與假的模型伺服器下錄的,只留 `session_meta`、工具呼叫與它的結果(`ordinal` 不連續的地方是拿掉的 `token_usage_record`、`token_count` 等行,都沒有待辦的內容),拿掉與待辦無關的欄位,工作目錄換成 `/work`。

- 預設沒有 `update_plan`,也沒有別的列待辦的工具(`gpt-5.5`、`gpt-5.6-sol`、`gpt-6.2-sol`)。以下兩份都在 `config.toml` 開了 `[tools.update_plan] enabled = true`。
- `update-plan-direct.jsonl`(`gpt-5.5`):直接呼叫,紀錄裡有整份清單。
- `update-plan-in-exec.jsonl`(`gpt-6.2-sol`):工具只能在 `exec` 的 JavaScript 裡呼叫。紀錄只有那段程式與它印出的字,沒有呼叫了哪些工具,清單可能是程式算出來的,所以不從程式碼猜。
