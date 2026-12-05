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

if [ "$failures" -ne 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
