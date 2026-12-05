# ADR-0023:用量先用 API、沒有才用 status line;context 從對話紀錄算

日期:2026-12-01
狀態:已決定，尚未實作。

## 背景

Claude 的方案用量與 context 靠包裝使用者的 status line:要改使用者的設定，而且 Claude 沒在跑就是舊值。Antigravity 的用量只有 SSH 有;purrdr.ios#ADR-0018 決定刪除 SSH 路徑後會消失。T3 Code 用 Agent 自己的查詢介面取得額度，context 由每次回覆的 token 數算出，不用 status line。

## 決策

- 方案用量的來源順序:這種 Agent 有 API 就用 API;沒有才用 status line;都沒有就不顯示。是看「這種 Agent 有沒有」，某次查詢失敗時顯示上次的值與時間，不改用別的來源。

  | Agent | 方案用量 | context 已用 | context 上限 |
  |---|---|---|---|
  | Claude Code | CLI 的 `get_usage` | 對話紀錄 | 模型目錄 |
  | Codex | `account/rateLimits/read` | 對話紀錄 | 對話紀錄回報的值 |
  | Antigravity | status line 的 `quota` | 對話紀錄 | 模型目錄 |

- 拿掉 Claude 的 status line 包裝，已安裝的在更新時還原;使用者自己改過的不動。
- Antigravity 的包裝由主機服務執行檔擔任，接手舊包裝、不疊兩層。只保存用得到的欄位;email 只傳到使用者的裝置用來認帳號，不送後台、不進診斷記錄。
- context 的 token 數口徑與 T3 Code 相同。模型目錄隨主機服務更新;查不到上限時只顯示 token 數，不猜百分比。
- 不定時查。打開用量畫面、進聊天、Agent 做完一輪時查，同一來源 5 分鐘最多一次、同時只查一個;手動重新整理一律查。重置時間已過的舊值不顯示成現在。
- 用量通知(80%、95%)在查到時順帶發出，不為通知另外查;加入 Antigravity，每個週期與門檻只發一次，去重要分模型群組。
- 同一個帳號在多台主機合併成一份，以「Agent、email、工作區」認定，認不出來就不合併，取較新的值;不同帳號各自列出，不加總。
- 不做 token 與費用統計。

## 考慮過但不採用

- **Claude 保留 status line 當備援**:兩個來源都要維護，也仍要改使用者的設定。
- **Antigravity 內部的額度 API**:沒有公開文件，要動用使用者的 Google 憑證。
- **Antigravity 照 T3 Code 不顯示額度**:會拿掉現有功能。
- **合計多個帳號的剩餘**:不同方案的百分比相加沒有意義。

## Consequences

- `get_usage` 是標明實驗性的介面，失效時只剩上次的值;解析要容錯。
- 查詢會短暫啟動 Claude 或 Codex 的程序，但不開對話、不送訊息，也不執行使用者的 hook(2026-12-01 在 Claude Code 2.1.333 實測:關閉設定來源後 hook 為 0)。
- 實測的數字會往回跳(29% 變 26%),不能假設只增不減。太頻繁會不會被限速沒有測。
- Claude 的模型與 effort 改讀對話紀錄與畫面，第一則回覆前可能沒有值。
- 用量通知要等一輪做完，比原本每 30 秒讀檔慢。
- Antigravity 沒在跑就不會更新。
