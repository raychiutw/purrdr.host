# Antigravity CLI 的 `PreToolUse` hook(raychiutw/purrdr.host#207)

macOS,隔離的 `HOME`(只把 `Library/Keychains` 連回去取得登入),沒有動過真的 `~/.gemini`。格式說明取自 1.5.21 執行檔內嵌的 `hooks.json` 文件;行為實測在 1.5.25(第一次執行時 agy 自己更新了版本;**隔離 `HOME` 擋不住自動更新,它換掉的是真正的執行檔**)。

## 設定

hook 放在 `~/.gemini/config/hooks.json`(全域)。每個頂層鍵是一個具名 hook,`"enabled": false` 停用整個具名 hook;多個具名 hook 合併、依序執行。

```json
{
  "purrdr-phone-approval": {
    "PreToolUse": [
      { "matcher": "run_command", "hooks": [ { "type": "command", "command": "...", "timeout": 86400 } ] }
    ]
  }
}
```

- `matcher` 是工具名稱的 regex,`*` 或空字串是全部。
- `timeout` 單位是秒,預設 30。
- Unix 以 `sh -c` 執行,Windows 以 `cmd /c`;工作目錄是 `hooks.json` 所在資料夾。
- hook 繼承 agy 的環境變數(含 `HERDR_ENV`、`HERDR_PANE_ID`)。

## 輸入(stdin)

[`pre-tool-use.input.json`](pre-tool-use.input.json):實測的欄位(路徑已換成範例)。`transcriptPath` 在 `~/.gemini/antigravity-cli/brain/<conversationId>/.system_generated/logs/` 底下。

## 輸出(stdout)與 agy 的反應

文件列的 `decision`:`allow`、`deny`、`ask`、`force_ask`,另有 `reason`。執行檔另認得 `auto_approve`(文件沒寫)。

| hook 的行為 | agy 的反應 |
| --- | --- |
| 不輸出、輸出不是 JSON、結束碼非 0、超過 `timeout` | 當作沒意見,照自己的權限規則(需要核准時跳 TUI 提示;本來會自動執行的照常執行) |
| `{}` | **擋下**(`tool call denied by pre-tool hook: `,理由是空的) |
| `{"decision":"deny","reason":"…"}` | 擋下,理由原樣交給模型 |
| `{"decision":"allow"}` | 需要核准的指令**仍然跳 TUI 提示** |
| `{"decision":"ask"}` | 只在 `-p` 模式試過(指令照常執行) |
| `{"decision":"auto_approve"}` | 直接執行、不跳提示;但要求在沙箱外執行(`BypassSandbox`)、agy 安全審查附理由的指令仍跳提示 |

其他:

- hook 執行期間 TUI 顯示「Running command…」,**不會同時顯示核准提示**;按 Esc 中斷這一輪,hook 程序被結束。
- 所以主機服務只在有裝置收權限請求時讓 hook 等,否則立刻放手。

## 端到端

以真的 agy 1.5.25、建置出的 `antigravity-hook` 執行檔與安裝器寫出的指令,主機服務由假的 HTTP 伺服器代替:

- 回 `deny` 帶理由:agy 回報 `tool call denied by pre-tool hook: <理由>`。
- 回 `auto_approve`:`accept-edits` 模式下不跳提示、直接執行。
- 回 204:跳 agy 自己的 TUI 核准提示。
- 一直不回、按 Esc:hook 程序消失。

沒有驗證:Windows、Linux;真的等到 86400 秒;子 agent 的工具呼叫;`run_command` 以外的工具。
