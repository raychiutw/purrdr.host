#!/bin/sh
# 從公開的 raychiutw/purrdr.server 建出中繼服務,放進連線套件(ADR-0046)。
#
#   scripts/sync-relay-service.sh [ref]    ref 是 branch、tag 或 commit,預設 master
#   scripts/sync-relay-service.sh --check  依 VERSION 記的 commit 重新建置比對,不同就 exit 1(CI 跑)
#
# 產出(host-service/relay-client/relay-service/):index.js、manifest.json(版本與上傳用的 metadata)、VERSION(來源 commit、版本與雜湊值)。
# 不要手改;在 purrdr.server 改版並合併後再執行。需要 git、node 與 npm。PURRDR_SERVER_REPO 可改來源。
set -eu

repo="${PURRDR_SERVER_REPO:-https://github.com/raychiutw/purrdr.server}"
root="$(cd "$(dirname "$0")/.." && pwd)"
relative_out="host-service/relay-client/relay-service"
version_file="$root/$relative_out/VERSION"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

sha256() {
    node -e 'process.stdout.write(require("crypto").createHash("sha256").update(require("fs").readFileSync(process.argv[1])).digest("hex"))' "$1"
}

# 把 ref 解析成完整的 commit SHA。
resolve() {
    case "$1" in
        *[!0-9a-f]* | "") ;;
        *) if [ "${#1}" -eq 40 ]; then echo "$1"; return; fi ;;
    esac
    sha="$(git ls-remote "$repo" "$1" "refs/heads/$1" "refs/tags/$1" | awk 'NR==1 { print $1 }')"
    echo "$sha"
}

# 建出 commit $1 的中繼產物,寫到 $2(與 repo 根目錄同樣的相對路徑)。
materialize() {
    sha="$1"
    out="$2"
    src="$work/src-$sha"
    mkdir -p "$src"
    git -C "$src" init --quiet
    git -C "$src" fetch --quiet --depth 1 "$repo" "$sha"
    git -C "$src" checkout --quiet FETCH_HEAD
    (cd "$src" && npm ci --silent --no-audit --no-fund && npm run --silent build:relay >/dev/null)

    version="$(node -e 'process.stdout.write(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version)' "$src/relay-artifact/manifest.json")"
    if [ -z "$version" ]; then
        echo "$repo@$sha 的 relay-artifact/manifest.json 沒有 version" >&2
        exit 1
    fi
    mkdir -p "$out/$relative_out"
    cp "$src/relay-artifact/index.js" "$out/$relative_out/index.js"
    cp "$src/relay-artifact/manifest.json" "$out/$relative_out/manifest.json"
    {
        echo "# 由 scripts/sync-relay-service.sh 產生，不要手動修改。來源 $repo"
        echo "commit=$sha"
        echo "relay_version=$version"
        echo "index_sha256=$(sha256 "$out/$relative_out/index.js")"
        echo "manifest_sha256=$(sha256 "$out/$relative_out/manifest.json")"
    } > "$out/$relative_out/VERSION"
}

case "${1:-}" in
    --check)
        if [ ! -f "$version_file" ]; then
            echo "找不到 $relative_out/VERSION;先跑 scripts/sync-relay-service.sh" >&2
            exit 1
        fi
        sha="$(sed -n 's/^commit=//p' "$version_file")"
        if [ -z "$sha" ]; then
            echo "$relative_out/VERSION 沒有 commit=" >&2
            exit 1
        fi
        expected="$work/expected"
        materialize "$sha" "$expected"
        status=0
        for name in index.js manifest.json VERSION; do
            diff -u "$expected/$relative_out/$name" "$root/$relative_out/$name" || status=1
        done
        if [ "$status" -ne 0 ]; then
            echo "與 $repo@$sha 的建置結果不同：中繼檔案不要手改，在 purrdr.server 改好後執行 scripts/sync-relay-service.sh" >&2
            exit 1
        fi
        echo "與 $repo@$sha 一致"
        ;;
    -*)
        echo "用法:scripts/sync-relay-service.sh [ref] | --check" >&2
        exit 2
        ;;
    *)
        ref="${1:-master}"
        sha="$(resolve "$ref")"
        case "$sha" in
            *[!0-9a-f]* | "")
                echo "無法把 $ref 解析成 commit:$sha" >&2
                exit 1
                ;;
        esac
        materialize "$sha" "$root"
        echo "已同步 $repo@$sha(中繼 $(sed -n 's/^relay_version=//p' "$version_file"))"
        ;;
esac
