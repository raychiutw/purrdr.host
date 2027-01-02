#!/bin/sh
# 從公開的 raychiutw/purrdr.server 建出中繼服務,放進連線套件(ADR-0046)。
#
#   scripts/sync-relay-service.sh [ref]    ref 是 branch、tag 或 commit,預設 master
#   scripts/sync-relay-service.sh --check  依 VERSION 記的 commit 重新建置比對,不同就 exit 1(CI 跑)
#   scripts/sync-relay-service.sh --check-latest  提醒副本是不是比 master 舊:只比中繼版本號,一律以 0 結束(CI 跑,不擋合併)
#
# 產出(host-service/relay-client/relay-service/):index.js、manifest.json(版本與上傳用的 metadata)、VERSION(來源 commit、版本與雜湊值)。
# 不要手改;在 purrdr.server 改版並合併後再執行。需要 git、node 與 npm。PURRDR_SERVER_REPO 可改來源。
# Node 要用官方版本(例如 npm 的 node 套件):Homebrew 的用系統 zlib,manifest.json 的 gzipBytes 會和 CI 建出的不同。
# PURRDR_SERVER_TIMEOUT 是 --check-latest 讀來源的秒數上限,預設 30。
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

# 說出 --check-latest 的結果:$1 是 warning、notice 或 none,$2 是內容(一行)。在 GitHub Actions 是註解並寫進 job summary。
report() {
    if [ "${GITHUB_ACTIONS:-}" = true ] && [ "$1" != none ]; then
        echo "::$1 title=中繼服務的副本::$2"
    else
        echo "$2"
    fi
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        (printf '### 中繼服務的副本\n\n%s\n' "$2" >> "$GITHUB_STEP_SUMMARY") || echo "job summary 寫不進去" >&2
    fi
}

# 執行指令,最多 $1 秒。git 沒有總時限,macOS 也沒有 timeout 指令,所以用 perl 計時;
# 時間到就停掉整個行程群組(git 會再開子行程)。
with_limit() {
    perl -e '
        my $limit = shift;
        my $child = fork // exit 1;
        if (!$child) { setpgrp; exec @ARGV or exit 1 }
        $SIG{ALRM} = sub { kill "KILL", -$child; exit 1 };
        alarm $limit;
        waitpid $child, 0;
        exit($? ? 1 : 0);
    ' "$@"
}

# 印出「<master 的 commit> <relay/version.json 的版本>」;讀不到就失敗。
read_latest() {
    src="$work/latest"
    git init --quiet "$src" &&
        GIT_TERMINAL_PROMPT=0 with_limit "${PURRDR_SERVER_TIMEOUT:-30}" git -C "$src" fetch --quiet --depth 1 "$repo" refs/heads/master &&
        git -C "$src" show FETCH_HEAD:relay/version.json > "$work/version.json" &&
        latest="$(node -e 'process.stdout.write(String(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version))' "$work/version.json")" &&
        echo "$(git -C "$src" rev-parse FETCH_HEAD) $latest"
}

is_version() {
    case "$1" in *[!0-9.]*) return 1 ;; esac # grep 逐行比對,先擋掉換行
    printf '%s\n' "$1" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+'
}

# 只比版本號:purrdr.server 改了中繼行為就要升版,其他 commit(測試、開發套件)不算過期。
check_latest() {
    bundled_sha="$(sed -n 's/^commit=//p' "$version_file" 2>/dev/null)" || bundled_sha=""
    bundled="$(sed -n 's/^relay_version=//p' "$version_file" 2>/dev/null)" || bundled=""
    if ! is_version "$bundled"; then
        report warning "無法確認中繼服務的副本有沒有過期:$relative_out/VERSION 沒有看得懂的 relay_version。"
        return
    fi
    mine="副本是 $bundled(commit $bundled_sha)"
    found="$(read_latest)" || found=""
    latest_sha="${found%% *}"
    latest="${found#* }"
    if ! is_version "$latest"; then
        report warning "無法確認中繼服務的副本有沒有過期:讀不到 purrdr.server master 的中繼版本。${mine}。"
        return
    fi
    theirs="purrdr.server master 是 $latest(commit $latest_sha)"
    newest="$(printf '%s\n' "$bundled" "$latest" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)"
    if [ "$bundled" = "$latest" ]; then
        report none "中繼服務的副本是最新版本:$mine,${theirs}。"
    elif [ "$newest" = "$latest" ]; then
        report warning "中繼服務的副本過期:$mine,${theirs}。請執行 scripts/sync-relay-service.sh 同步。"
    else
        report notice "中繼服務的副本比 purrdr.server master 新:$mine,${theirs}。請確認來源 commit 已合併。"
    fi
}

case "${1:-}" in
    --check-latest) check_latest ;;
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
        echo "用法:scripts/sync-relay-service.sh [ref] | --check | --check-latest" >&2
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
