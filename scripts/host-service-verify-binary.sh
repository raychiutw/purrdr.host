#!/usr/bin/env bash
# 發行前確認一個執行檔:架構與版本都對。
#
#   scripts/host-service-verify-binary.sh <執行檔> <target> <版號>
#
# 能在這台機器執行的就執行 `--version` 比對。Intel Mac 執行不了 arm64 的執行檔(#477),
# 改讀執行檔裡編進去的版號(User-Agent 的 `purrdr-host-service/<版號>`);同一次建置的 x86_64 版仍會真的執行。
# macOS 的執行檔另以 lipo 確認架構,兩個 target 不會放錯。
set -euo pipefail

binary="$1" target="$2" version="$3"

fail() { echo "執行檔不符($target):$1" >&2; exit 1; }

[ -f "$binary" ] || fail "找不到 $binary"

case "$target" in
  aarch64-apple-darwin) arch=arm64 ;;
  x86_64-apple-darwin) arch=x86_64 ;;
  *) arch="" ;;
esac
if [ -n "$arch" ]; then
  actual="$(lipo -archs "$binary")"
  [ "$actual" = "$arch" ] || fail "架構是 $actual,應為 $arch"
fi

if [ "$arch" = arm64 ] && [ "$(uname -m)" != arm64 ]; then
  # 版號要到此為止:beta.10 不可以把 beta.104 當成自己,0.30.0 不可以把 0.30.0-beta.10 當成自己。
  pattern="purrdr-host-service/${version//./\\.}([^0-9.-]|\$)"
  LC_ALL=C grep -aqE "$pattern" "$binary" || fail "執行檔裡沒有版號 $version"
  echo "$target:$arch,編進去的版號是 $version(這台機器不能執行,沒有跑 --version)"
else
  output="$("$binary" --version | tr -d '\r')"
  [ "$output" = "purrdr-host-service $version" ] || fail "--version 是 $output"
  echo "$target:$output"
fi
