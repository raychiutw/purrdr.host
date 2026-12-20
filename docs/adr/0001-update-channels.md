# 主機服務分 stable 與 beta 兩個更新頻道，由主機決定

要在不影響正式使用者的情況下，讓主機服務搭配 TestFlight app 與 stage 後台試用新版。決定更新頻道是**每台主機自己的設定**(預設 stable);後台是哪一個則由 app 的環境決定(app 在 `push.install` 傳入 endpoint),主機服務照用，兩者互不綁定。

## 決定

- 版號:beta 是下一個正式版的 SemVer prerelease(目前正式版 0.21.0 時為 `0.22.0-beta.N`),**`N` 取該次發行 run 的 `github.run_number`**(raychiutw/purrdr.host#273)。舊做法「已公開 tag 的最大序號加一」在建置前就算好版號,於是一個建置時間內先後合併的兩個 PR 會算出同一個版號,後者在發行時撞號失敗;`run_number` 每個 run 唯一、建置前就知道,重跑同一個 run 沿用同一個序號,不需要把版號計算序列化。保險:`N = max(run_number, 同基底已公開最大序號 + 1)`,只在 `run_number` 偏小時起作用,新 beta 不會排在舊的下面;但整個 run 重跑(`github.run_attempt` > 1)時不套這個上調、直接用 `run_number`,否則舊 commit 會被發成更高號,`superseded` 就擋不住(raychiutw/purrdr.host#277)。序號只代表順序,**會跳號**(例如 14 → 66);清理與主機的版本比較都依數字大小,不受影響。發行時若同基底已有更高序號的 beta 公開(較新的 run 先發完),就跳過較舊的,不發也不算失敗(內容已被較新的 beta 包含,master 線性)。正式版的版號來自 `Cargo.toml`,不受影響:同版本已存在就失敗、不覆蓋。
- 發行:合併進 `master` 且改到主機服務就自動發 beta(先建 draft、檔案上傳完才公開，標 prerelease、不標 Latest),只保留最近 20 個;正式版維持「升 `Cargo.toml` 版號才發」。正式版是否標 Latest 只看版本:**高於已發行的所有正式版才標**,不分 `master` 或 `release/*`(維護分支的修正版若是目前最新的正式版也標 Latest;舊版本線在新版之後才發的修正版不標,免得 `releases/latest` 指回舊版——stable 頻道與一行安裝腳本都只看它)。
- 切回 stable **不自動降版**，等正式版追上;需要時以 `update --channel stable --allow-downgrade` 手動強制降版。
- app 可在使用者確認後切換頻道(唯讀裝置不行);主機端指令也可以。
- 壞掉的 beta:沿用起不來自動退回舊版，撤下該版、發下一個 beta 修正。

## 考慮過但不採用

- **依 app 版本自動切換頻道**:換手機或用正式版 app 連上就會悄悄改變主機。
- **beta 主機服務固定連 stage 後台**:推播目的地本來就由 app 傳入;綁在主機上，切回 stable 的等待期間會卡在 stage。
- **切回 stable 立刻降版**:設定與資料格式要能往回相容。
- **分批推送、另一套簽章**:目前規模不需要。

## Consequences

- 現有版本比較只收 `主.次.修`、只查 `releases/latest`,要改成認得 prerelease 並依頻道查詢。**舊版主機服務看不到 beta**，加入前要先更新到支援頻道的版本。
- 與 purrdr.ios#ADR-0022「切換前不升版號」:beta 發行不需要升正式版號，正式版仍照該 ADR。

## 更新(2026-12-20)

`release/*` 舊線修正版「版本低於新線也能發」的規則已由 [ADR-0002](0002-version-monotonic.md) 取代:版號只增不減,舊線修正一律往上發。Latest 判斷保留,但不會再出現舊線版本低於最新版的情形。
