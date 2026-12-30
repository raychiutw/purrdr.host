# Claude Code 2.1.358 的 Task 工具

`tasks.jsonl` 是在隔離的家目錄與假的模型伺服器下錄的對話紀錄:列三項、改狀態、改名、刪掉第 3 項、改一項不存在的、`TaskList`、`TaskGet`,再以 `--resume` 接著列第 4 項。只留使用者與 Agent 的行(前後關係照原本的接起來),拿掉與待辦無關的欄位,工作目錄換成 `/work`。

同一次確認的預設工具:`claude-sonnet-4-6` 與 `claude-haiku-4-5` 有 `TaskCreate`、`TaskGet`、`TaskList`、`TaskUpdate`;`claude-opus-5-6` 沒有任何列待辦的工具,`CLAUDE_CODE_ENABLE_TODO_TOOLS=1` 才有。再加 `CLAUDE_CODE_ENABLE_TASKS=0` 時改用 `TodoWrite`。
