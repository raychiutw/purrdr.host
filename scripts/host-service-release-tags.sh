#!/bin/sh
# 印出本 repo 已發行 Release 的 tag(一行一個),給 host-service-beta.sh 的 next／prune 從 stdin 讀。
# 不含 draft:失敗的 run 會留下 draft,它不算「已存在」,不該影響下一個版號或 prune 的保留名額
# (同名的 draft 在建立 Release 時會被清掉)。需要 GH_TOKEN。
set -eu
gh release list --limit 1000 --json tagName,isDraft |
  jq -r '.[] | select(.isDraft | not) | .tagName'
