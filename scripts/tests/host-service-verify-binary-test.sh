#!/bin/sh
# 發行前確認執行檔的測試(scripts/host-service-verify-binary.sh);uname、lipo 用替身,任何平台都能跑。
# 用法(repo 根目錄):scripts/tests/host-service-verify-binary-test.sh
set -u

verify="$PWD/scripts/host-service-verify-binary.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

mkdir "$work/bin"
printf '#!/bin/sh\necho "$FAKE_MACHINE"\n' > "$work/bin/uname"
printf '#!/bin/sh\necho "$FAKE_ARCH"\n' > "$work/bin/lipo"
# 替身執行檔:`--version` 回 0.30.0-beta.10,User-Agent 編進同一個版號,後面直接接別的字串。
printf '#!/bin/sh\necho "purrdr-host-service 0.30.0-beta.10"\n# purrdr-host-service/0.30.0-beta.10content-length\n' > "$work/good"
# 版號對得上字首、但其實是 beta.104;執行也會失敗。
printf '#!/bin/sh\nexit 1\n# purrdr-host-service/0.30.0-beta.104content-length\n' > "$work/longer"
# 只有編進去的版號對,執行會失敗:用來分辨走的是哪一條。
printf '#!/bin/sh\nexit 1\n# purrdr-host-service/0.30.0-beta.10content-length\n' > "$work/unrunnable"
chmod +x "$work/bin/uname" "$work/bin/lipo" "$work/good" "$work/longer" "$work/unrunnable"

# expect <說明> <pass|fail> <機器> <lipo 回報的架構> <執行檔> <target> [版號,預設 0.30.0-beta.10]
expect() {
  if FAKE_MACHINE="$3" FAKE_ARCH="$4" PATH="$work/bin:$PATH" bash "$verify" "$work/$5" "$6" "${7:-0.30.0-beta.10}" >/dev/null 2>&1
  then actual=pass; else actual=fail; fi
  [ "$actual" = "$2" ] || { echo "FAIL: $1:預期 $2,實際 $actual"; failures=$((failures + 1)); }
}

expect "Intel 上的 arm64 版讀編進去的版號,不執行" pass x86_64 arm64 unrunnable aarch64-apple-darwin
expect "Intel 上版號只是字首相同要擋" fail x86_64 arm64 longer aarch64-apple-darwin
expect "正式版號不可把 beta 當成自己" fail x86_64 arm64 unrunnable aarch64-apple-darwin 0.30.0
expect "Intel 上 arm64 target 放成 x86_64 要擋" fail x86_64 x86_64 good aarch64-apple-darwin
expect "Intel 上的 x86_64 版實際執行" pass x86_64 x86_64 good x86_64-apple-darwin
expect "Intel 上的 x86_64 版執行失敗要擋" fail x86_64 x86_64 unrunnable x86_64-apple-darwin
expect "arm64 上的 arm64 版實際執行" fail arm64 arm64 unrunnable aarch64-apple-darwin
expect "Linux 版實際執行" pass x86_64 "" good x86_64-unknown-linux-musl
expect "Linux 版執行失敗要擋" fail x86_64 "" unrunnable x86_64-unknown-linux-musl
expect "找不到執行檔要擋" fail x86_64 arm64 missing aarch64-apple-darwin

[ "$failures" = 0 ] || exit 1
echo "host-service-verify-binary:全部通過"
