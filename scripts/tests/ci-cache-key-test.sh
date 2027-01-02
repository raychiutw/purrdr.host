#!/bin/sh
# scripts/ci-cache-key.sh 的測試:相依、建置設定或編譯器變了才換 key;只升主機服務自己的版號不換。
# 用法(repo 根目錄):scripts/tests/ci-cache-key-test.sh
set -u

root="$(pwd)"
failures=0
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

setup() {
  rm -rf "$work/repo"
  mkdir -p "$work/repo"
  (cd "$root" && git ls-files -z 'host-service/*Cargo.toml' host-service/Cargo.lock host-service/rust-toolchain.toml | xargs -0 tar -cf -) | tar -xf - -C "$work/repo"
  flags="-D warnings"
}
key() { (cd "$work/repo" && RUSTFLAGS="$flags" sh "$root/scripts/ci-cache-key.sh"); }
# edit <檔案> <sed 指令>:一定要真的改到。
edit() {
  sed "$2" "$work/repo/$1" > "$work/edited"
  cmp -s "$work/edited" "$work/repo/$1" && { echo "FAIL: 測試沒有改到 $1:$2"; failures=$((failures + 1)); }
  cp "$work/edited" "$work/repo/$1"
}
expect() { # <說明> <same|different>
  actual="$(key)"
  if [ "$actual" = "$original" ]; then got=same; else got=different; fi
  [ -n "$actual" ] && [ "$got" = "$2" ] || { echo "FAIL: $1:預期 $2,實際 $got [$actual]"; failures=$((failures + 1)); }
}

setup
original="$(key)"
printf '%s' "$original" | grep -Eqx '[0-9a-f]{64}' || { echo "FAIL: key 應為 sha256:[$original]"; failures=$((failures + 1)); }
version="$(sed -n 's/^version = "\(.*\)"/\1/p' host-service/service/Cargo.toml | head -1)"

expect "沒有改" same
edit host-service/service/Cargo.toml "s/^version = \"$version\"/version = \"99.0.0\"/"
edit host-service/Cargo.lock "/^name = \"purrdr-host-service\"/,/^\$/s/^version = .*/version = \"99.0.0\"/"
expect "只升主機服務的版號" same
setup; edit host-service/Cargo.lock '/^name = "serde"$/,/^$/s/^version = .*/version = "9.9.9"/'; expect "相依換版本" different
setup; edit host-service/Cargo.toml 's/^debug = 0/debug = 1/'; expect "建置設定" different
setup; edit host-service/service/Cargo.toml 's/"index", "excludes", "sha1"/"index", "sha1"/'; expect "相依的 features" different
setup; edit host-service/rust-toolchain.toml 's/^channel = .*/channel = "9.9.9"/'; expect "編譯器換版" different
setup; flags=""; expect "RUSTFLAGS" different
setup; rm "$work/repo/host-service/rust-toolchain.toml"
key > /dev/null 2>&1 && { echo "FAIL: 沒有 rust-toolchain.toml 要失敗"; failures=$((failures + 1)); }
setup; rm "$work/repo/host-service/Cargo.lock"
key > /dev/null 2>&1 && { echo "FAIL: 沒有 Cargo.lock 要失敗"; failures=$((failures + 1)); }

if [ "$failures" -ne 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
