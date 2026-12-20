# 版號只增不減,舊線修正一律往上發

狀態:採用(使用者 2026-12-20 決定,purrdr.host#368)。更新 ADR-0001 的 `release/*` 舊版修正規則。

## 決定

- 正式版與 beta 共用一條遞增序列:新發行的版號不得低於已發布的最大版號(正式版與 beta 基底一起比)。
- 任何分支(`master`、`release/*`、手動觸發)一律適用。ADR-0001 原本允許 `release/*` 在新版之後才發舊線修正版(例如 0.28.0 已發,再發 0.27.1,且不標 Latest);**這條取消**。修舊線的問題改發 0.28.1。
- 守門:`scripts/host-service-beta.sh guard`,與產生 beta 版號的 `next` 共用同一段比較;Release workflow 在建置前與建立 Release 前各守一次;取不到已發行清單(空清單)一律失敗。

## 理由

- 版號往回跳會讓 TestFlight、`update --channel` 與使用者對「最新」的認知不一致(起因:purrdr.ios#1429)。
- 各 repo 一致比各線各自維護更容易推理;ADR-0001 的 Latest 判斷仍保留,但不會再遇到「舊線版本比最新低」的情形。

## 影響

- `release/*` 分支仍可用來發修正,但版號要高於全域最大版號。
- master 一旦有 beta(基底為下一個次版號),master 不能再發舊次版的版號。
