#!/bin/sh
# 正式版要不要標 Latest:版本**嚴格高於**已發行的最高正式版才標,印 true 或 false。
# 用法:scripts/host-service-latest.sh <要發行的版本> [已發行的最高正式版,沒有就省略或空]
# 判斷發行時(host-service-release-decision.sh)與公開 Release 前(workflow 重算,避免同時發行的兩個 run 都算出 true)共用。
set -eu

current="$1"
highest="${2:-}"
if [ -z "$highest" ]; then
  echo true
  exit 0
fi
# 數字比較(0.10.0 > 0.9.5)。
top="$(printf '%s\n%s\n' "$highest" "$current" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)"
if [ "$top" = "$current" ] && [ "$current" != "$highest" ]; then
  echo true
else
  echo false
fi
