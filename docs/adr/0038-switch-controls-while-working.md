# ADR-0038:Claude Code 工作中也能切換模型、推理強度與 Ultracode

日期:2026-12-22
狀態:已決定(raychiutw/purrdr.host#428;實測於 Claude Code 2.1.355 + herdr 0.9.5,macOS)。

## 背景

`agent.controls.switch` 原本在工作中回 busy(假設 `/model`、`/effort` 會排進佇列)。實測三種指令工作中都立刻生效、不中斷目前這一輪。

## 決策

- Claude Code 的 model、effort、ultracode 工作中可切,能力旗標 `agent_controls_switch_working`;等回覆(blocked)照舊拒絕,Antigravity 的權限模式照舊只能閒置時切。
- **工作中 Esc 會中斷 Agent**,所以只在認得出自己的面板(`/model`、`/effort`、「Switch model?」)時才按,關到面板消失為止;面板晚出現也要關。認不出的畫面一律不按。
- **按 Enter 前確認輸入框只有自己打的指令**。有草稿時收回自己打的字,回 `input_not_empty`;找不到輸入框就什麼鍵都不再送。
- 仍然只用 `s`(只限這個 session),不按 Enter 存成預設。
- 預設版面(沒有 `tui: fullscreen`)的面板頂端是 `─`,和對話框同一種線,只認緊接著已知標題的;工作中的結果寫在輸入框附近的通知(自成一行,或靠右接在頁尾後面),不是 `⎿` 行。

## 後果

- 預設版面的閒置切換先前認不出面板(2.1.355),這次一併修好。
- 面板標題或通知版面改版時回 `not_applied` 並記診斷;工作中認不出的面板會留在畫面上,要到終端機關。
