# Claude Code 2.1.358 的 Task 工具

在隔離的家目錄與假的模型伺服器下錄的對話紀錄。只留使用者與 Agent 的行(前後關係照原本的接起來),拿掉與待辦無關的欄位,工作目錄換成 `/work`。

- `tasks.jsonl`(`-p`,`claude-opus-5-6` 加 `--allowedTools` 指名這些工具):列三項、改狀態、改名、刪掉第 3 項、改一項不存在的、`TaskList`、`TaskGet`,再以 `--resume` 接著列,編號從 4 開始。
- `tasks-forked.jsonl`:上一份以 `--fork-session` 接著做。前面的行原樣複製過來、沒有標記,但新的對話沒有那些待辦:改第 2 項得到 `Task not found`,新列的從 1 開始編。
- `tasks-all-done.jsonl`(互動模式,`claude-sonnet-4-6`):兩項都完成後隔 16 秒再列一項。互動模式在全部完成約 5 秒後自己清掉清單,紀錄裡沒有這件事,只看得出後來的 `TaskList` 沒有它們;編號照樣往後接。隔 4 秒再列時還在,隔 5.6 秒就不在了。`-p` 不會清。

同一次確認的預設工具:`claude-sonnet-4-6` 與 `claude-haiku-4-5` 有 `TaskCreate`、`TaskGet`、`TaskList`、`TaskUpdate`;`claude-opus-5-6` 沒有任何列待辦的工具,用 `--allowedTools` 指名或設 `CLAUDE_CODE_ENABLE_TODO_TOOLS=1` 才有。再加 `CLAUDE_CODE_ENABLE_TASKS=0` 時改用 `TodoWrite`。
