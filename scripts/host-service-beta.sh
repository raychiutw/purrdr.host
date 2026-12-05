#!/bin/sh
# 主機服務 beta 發行的純邏輯(raychiutw/purrdr.host#189,docs/adr/0001-update-channels.md)。
#
#   next <Cargo 版號>   算出下一個 beta 版號 `<下一個正式版>-beta.N`。已存在的 tag 名稱(一行一個)從 stdin 讀。
#   prune <保留數>      從 stdin 的 tag 清單挑出要刪的舊 beta(保留版號最新的 <保留數> 個)。
#   highest             印出 stdin 的 tag 清單裡「已發行的最高正式版」的版號(沒有就印空行);給 Release 判斷要不要標 Latest。
#
# 「下一個正式版」:取「已發行的最高正式版」與 Cargo 版號的較大者,升**次版號**、修訂歸零
# (正式版 0.22.0 時 beta 為 0.23.0-beta.N,與 ADR 的例子一致)。
# tag 格式 `host-service-v<版本>`;只認嚴格的 `主.次.修` 正式版與 `主.次.修-beta.N`,其他一律忽略。
# prune 只會印出符合 beta 格式的 tag,正式版與任何其他 tag 都不可能出現在輸出裡。
set -eu

prefix="host-service-v"
semver='[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*'

# 從 stdin 取出正式版版號(不含 prefix)。
stable_versions() {
  sed -n "s/^${prefix}\(${semver}\)\$/\1/p"
}

# 從 stdin 取出 beta tag,依版本由舊到新排序(base 數字比較,再比 N)。
sorted_betas() {
  sed -n "s/^\(${prefix}\(${semver}\)-beta\.\([0-9][0-9]*\)\)\$/\2.\3 \1/p" |
    sort -t. -k1,1n -k2,2n -k3,3n -k4,4n |
    sed 's/^[^ ]* //'
}

command="${1:-}"
case "$command" in
  next)
    cargo="${2:?用法:next <Cargo 版號>}"
    if ! printf '%s\n' "$cargo" | grep -qx "$semver"; then
      echo "Cargo 版號不是正式版的 主.次.修:$cargo" >&2
      exit 1
    fi
    tags="$(cat)"
    latest="$( (printf '%s\n' "$cargo"; printf '%s\n' "$tags" | stable_versions) |
      sort -t. -k1,1n -k2,2n -k3,3n | tail -1)"
    major="${latest%%.*}"
    rest="${latest#*.}"
    minor="${rest%%.*}"
    base="$major.$((minor + 1)).0"
    last="$(printf '%s\n' "$tags" |
      sed -n "s/^${prefix}$(printf '%s' "$base" | sed 's/\./\\./g')-beta\.\([0-9][0-9]*\)\$/\1/p" |
      sort -n | tail -1)"
    echo "$base-beta.$(( ${last:-0} + 1 ))"
    ;;
  highest)
    stable_versions | sort -t. -k1,1n -k2,2n -k3,3n | tail -1
    ;;
  prune)
    keep="${2:?用法:prune <保留數>}"
    case "$keep" in
      '' | *[!0-9]*)
        echo "保留數要是非負整數:$keep" >&2
        exit 1
        ;;
    esac
    sorted="$(sorted_betas)"
    total="$(printf '%s' "$sorted" | grep -c . || true)"
    if [ "$total" -gt "$keep" ]; then
      printf '%s\n' "$sorted" | head -n "$((total - keep))"
    fi
    ;;
  *)
    echo "用法:$0 next <Cargo 版號> | prune <保留數> | highest" >&2
    exit 2
    ;;
esac
