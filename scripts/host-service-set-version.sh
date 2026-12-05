#!/bin/sh
# 把主機服務的版號改成指定版本(host-service/service/Cargo.toml 的 [package] version 與 host-service/Cargo.lock 裡
# purrdr-host-service 那一筆)。beta 發行在建置前呼叫,讓執行檔 `--version` 回報的版本與 tag 一致。
# 用法(repo 根目錄):scripts/host-service-set-version.sh <版本>   版本須是 SemVer(可帶 -beta.N)
set -eu

version="${1:?用法:$0 <版本>}"
if ! printf '%s\n' "$version" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?'; then
  echo "不是 SemVer 版號:$version" >&2
  exit 1
fi

manifest="host-service/service/Cargo.toml"
lock="host-service/Cargo.lock"

rewrite() {
  file="$1"; mode="$2"
  temp="$file.tmp.$$"
  awk -v version="$version" -v mode="$mode" '
    mode == "toml" && /^\[/ { in_target = ($0 == "[package]") }
    mode == "lock" && /^\[\[package\]\]/ { in_target = 0 }
    mode == "lock" && /^name = "purrdr-host-service"$/ { in_target = 1 }
    in_target && !done && /^version[[:space:]]*=/ { print "version = \"" version "\""; done = 1; next }
    { print }
    END { if (!done) exit 3 }
  ' "$file" > "$temp" || { rm -f "$temp"; echo "$file 找不到要改的 version" >&2; exit 1; }
  mv "$temp" "$file"
}

rewrite "$manifest" toml
rewrite "$lock" lock
echo "主機服務版號已改為 $version" >&2
