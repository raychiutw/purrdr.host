#!/bin/sh
# scripts/ci-plan.sh 的測試:往 master 一定三個平台,往整合分支只跑 Linux,只改文件或 tree 已驗證過才不跑;不確定就全跑。
# 用法(repo 根目錄):scripts/tests/ci-plan-test.sh
set -u

plan="$(pwd)/scripts/ci-plan.sh"
failures=0
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

all='["ubuntu-24.04","windows-2025","macos-26-intel"]'
linux='["ubuntu-24.04"]'
none='[]'

git init -q -b master "$work/repo" && cd "$work/repo" || exit 1
git config user.email t@t; git config user.name t; git config commit.gpgsign false
mkdir -p docs host-service/service fixtures/relay
for file in docs/a.md AGENTS.md README.md GLOSSARY.md host-service/CHANGELOG.md host-service/a.rs fixtures/relay/README.md; do echo base > "$file"; done
git add -A; git commit -q -m base
base="$(git rev-parse HEAD)"

# merged <檔案>...:改這些檔案的 PR,合併進 master 的 commit(pull_request 的 checkout 也是這個形狀)。
merged() {
  git checkout -q --detach "$base"
  for file; do mkdir -p "$(dirname "$file")"; echo change >> "$file"; done
  git add -A; git commit -q -m change
  change="$(git rev-parse HEAD)"
  git checkout -q --detach "$base"
  git merge -q --no-ff "$change" -m merge
}

# expect <說明> <預期平台> <事件> <base 分支> <verified>
expect() {
  : > "$work/output"
  EVENT="$3" BASE_REF="$4" VERIFIED="$5" GITHUB_OUTPUT="$work/output" sh "$plan" > "$work/log" 2>&1
  code=$?
  actual="$(sed -n 's/^platforms=//p' "$work/output")"
  complete="$(sed -n 's/^complete=//p' "$work/output")"
  if [ "$2" = "$all" ]; then expected_complete=true; else expected_complete=false; fi
  if [ "$code" != 0 ] || [ "$actual" != "$2" ] || [ "$complete" != "$expected_complete" ] || ! grep -Fqx "every=$all" "$work/output"; then
    echo "FAIL: $1:預期 [$2],實際 [$actual](complete=$complete),結束碼 $code"; cat "$work/log"
    failures=$((failures + 1))
  fi
}

merged host-service/a.rs
expect "往 master 的 PR" "$all" pull_request master ""
expect "往 release/* 的 PR" "$all" pull_request release/0.30 ""
expect "往整合分支的 PR 只跑 Linux" "$linux" pull_request integration/host-next ""
expect "base 是整合分支但名稱少了斜線" "$all" pull_request integration ""
expect "base 只是含有 integration/" "$all" pull_request feat/integration/x ""
expect "不知道 base" "$all" pull_request "" ""
expect "直接 push" "$all" push "" false
expect "push 的 tree 已由 PR 驗證" "$none" push "" true
expect "push 但沒有查驗證結果" "$all" push "" ""
expect "verified 只對 push 有效" "$all" pull_request master true
expect "其他事件" "$all" workflow_dispatch "" ""

merged docs/a.md docs/new/b.md AGENTS.md README.md GLOSSARY.md host-service/CHANGELOG.md
expect "只改文件的 PR" "$none" pull_request master ""
expect "只改文件、往整合分支" "$none" pull_request integration/x ""
# 前一個 push 可能是紅的:只改文件也帶著它的程式碼,不能因此得到綠燈。
expect "只改文件的 push 照樣全跑" "$all" push "" false
expect "只改文件的 push,tree 已由 PR 驗證" "$none" push "" true
# 疊在別的分支上的 PR 之後會改成往 master,那時差異多了那個分支的程式,GitHub 卻不會重跑。
expect "只改文件、疊在別的分支上" "$all" pull_request feat/x ""
expect "只改文件、往 release/*" "$all" pull_request release/0.30 ""
expect "只改文件、不知道 base" "$all" pull_request "" ""
expect "其他事件不看改了什麼" "$all" workflow_dispatch "" ""

for file in host-service/a.rs fixtures/relay/README.md host-service/NEW.md host-service/Cargo.lock .github/workflows/ci.yml scripts/x.sh protocol/x.json .gitattributes docs.rs; do
  merged docs/a.md "$file"
  expect "文件以外還改了 $file" "$all" pull_request master ""
done

# 改名:只看新名字會以為只動了文件。
git checkout -q --detach "$base"; git mv host-service/a.rs docs/a.rs; git commit -q -m move; change="$(git rev-parse HEAD)"
git checkout -q --detach "$base"; git merge -q --no-ff "$change" -m merge
expect "把程式移進 docs/" "$all" pull_request master ""

git checkout -q --detach "$base"; git commit -q --allow-empty -m empty; change="$(git rev-parse HEAD)"
git merge -q --no-ff "$base" 2>/dev/null
expect "checkout 的不是合併 commit" "$all" pull_request master ""
git checkout -q --detach "$(git commit-tree "$base^{tree}" -p "$base" -p "$change" -m merge)"
expect "看不出改了什麼" "$all" pull_request master ""

if [ "$failures" -ne 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
