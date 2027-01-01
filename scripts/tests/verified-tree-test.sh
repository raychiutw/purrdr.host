#!/bin/sh
# scripts/verified-tree.sh 的測試:只有「PR 的合併 commit,且 tree 與那個 PR 通過的 CI 測過的完全相同」才回報 true,
# 其餘(含 API 失敗)一律 false 且結束碼 0,讓 workflow 照常跑完整驗證。sh scripts/tests/verified-tree-test.sh
set -u
script="$(cd "$(dirname "$0")/.." && pwd)/verified-tree.sh"
fail=0
pass() { printf 'ok   %s\n' "$1"; }
bad() { printf 'FAIL %s\n' "$1"; fail=1; }
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT

# 假 curl:依網址回傳檔案內容;檔案不存在就像 -f 一樣失敗
mkdir "$work/bin" "$work/api"
cat > "$work/bin/curl" <<'SH'
#!/bin/sh
cat > /dev/null
for url; do :; done
echo "$url" >> "$API/requests"
case "$url" in
  https://api.test/repos/o/r/actions/artifacts\?name=ci-tree-*) f="$API/artifacts-${url##*name=ci-tree-}"; f="${f%%&*}" ;;
  https://api.test/repos/o/r/actions/runs/*) f="$API/run-${url##*/}" ;;
  *) exit 22 ;;
esac
[ -f "$f" ] || exit 22
cat "$f"
SH
chmod +x "$work/bin/curl"

git init -q -b master "$work/repo" && cd "$work/repo" || exit 1
git config user.email t@t; git config user.name t; git config commit.gpgsign false
echo base > a.txt; git add -A; git commit -q -m base
git checkout -q -b pr; echo change > a.txt; git commit -q -am change; head="$(git rev-parse HEAD)"
git checkout -q master; git merge -q --no-ff pr -m "merge pr"; merge="$(git rev-parse HEAD)"
tree="$(git rev-parse 'HEAD^{tree}')"

artifacts() { # <head_sha> <expired> <run id>...
  a_head="$1"; a_exp="$2"; shift 2; sep=""
  printf '{"artifacts":['
  for id; do printf '%s{"name":"ci-tree-%s","expired":%s,"workflow_run":{"id":%s,"head_sha":"%s"}}' "$sep" "$tree" "$a_exp" "$id" "$a_head"; sep=","; done
  printf ']}'
}
run_json() { # <conclusion 的 JSON> <event> <path> <head_sha> <status>
  printf '{"conclusion":%s,"event":"%s","path":"%s","head_sha":"%s","status":"%s"}' "$1" "$2" "$3" "$4" "$5"
}
ci=.github/workflows/ci.yml
setup() { # 每個案例都從「全部成立」開始
  git checkout -q --detach "$merge"
  rm -f "$work"/api/*
  artifacts "$head" false 7 > "$work/api/artifacts-$tree"
  run_json '"success"' pull_request "$ci" "$head" completed > "$work/api/run-7"
  event=push sha="$merge" token=t
}
check() { # <案例名稱> <預期>
  : > "$work/output"
  PATH="$work/bin:$PATH" API="$work/api" GH_TOKEN="$token" GITHUB_API_URL=https://api.test GITHUB_REPOSITORY=o/r \
    GITHUB_EVENT_NAME="$event" GITHUB_SHA="$sha" GITHUB_OUTPUT="$work/output" sh "$script" > "$work/log" 2>&1
  code=$?; got="$(cat "$work/output")"
  if [ "$code" = 0 ] && [ "$got" = "verified=$2" ]; then pass "$1"; else bad "${1}(預期 verified=${2}、結束碼 0,實得 ${got}、${code})"; cat "$work/log"; fi
}

setup; check "PR 的合併 commit,tree 已通過完整 CI" true
setup; artifacts "$head" false 6 7 > "$work/api/artifacts-$tree"; run_json '"failure"' pull_request "$ci" "$head" completed > "$work/api/run-6"
check "同一個 tree 有失敗也有成功的 CI" true

# commit 的形狀
setup; git checkout -q --detach "$head"; sha="$head"; check "直接 push(不是合併 commit),即使 tree 測過" false
setup; git checkout -q --detach "$merge"; echo more > b.txt; git add -A; git commit -q --amend -m "merge with extra"; sha="$(git rev-parse HEAD)"
check "合併結果多了 PR 沒測過的內容" false
setup; sha="$(git commit-tree "$tree" -p "$merge^1" -p "$head" -p "$merge" -m octopus)"; git checkout -q --detach "$sha"; check "三個 parent 的合併 commit" false
setup; sha="$head"; check "checkout 的不是觸發這次執行的 commit" false
setup; event=workflow_dispatch; check "不是 push 觸發" false
setup; event=pull_request; check "PR 自己的 CI" false

# 紀錄與 CI 結果
setup; echo '{"artifacts":[]}' > "$work/api/artifacts-$tree"; check "沒有這個 tree 的紀錄" false
setup; artifacts "$head" true 7 > "$work/api/artifacts-$tree"; check "紀錄已過期" false
setup; artifacts other false 7 > "$work/api/artifacts-$tree"; check "紀錄屬於別的 PR head" false
setup; run_json '"failure"' pull_request "$ci" "$head" completed > "$work/api/run-7"; check "那次 CI 失敗" false
setup; run_json null pull_request "$ci" "$head" in_progress > "$work/api/run-7"; check "那次 CI 還在跑" false
setup; run_json '"success"' pull_request "$ci" "$head" in_progress > "$work/api/run-7"; check "那次 CI 正在重跑,結果還是舊的" false
setup; run_json '"success"' push "$ci" "$head" completed > "$work/api/run-7"; check "那次不是 pull_request 的 CI" false
setup; run_json '"success"' pull_request .github/workflows/x.yml "$head" completed > "$work/api/run-7"; check "那次不是 ci.yml" false
setup; run_json '"success"' pull_request "$ci" other completed > "$work/api/run-7"; check "那次 CI 的 head 不符" false

# 查不到或不確定
setup; rm "$work/api/artifacts-$tree"; check "查紀錄的 API 失敗" false
setup; rm "$work/api/run-7"; check "查 CI 結果的 API 失敗" false
setup; echo '<html>' > "$work/api/artifacts-$tree"; check "紀錄的回應不是 JSON" false
setup; echo '<html>' > "$work/api/run-7"; check "CI 結果的回應不是 JSON" false
setup; echo '{"message":"x"}' > "$work/api/artifacts-$tree"; check "紀錄的回應缺欄位" false
setup; token=""; check "沒有 token" false

# 主分支的 checkout 是淺層的(fetch-depth 1),也要讀得到第二個 parent
setup; git checkout -q master
git clone -q --depth 1 "file://$work/repo" "$work/shallow"; cd "$work/shallow" || exit 1
git rev-parse -q --verify HEAD^2 >/dev/null && bad "淺層 clone 應該沒有 HEAD^2"
check "淺層 checkout 也能判斷" true
exit "$fail"
