#!/bin/sh
# 判斷主機服務 Release workflow 要不要發行，輸出 GITHUB_OUTPUT 格式的 release= 與 dry_run=。
# 用法:EVENT=<事件> REF_NAME=<分支> DRY_RUN=<true|false> scripts/host-service-release-decision.sh <目前版本> <合併前版本>
# 正式發行只限 master 與 release/*(維護分支發修正版);試跑(不上傳)可從任何分支。
set -eu

current="$1"
previous="$2"
dry_run="${DRY_RUN:-false}"
[ "$dry_run" = "true" ] || dry_run=false

if [ "$dry_run" = false ]; then
  case "$REF_NAME" in
    master | release/*) ;;
    *)
      echo "只能從 master 或 release/* 發行(目前是 $REF_NAME);要試跑請加 -f dry_run=true" >&2
      exit 1
      ;;
  esac
fi

if [ "$EVENT" = "workflow_dispatch" ]; then
  echo "手動觸發($REF_NAME):發行 $current" >&2
  release=true
elif [ "$current" = "$previous" ]; then
  echo "主機服務版本號沒變($current),不發行" >&2
  release=false
else
  echo "主機服務版本號 $previous → $current($REF_NAME),發行" >&2
  release=true
fi
[ "$dry_run" = false ] || echo "試跑：只跑到上傳前一步" >&2

printf 'release=%s\ndry_run=%s\n' "$release" "$dry_run"
