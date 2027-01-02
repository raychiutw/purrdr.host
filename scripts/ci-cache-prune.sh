#!/bin/sh
# 存快取之前,從 host-service/target 拿掉 workspace 自己的產物,只留相依套件。用法(repo 根目錄):scripts/ci-cache-prune.sh
# 自己的程式碼每次都會重編(checkout 後檔案時間都是新的),存了只是讓快取變大。需要 cargo 與 jq。
set -eu

cd "$(dirname "$0")/../host-service"
debug=target/debug
[ -d "$debug/build" ] || { echo "沒有 $debug/build" >&2; exit 1; }

# cargo 把每個套件的產物與指紋放在 build/<套件>/<雜湊>/。Windows 的 jq 會印 CRLF。
packages="$(cargo metadata --no-deps --format-version 1 --locked | jq -r '.packages[].name' | tr -d '\r')"
[ -n "$packages" ]
for package in $packages; do
  # 路徑變了就要知道,不然會把自己的產物一起存下去。
  [ -d "$debug/build/$package" ] || { echo "找不到 $package 的產物,cargo 的 target 結構可能變了" >&2; exit 1; }
  rm -rf "$debug/build/$package"
done
# 其餘是最終產物的連結與測試的暫存檔。
rm -rf "$debug/incremental" "$debug/examples" target/tmp
find "$debug" -maxdepth 1 -type f ! -name '.cargo-lock' -exec rm -f {} +
