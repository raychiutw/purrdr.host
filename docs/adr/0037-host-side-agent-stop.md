# ADR-0037:停止由主機判斷,背景子代理經 ctrl+x ctrl+k 停掉

日期:2026-12-22
狀態:已決定(raychiutw/purrdr.host#429;實測於 Claude Code 2.1.355 + herdr 0.9.5,macOS)。

## 背景

app 的「停止」是直接送 Esc。Claude Code 主回合結束、只剩背景子代理時,herdr 仍回報 working,Esc 停不到任何東西。要分辨「主回合在跑」與「只剩背景子代理」得讀畫面,而 app 不讀畫面(purrdr.ios#1401)。

## 決策

- **新訊息 `agent.stop`(寫入類、帶 `expected_session`),能力旗標 `agent_stop`。** target 分 `turn` 與 `background`,結果是結構化代碼;app 不讀畫面。舊版 app 直接送 Esc 的路徑不變。
- **停主回合不順手停背景子代理。** 只剩背景子代理時回 `background_only` 與個數、一個鍵都不送,由 app 詢問使用者後再送 `background`。
- **判不出來就不送。** 找不到輸入框(對話框、全畫面面板),或 herdr 說 working 但畫面上沒有任何解釋,回 `unreadable`;app 可退回自己送 Esc。Agent 在等回覆時一律不送。
- **主回合的 Esc 只送一次**(閒置時連按兩次會打開回到先前訊息的選單);**`ctrl+x ctrl+k` 看到確認提示才送第二次**(提示約 3 秒失效)。
- **轉圈行只認狀態列的位置**:輸入框上方由下往上第一個頂格的行(略過空行、縮排行、排隊中的 `❯` 訊息)。
  歷史訊息裡以「·」開頭且含「…」的行不算主回合在跑。
- **只有 Claude Code。** Codex、Antigravity 回 `unsupported`,app 維持原本行為。

## 實測依據

- 主回合在跑:頁尾有 `esc to interrupt`,輸入框上方有 `…` 的 spinner 行;只剩背景子代理時是 `✻ Waiting for 1 background agent to finish`、頁尾 `↓ to manage`,沒有 `esc to interrupt`。
- 主回合與背景子代理都在跑時,Esc 只中斷主回合,背景子代理繼續。
- 第一次 `ctrl+x ctrl+k` 顯示 `ctrl+x ctrl+k again to stop background agents`;第二次停掉,列變成 `◯ … stopped · 48s · …`,之後 Claude 自己開一個很短的新回合回報。
- **背景指令(run_in_background 的 shell)停不掉**:沒有確認提示(只顯示 `No background agents running`),`sleep` 行程仍在。結果以 `background_shells` 如實回報,app 不得顯示「全部已停止」。

## 後果

- 判讀依賴 Claude Code 的畫面字樣,改版可能變成 `unreadable` 或 `not_stopped`(都不會誤送第二個鍵),並記一筆判讀診斷。
- 停掉的子代理列在 `pane.screen_state` 的 `agents_pane` 回 `failed`(先前整個窗格是 `unknown`)。
