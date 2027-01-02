#!/bin/sh
# 印出 CI 相依套件快取的 key:同一個 key 代表編好的相依套件可以直接沿用。用法(repo 根目錄):scripts/ci-cache-key.sh
# 環境變數 RUSTFLAGS。Rust 版本取自 host-service/rust-toolchain.toml。
#
# workspace 成員自己的版號不算:每次發版都會改,相依套件卻沒有變。
set -eu

manifests="$(find host-service -name Cargo.toml -not -path '*/target/*' | LC_ALL=C sort)"
[ -n "$manifests" ] && [ -f host-service/Cargo.lock ] && [ -f host-service/rust-toolchain.toml ] ||
  { echo "找不到 host-service 的 Cargo.toml、Cargo.lock 或 rust-toolchain.toml" >&2; exit 1; }

{
  cat host-service/rust-toolchain.toml
  echo "${RUSTFLAGS:-}"
  for manifest in $manifests; do
    echo "== $manifest"
    sed '/^version = /d' "$manifest"
  done
  # Cargo.lock 的每一段是一個套件,沒有 source 的是 workspace 成員。
  awk 'BEGIN { RS = ""; FS = "\n" }
    /\nsource = / { print; next }
    { for (line = 1; line <= NF; line++) if ($line !~ /^version = "/) print $line }' host-service/Cargo.lock
} | { sha256sum 2> /dev/null || shasum -a 256; } | cut -d ' ' -f 1
