#!/bin/sh
# beta 版號與清理的測試:scripts/host-service-beta.sh(next／prune)與 scripts/host-service-set-version.sh。
# 用法(repo 根目錄):scripts/tests/host-service-beta-test.sh
set -u

root="$(pwd)"
beta="$root/scripts/host-service-beta.sh"
set_version="$root/scripts/host-service-set-version.sh"
failures=0

fail() {
  echo "FAIL: $1"
  failures=$((failures + 1))
}

# expect <說明> <預期> <實際>
expect() {
  [ "$2" = "$3" ] || fail "$1:預期 [$2],實際 [$3]"
}

# next <Cargo 版號> [tag...]:tag 清單從 stdin
next() {
  version="$1"; shift
  if [ "$#" -eq 0 ]; then
    sh "$beta" next "$version" </dev/null 2>/dev/null || echo "exit $?"
  else
    printf '%s\n' "$@" | sh "$beta" next "$version" 2>/dev/null || echo "exit $?"
  fi
}

expect "第一個 beta" "0.23.0-beta.1" "$(next 0.22.0 host-service-v0.21.0 host-service-v0.22.0)"
expect "同一個 base 的 beta 遞增" "0.23.0-beta.3" "$(next 0.22.0 host-service-v0.22.0 host-service-v0.23.0-beta.1 host-service-v0.23.0-beta.2)"
expect "N 比較用數字而非字串(10 > 9)" "0.23.0-beta.11" "$(next 0.22.0 host-service-v0.22.0 host-service-v0.23.0-beta.9 host-service-v0.23.0-beta.10)"
expect "舊 base 的 beta 不影響新 base" "0.23.0-beta.1" "$(next 0.22.0 host-service-v0.22.0 host-service-v0.22.0-beta.7)"
expect "正式版追上 beta 的 base 之後換下一個 base" "0.24.0-beta.1" "$(next 0.23.0 host-service-v0.23.0 host-service-v0.23.0-beta.4)"
expect "版本比較用數字(0.10 > 0.9)" "0.11.0-beta.1" "$(next 0.9.0 host-service-v0.9.0 host-service-v0.10.0)"
expect "清單沒有正式版時以 Cargo 版號為準" "0.23.0-beta.1" "$(next 0.22.0)"
expect "非主機服務的 tag 忽略" "0.23.0-beta.1" "$(next 0.22.0 host-service-v0.22.0 v9.9.9 other-v1.0.0)"
expect "Cargo 版號本身已是 prerelease 要擋" "exit 1" "$(next 0.22.0-beta.1 host-service-v0.21.0)"

# next <Cargo 版號> <run_number> [tag...]:beta 序號取 run_number(raychiutw/purrdr.host#273)
next_run() {
  version="$1"; run="$2"; shift 2
  if [ "$#" -eq 0 ]; then
    sh "$beta" next "$version" "$run" </dev/null 2>/dev/null || echo "exit $?"
  else
    printf '%s\n' "$@" | sh "$beta" next "$version" "$run" 2>/dev/null || echo "exit $?"
  fi
}
# 同時合併:兩個 run 在對方公開前各自算版號,run_number 不同就不會撞號。
a="$(next_run 0.23.0 65 host-service-v0.23.0 host-service-v0.24.0-beta.13)"
b="$(next_run 0.23.0 66 host-service-v0.23.0 host-service-v0.24.0-beta.13)"
expect "run_number 大於現有序號:取 run_number" "0.24.0-beta.65" "$a"
expect "同基底另一個 run 取自己的 run_number" "0.24.0-beta.66" "$b"
[ "$a" != "$b" ] || fail "同基底兩個 run 版號不可相同:$a"
expect "沒有任何 beta 時取 run_number" "0.24.0-beta.7" "$(next_run 0.23.0 7 host-service-v0.23.0)"
expect "run_number 小於現有最大序號:退回最大加一" "0.24.0-beta.101" "$(next_run 0.23.0 5 host-service-v0.23.0 host-service-v0.24.0-beta.100 host-service-v0.24.0-beta.40)"
expect "run_number 等於現有最大序號:退回最大加一" "0.24.0-beta.51" "$(next_run 0.23.0 50 host-service-v0.23.0 host-service-v0.24.0-beta.50)"
expect "舊 base 的 beta 不影響保險" "0.24.0-beta.3" "$(next_run 0.23.0 3 host-service-v0.23.0 host-service-v0.23.0-beta.99)"
expect "正式版追上後 base 升次版號,序號仍取 run_number" "0.25.0-beta.70" "$(next_run 0.24.0 70 host-service-v0.24.0 host-service-v0.24.0-beta.66)"
expect "跳號可接受(14 -> 66)" "0.24.0-beta.66" "$(next_run 0.23.0 66 host-service-v0.23.0 host-service-v0.24.0-beta.14)"
expect "較高的正式版 tag 讓 base 再升一級" "0.25.0-beta.9" "$(next_run 0.23.0 9 host-service-v0.23.0 host-service-v0.24.0)"
expect "run_number 不是正整數要擋" "exit 1" "$(next_run 0.23.0 abc host-service-v0.23.0)"
expect "run_number 為 0 要擋" "exit 1" "$(next_run 0.23.0 0 host-service-v0.23.0)"

# superseded <版號> [tag...]:同基底已有更高序號的 beta 公開了嗎(印 true／false)
superseded() {
  version="$1"; shift
  if [ "$#" -eq 0 ]; then
    sh "$beta" superseded "$version" </dev/null 2>/dev/null || echo "exit $?"
  else
    printf '%s\n' "$@" | sh "$beta" superseded "$version" 2>/dev/null || echo "exit $?"
  fi
}
expect "有更高序號的 beta:跳過" "true" "$(superseded 0.24.0-beta.65 host-service-v0.24.0-beta.66)"
expect "只有更低序號:不跳過" "false" "$(superseded 0.24.0-beta.66 host-service-v0.24.0-beta.65)"
expect "序號相同:不算 superseded(由已存在檢查處理)" "false" "$(superseded 0.24.0-beta.66 host-service-v0.24.0-beta.66)"
expect "序號用數字比較(100 > 99)" "true" "$(superseded 0.24.0-beta.99 host-service-v0.24.0-beta.100)"
expect "別的 base 的高序號不算" "false" "$(superseded 0.24.0-beta.5 host-service-v0.23.0-beta.99 host-service-v0.25.0-beta.99)"
expect "正式版 tag 忽略" "false" "$(superseded 0.24.0-beta.5 host-service-v0.24.0 host-service-v0.23.0)"
expect "沒有任何 tag:不跳過" "false" "$(superseded 0.24.0-beta.5)"
expect "非 beta 版號要擋" "exit 1" "$(superseded 0.24.0 host-service-v0.24.0-beta.1)"
expect "亂寫版號要擋" "exit 1" "$(superseded nonsense)"

# next <Cargo 版號> <run_number> <run_attempt> [tag...]:重跑(attempt>1)不上調序號(#277)
next_attempt() {
  version="$1"; run="$2"; attempt="$3"; shift 3
  if [ "$#" -eq 0 ]; then
    sh "$beta" next "$version" "$run" "$attempt" </dev/null 2>/dev/null || echo "exit $?"
  else
    printf '%s\n' "$@" | sh "$beta" next "$version" "$run" "$attempt" 2>/dev/null || echo "exit $?"
  fi
}

tags277="host-service-v0.23.0 host-service-v0.24.0-beta.66"
# shellcheck disable=SC2086
expect "重跑且已有更高序號:版號等於 run_number" "0.24.0-beta.65" "$(next_attempt 0.23.0 65 2 $tags277)"
# shellcheck disable=SC2086
expect "重跑的舊版號會被 superseded 判為跳過" "true" "$(superseded 0.24.0-beta.65 $tags277)"
# shellcheck disable=SC2086
expect "首次執行(attempt=1)維持上調" "0.24.0-beta.67" "$(next_attempt 0.23.0 65 1 $tags277)"
# shellcheck disable=SC2086
expect "attempt 缺省維持上調" "0.24.0-beta.67" "$(next_run 0.23.0 65 $tags277)"
expect "attempt 不是正整數要擋" "exit 1" "$(next_attempt 0.23.0 65 x host-service-v0.23.0)"

# highest [tag...]:已發行的最高正式版(tag 清單從 stdin;beta 與其他 tag 不算)
highest() { printf '%s\n' "$@" | sh scripts/host-service-beta.sh highest; }
expect "最高正式版" "0.22.0" "$(highest host-service-v0.21.0 host-service-v0.22.0)"
expect "最高正式版用數字比較(0.10.0 > 0.9.5)" "0.10.0" "$(highest host-service-v0.9.5 host-service-v0.10.0)"
expect "beta 不算正式版" "0.22.0" "$(highest host-service-v0.22.0 host-service-v0.23.0-beta.4)"
expect "非主機服務的 tag 忽略" "0.22.0" "$(highest host-service-v0.22.0 v9.9.9 other-v1.0.0)"
expect "沒有正式版時是空的" "" "$(highest host-service-v0.23.0-beta.1 v1.0.0)"

# prune <保留數> [tag...]:印出要刪的
prune() {
  keep="$1"; shift
  printf '%s\n' "$@" | sh "$beta" prune "$keep" 2>/dev/null || echo "exit $?"
}

expect "超過保留數只刪最舊的" "host-service-v0.22.0-beta.1" "$(prune 2 host-service-v0.22.0-beta.1 host-service-v0.22.0-beta.2 host-service-v0.22.0-beta.3)"
expect "未超過保留數不刪" "" "$(prune 3 host-service-v0.22.0-beta.1 host-service-v0.22.0-beta.2 host-service-v0.22.0-beta.3)"
expect "新舊依版號數字排序(beta.10 比 beta.9 新)" "host-service-v0.22.0-beta.2" "$(prune 2 host-service-v0.22.0-beta.2 host-service-v0.22.0-beta.9 host-service-v0.22.0-beta.10)"
expect "跨 base 以 base 優先" "host-service-v0.22.0-beta.9" "$(prune 2 host-service-v0.23.0-beta.1 host-service-v0.22.0-beta.9 host-service-v0.23.0-beta.2)"
expect "正式版與其他 tag 絕不列入刪除(即使保留數是 0)" "host-service-v0.22.0-beta.1" "$(prune 0 host-service-v0.21.0 host-service-v0.22.0 host-service-v0.22.0-beta.1 v1.0.0-beta.1 host-service-v0.22.0-rc.1 host-service-v0.22.0-beta.1x)"
expect "保留數不是數字要擋" "exit 1" "$(prune abc host-service-v0.22.0-beta.1)"

# set-version:改 Cargo.toml 與 Cargo.lock 的主機服務版號,別的套件不動
work="$(mktemp -d "${PURRDR_TEST_TMPDIR:-${TMPDIR:-/tmp}}/beta-test.XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/host-service/service"
cat > "$work/host-service/service/Cargo.toml" <<'TOML'
[package]
name = "purrdr-host-service"
version = "0.22.0"
edition.workspace = true

[dependencies]
serde = { version = "1.0.0" }
TOML
cat > "$work/host-service/Cargo.lock" <<'LOCK'
[[package]]
name = "other-crate"
version = "0.22.0"

[[package]]
name = "purrdr-host-service"
version = "0.22.0"
dependencies = [
 "other-crate",
]

[[package]]
name = "zzz"
version = "0.22.0"
LOCK
(cd "$work" && sh "$set_version" 0.23.0-beta.4) >/dev/null 2>&1 || fail "set-version 執行失敗"
expect "Cargo.toml 的 package version 已改" 'version = "0.23.0-beta.4"' "$(grep -m1 '^version' "$work/host-service/service/Cargo.toml")"
expect "Cargo.toml 的相依版本不動" 'serde = { version = "1.0.0" }' "$(grep '^serde' "$work/host-service/service/Cargo.toml")"
expect "Cargo.lock 只改主機服務那筆" "0.22.0 0.23.0-beta.4 0.22.0" "$(awk '/^version/ { gsub(/.*= "|"/, ""); printf "%s%s", sep, $0; sep = " " }' "$work/host-service/Cargo.lock")"
(cd "$work" && sh "$set_version" not-a-version) >/dev/null 2>&1 && fail "非 SemVer 版號要擋"

# release-tags:列出已發行 Release 的 tag,draft(失敗的 run 留下的)不算。以假的 gh 驗證(不連網)。
tags_script="$root/scripts/host-service-release-tags.sh"
fake="$(mktemp -d "${PURRDR_TEST_TMPDIR:-${TMPDIR:-/tmp}}/beta-fake-gh.XXXXXX")"
trap 'rm -rf "$work" "$fake"' EXIT
cat > "$fake/gh" <<'GH'
#!/bin/sh
# 假的 gh:只認 `release list --limit N --json tagName,isDraft`,印固定的 JSON。
case "$*" in
  *"release list"*"--json tagName,isDraft"*) ;;
  *) echo "假 gh 不認得:$*" >&2; exit 1 ;;
esac
cat <<'JSON'
[
 {"tagName":"host-service-v0.22.0","isDraft":false},
 {"tagName":"host-service-v0.23.0-beta.1","isDraft":false},
 {"tagName":"host-service-v0.23.0-beta.2","isDraft":true},
 {"tagName":"host-service-v0.23.0-beta.3","isDraft":true}
]
JSON
GH
chmod +x "$fake/gh"
listed="$(PATH="$fake:$PATH" sh "$tags_script" 2>/dev/null | tr '\n' ' ')"
expect "release-tags 排除 draft" "host-service-v0.22.0 host-service-v0.23.0-beta.1 " "$listed"
expect "draft 不影響下一個 beta 序號" "0.23.0-beta.2" "$(PATH="$fake:$PATH" sh "$tags_script" 2>/dev/null | sh "$beta" next 0.22.0)"
expect "draft 不佔 prune 的保留名額" "" "$(PATH="$fake:$PATH" sh "$tags_script" 2>/dev/null | sh "$beta" prune 1)"


# 版號只增不減(raychiutw/purrdr.host#368):floor／guard,且 next 與 guard 共用同一個算法。
# guard <版號> <分支> [tag...] → ok 或 reject
guard_with() {
  script="$1"; version="$2"; branch="$3"; shift 3
  if printf '%s\n' "$@" | sh "$script" guard "$version" "$branch" >/dev/null 2>&1; then echo ok; else echo reject; fi
}
guard() { guard_with "$beta" "$@"; }
S27="host-service-v0.27.0"; B28="host-service-v0.28.0-beta.5"
expect "floor 含 beta 基底" "0.28.0" "$(printf '%s\n' $S27 $B28 | sh "$beta" floor)"
expect "floor 用數字比較" "0.10.0" "$(printf '%s\n' host-service-v0.9.0 host-service-v0.10.0 | sh "$beta" floor)"
expect "floor 沒有任何 tag 是空的" "" "$(printf '' | sh "$beta" floor)"
expect "正式版低於已出的 beta 基底:master 擋" reject "$(guard 0.27.1 master $S27 $B28)"
expect "正式版等於 beta 基底:放行(0.28.0 高於 0.28.0-beta.5)" ok "$(guard 0.28.0 master $S27 $B28)"
expect "正式版高於所有已發布:放行" ok "$(guard 0.29.0 master $S27 $B28)"
expect "手動觸發(master)版號倒退擋" reject "$(guard 0.26.9 master $S27)"
expect "release/0.27 在已有 0.28.0 時發 0.27.1:擋(一律往上發)" reject "$(guard 0.27.1 release/0.27 $S27 $B28 host-service-v0.28.0)"
expect "release/0.27 改發 0.28.1:放行" ok "$(guard 0.28.1 release/0.27 $S27 $B28 host-service-v0.28.0)"
expect "release/* 低於同線已發布:擋" reject "$(guard 0.27.0 release/0.27 $S27 host-service-v0.27.2)"
expect "release/* 數字比較(0.9.1 低於 0.90.0)擋" reject "$(guard 0.9.1 release/0.9 host-service-v0.90.0 host-service-v0.9.0)"
expect "beta 基底高於已發行正式版:放行" ok "$(guard 0.28.0-beta.6 master $S27 $B28)"
expect "beta 基底等於已發行正式版:擋(會比正式版小)" reject "$(guard 0.27.0-beta.90 master $S27)"
expect "beta 基底低於已發行正式版:擋" reject "$(guard 0.26.0-beta.90 master $S27)"
expect "beta 基底低於已有的 beta 基底:擋" reject "$(guard 0.28.0-beta.9 master $S27 host-service-v0.29.0-beta.1)"
expect "不合法的版號擋" reject "$(guard 0.28 master $S27)"
expect "空清單一律擋(fail closed)" reject "$(printf '' | sh "$beta" guard 0.1.0 master >/dev/null 2>&1 && echo ok || echo reject)"
expect "明確帶 --first-release 才放行空清單" ok "$(printf '' | sh "$beta" guard 0.1.0 master --first-release >/dev/null 2>&1 && echo ok || echo reject)"
# next 與 guard 共用算法:next 產生的版號一定通過 guard,即使已有更高的 beta 基底(正式版被撤回)。
n="$(next_run 0.27.0 7 $S27 host-service-v0.29.0-beta.3)"
expect "已有更高 beta 基底時 next 沿用它,不往回跳" "0.29.0-beta.7" "$n"
expect "next 產生的版號通過 guard" ok "$(guard "$n" master $S27 host-service-v0.29.0-beta.3)"

# gh 失敗 → release-tags 整支失敗,餵給 guard 的是空清單 → reject(網路抖動不能讓守門失效)。
failgh="$(mktemp -d "${PURRDR_TEST_TMPDIR:-${TMPDIR:-/tmp}}/beta-fail-gh.XXXXXX")"
printf '#!/bin/sh\necho "network down" >&2\nexit 1\n' > "$failgh/gh"; chmod +x "$failgh/gh"
if PATH="$failgh:$PATH" sh "$tags_script" >/dev/null 2>&1; then fail "gh 失敗時 release-tags 不可 exit 0"; fi
expect "gh 失敗 → guard reject" reject "$(PATH="$failgh:$PATH" sh "$tags_script" 2>/dev/null | sh "$beta" guard 0.27.1 master >/dev/null 2>&1 && echo ok || echo reject)"
# mutation:release-tags 退回 `gh | jq`(失敗時空清單 exit 0)必須被抓到。
badtags="$work/bad-tags.sh"
printf '#!/bin/sh\nset -eu\ngh release list --limit 1000 --json tagName,isDraft | jq -r ".[] | .tagName"\n' > "$badtags"
[ "$(PATH="$failgh:$PATH" sh "$badtags" 2>/dev/null | sh "$beta" guard 0.27.1 master >/dev/null 2>&1 && echo ok || echo reject)" = reject ] || true
if PATH="$failgh:$PATH" sh "$badtags" >/dev/null 2>&1; then :; else fail "mutation 案例無鑑別力:舊寫法應該 exit 0(失敗被吞)"; fi
rm -rf "$failgh"

# mutation:守門被改壞時上面的案例一定要轉紅(沒改到東西就算失敗,不會是恆真的測試)。
mutant="$work/mutant.sh"
mutation() { # <說明> <sed 運算式> <壞掉時的結果 ok|reject> <案例:版號 分支 tag...>(正確結果必須與壞掉時不同)
  desc="$1"; expr="$2"; wrong="$3"; shift 3
  sed "$expr" "$beta" > "$mutant"
  cmp -s "$beta" "$mutant" && { fail "mutation 沒改到東西:$desc"; return; }
  [ "$(guard_with "$beta" "$@")" != "$wrong" ] || fail "mutation 案例本身無鑑別力:$desc"
  [ "$(guard_with "$mutant" "$@")" = "$wrong" ] || fail "mutation 未被抓到(守門壞了測試仍綠):$desc"
}
mutation "正式版比較整個拿掉" 's/if \[ -n "\$top" \] \&\& ! ver_ge "\$version" "\$top"; then/if false; then/' ok 0.27.1 master $S27 $B28
mutation "floor 不算 beta 基底" 's/printf .%s\\n. "\$tags" | beta_bases) |/printf "") |/' ok 0.27.1 master $S27 $B28
mutation "beta 基底與正式版同值也放行" 's/\[ "\$base" != "\$stable" \]/true/' ok 0.27.0-beta.90 master $S27
mutation "release/* 又只比同一條線" 's/top="$(printf .%s\\n. "$tags" | highest_base)"\(.*\)$/&/;s/^      top="\$(printf .%s\\n. "\$tags" | highest_base)"$/      top="$(printf "%s\\n" "$tags" | grep "host-service-v${version%.*}\\." | highest_base)"/' ok 0.27.1 release/0.27 $S27 host-service-v0.28.0
sed 's/\[ "\$first_release" != "--first-release" \]/false/' "$beta" > "$mutant"
cmp -s "$beta" "$mutant" && fail "mutation 沒改到東西:空清單守門"
[ "$(printf '' | sh "$mutant" guard 0.1.0 master >/dev/null 2>&1 && echo ok || echo reject)" = ok ] || fail "mutation 未被抓到:空清單守門拿掉後測試仍綠"
mutation "ver_ge 改成字串比較" 's/sort -t. -k1,1n -k2,2n -k3,3n | tail -1)" = "\$1" \]/sort | tail -1)" = "$1" ]/' ok 0.9.0 master host-service-v0.10.0

if [ "$failures" -ne 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
