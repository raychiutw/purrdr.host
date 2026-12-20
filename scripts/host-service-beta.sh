#!/bin/sh
# 主機服務 beta 發行的純邏輯(raychiutw/purrdr.host#189,docs/adr/0001-update-channels.md)。
#
#   next <Cargo 版號> [run_number [run_attempt]]
#                       算出下一個 beta 版號 `<下一個正式版>-beta.N`。已存在的 tag 名稱(一行一個)從 stdin 讀。
#                       給 run_number(github.run_number)時 N = max(run_number, 同基底已公開最大序號 + 1):
#                       每個 run 的 run_number 唯一,同時合併也不撞號(#273);後者只在 run_number 偏小時起作用。
#                       run_attempt(github.run_attempt,缺省 1)>1 是整個 run 重跑:
#                       不套「最大序號 + 1」的上調、直接用 run_number,讓 superseded 判定舊的已被取代而跳過(#277)。
#                       不給時 N = 同基底已公開最大序號 + 1(舊行為)。序號只代表順序,可能跳號。
#   superseded <版號>   <版號> 是 beta 時,stdin 的 tag 清單裡同基底已有「更高序號」的 beta 就印 true(發行端據此跳過較舊的),否則印 false。
#   prune <保留數>      從 stdin 的 tag 清單挑出要刪的舊 beta(保留版號最新的 <保留數> 個)。
#   floor               印出「已發布的最大版號基底」:stdin 的 tag 清單裡所有正式版與 beta 基底(`X.Y.Z-beta.N` 取 X.Y.Z)的最大者(沒有就印空行)。
#                       正式版 X.Y.Z 高於 X.Y.Z-beta.N,所以新版號只要 >= 它就不會比任何已發布的版本小;`next` 與 `guard` 共用這一個算法。
#   guard <版號> [分支] [--first-release]  版號只增不減的守門(purrdr.host#368):stdin 是已發行 tag 清單,版號倒退就印原因並 exit 1。
#                       正式版:master(或手動觸發)要求 >= floor;`release/*` 維護分支的修正版只要求不低於同一條 主.次 線上已發布的最大版號
#                       (舊線的修正版低於新線是設計如此,見 ADR-0001,Latest 另由 host-service-latest.sh 判斷)。
#                       beta:基底必須高於已發行的最高正式版(否則 `X.Y.Z-beta.N` 會低於已發行的 X.Y.Z),也不得低於已有的 beta 基底。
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

# 版本比較(數字,不是字串):ver_ge A B 在 A >= B 時成功。
ver_ge() {
  [ "$(printf '%s\n%s\n' "$1" "$2" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)" = "$1" ]
}

# 從 stdin 取出 beta 的基底(X.Y.Z)。
beta_bases() {
  sed -n "s/^${prefix}\(${semver}\)-beta\.[0-9][0-9]*\$/\1/p"
}

# stdin 的 tag 清單 → 已發布的最大版號基底(正式版與 beta 基底一起比)。
highest_base() {
  tags="$(cat)"
  (printf '%s\n' "$tags" | stable_versions; printf '%s\n' "$tags" | beta_bases) |
    sort -t. -k1,1n -k2,2n -k3,3n | tail -1
}

command="${1:-}"
case "$command" in
  next)
    cargo="${2:?用法:next <Cargo 版號> [run_number [run_attempt]]}"
    run_number="${3:-}"
    run_attempt="${4:-1}"
    case "$run_attempt" in
      0* | *[!0-9]*)
        echo "run_attempt 要是正整數:$run_attempt" >&2
        exit 1
        ;;
    esac
    case "$run_number" in
      '') ;;
      0* | *[!0-9]*)
        echo "run_number 要是正整數:$run_number" >&2
        exit 1
        ;;
    esac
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
    # 已有更高的 beta 基底(例如對應的正式版被撤回)就沿用它,beta 版號不往回跳(#368)。
    existing="$(printf '%s\n' "$tags" | highest_base)"
    if [ -n "$existing" ] && ! ver_ge "$base" "$existing"; then base="$existing"; fi
    last="$(printf '%s\n' "$tags" |
      sed -n "s/^${prefix}$(printf '%s' "$base" | sed 's/\./\\./g')-beta\.\([0-9][0-9]*\)\$/\1/p" |
      sort -n | tail -1)"
    n=$(( ${last:-0} + 1 ))
    if [ -n "$run_number" ] && { [ "$run_number" -gt "$n" ] || [ "$run_attempt" -gt 1 ]; }; then
      n="$run_number"
    fi
    echo "$base-beta.$n"
    ;;
  superseded)
    version="${2:?用法:superseded <beta 版號>}"
    if ! printf '%s\n' "$version" | grep -qx "${semver}-beta\.[0-9][0-9]*"; then
      echo "不是 beta 版號:$version" >&2
      exit 1
    fi
    base="${version%-beta.*}"
    mine="${version##*-beta.}"
    top="$(sed -n "s/^${prefix}$(printf '%s' "$base" | sed 's/\./\\./g')-beta\.\([0-9][0-9]*\)\$/\1/p" |
      sort -n | tail -1)"
    if [ -n "$top" ] && [ "$top" -gt "$mine" ]; then echo true; else echo false; fi
    ;;
  floor)
    highest_base
    ;;
  guard)
    version="${2:?用法:guard <版號> [分支]}"
    branch="${3:-master}"
    first_release="${4:-}"
    tags="$(cat)"
    # fail closed(#368):清單是空的多半是取清單失敗,不能當成放行;真的是第一次發行要明確帶 --first-release。
    if [ -z "$(printf '%s' "$tags" | tr -d '[:space:]')" ] && [ "$first_release" != "--first-release" ]; then
      echo "已發行的 tag 清單是空的:無法確認版號沒有倒退(取清單失敗?);第一次發行請明確加 --first-release" >&2
      exit 1
    fi
    if printf '%s\n' "$version" | grep -qx "${semver}-beta\.[0-9][0-9]*"; then
      base="${version%-beta.*}"
      stable="$(printf '%s\n' "$tags" | stable_versions | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)"
      if [ -n "$stable" ] && ! { ver_ge "$base" "$stable" && [ "$base" != "$stable" ]; }; then
        echo "版號倒退:beta $version 的基底 $base 不高於已發行的正式版 $stable(會比它小)" >&2
        exit 1
      fi
      top="$(printf '%s\n' "$tags" | beta_bases | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)"
      if [ -n "$top" ] && ! ver_ge "$base" "$top"; then
        echo "版號倒退:beta $version 的基底 $base 低於已發行的 beta 基底 $top" >&2
        exit 1
      fi
    elif printf '%s\n' "$version" | grep -qx "$semver"; then
      case "$branch" in
        release/*)
          line="${version%.*}"
          scoped="$(printf '%s\n' "$tags" | grep -E "^${prefix}$(printf '%s' "$line" | sed 's/\./\\./g')\." || true)"
          top="$(printf '%s\n' "$scoped" | highest_base)"
          ;;
        *)
          top="$(printf '%s\n' "$tags" | highest_base)"
          ;;
      esac
      if [ -n "$top" ] && ! ver_ge "$version" "$top"; then
        echo "版號倒退:$version 低於已發布的最大版號 $top($branch);版號只增不減,請先遞增 host-service/service/Cargo.toml 的 version" >&2
        exit 1
      fi
    else
      echo "不是合法的版號:$version" >&2
      exit 1
    fi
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
    echo "用法:$0 next <Cargo 版號> [run_number [run_attempt]] | superseded <版號> | prune <保留數> | highest | floor | guard <版號> [分支]" >&2
    exit 2
    ;;
esac
