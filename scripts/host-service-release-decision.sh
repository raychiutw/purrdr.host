#!/bin/sh
# 判斷主機服務 Release workflow 要不要發行，輸出 GITHUB_OUTPUT 格式的 release=、dry_run=、channel=、latest=。
# 用法:EVENT=<事件> REF_NAME=<分支> DRY_RUN=<true|false> HIGHEST_STABLE=<已發行的最高正式版,沒有就空> scripts/host-service-release-decision.sh <目前版本> <合併前版本>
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

# channel:stable(升版號的正式版)、beta(master 上版本號沒變、但改到主機服務)、none(不發行)。
# latest:正式版而且版本**高於已發行的所有正式版**才標 Latest,不分 master 或 release/*(修正版若是目前最新的正式版也要標 Latest;
# 舊版本線在新版之後才發的修正版不標,免得 releases/latest 指回舊版);beta 一律不標(raychiutw/purrdr.host#189)。
channel=stable
if [ "$EVENT" = "workflow_dispatch" ]; then
  echo "手動觸發($REF_NAME):發行 $current" >&2
  release=true
elif [ "$current" != "$previous" ]; then
  echo "主機服務版本號 $previous → $current($REF_NAME),發行" >&2
  release=true
elif [ "$REF_NAME" = master ]; then
  echo "主機服務版本號沒變($current),但 master 改到主機服務:發 beta" >&2
  release=true
  channel=beta
else
  echo "主機服務版本號沒變($current,$REF_NAME),不發行" >&2
  release=false
  channel=none
fi
latest=false
if [ "$channel" = stable ] && [ "$dry_run" = false ]; then
  highest="${HIGHEST_STABLE:-}"
  if [ -z "$highest" ]; then
    latest=true
  else
    # 數字比較(0.10.0 > 0.9.5);只有嚴格高於已發行的最高正式版才標。
    top="$(printf '%s\n%s\n' "$highest" "$current" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)"
    [ "$top" = "$current" ] && [ "$current" != "$highest" ] && latest=true
  fi
fi
[ "$dry_run" = false ] || echo "試跑：只跑到上傳前一步" >&2

printf 'release=%s\ndry_run=%s\nchannel=%s\nlatest=%s\n' "$release" "$dry_run" "$channel" "$latest"
