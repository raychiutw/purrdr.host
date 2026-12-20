#!/bin/sh
# 印出本 repo 已發行 Release 的 tag(一行一個),給 host-service-beta.sh 的 next／prune 從 stdin 讀。
# 不含 draft:失敗的 run 會留下 draft,它不算「已存在」,不該影響下一個版號或 prune 的保留名額
# (同名的 draft 在建立 Release 時會被清掉)。需要 GH_TOKEN。
# fail closed(#368):gh 失敗要整支失敗,不能讓 `gh | jq` 在 gh 失敗時印空清單、exit 0(版號守門會把空清單當成放行)。
# 假設:--limit 1000 足以涵蓋最近的版號——beta 只留最近 20 個(host-service-beta.sh prune),正式版數量遠小於上限;
# 若正式版累積超過約 900 個才需要改成分頁。
set -eu
out="$(gh release list --limit 1000 --json tagName,isDraft)" || { echo "gh release list 失敗,中止(不輸出空清單)" >&2; exit 1; }
printf '%s\n' "$out" | jq -r '.[] | select(.isDraft | not) | .tagName'
