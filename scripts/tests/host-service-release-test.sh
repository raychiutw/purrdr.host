#!/bin/sh
# 主機服務發行流程的測試：發不發行的判斷(scripts/host-service-release-decision.sh)與 workflow 的觸發條件。
# 用法(repo 根目錄):scripts/tests/host-service-release-test.sh
set -u

decision="scripts/host-service-release-decision.sh"
workflow=".github/workflows/host-service-release.yml"
failures=0

fail() {
  echo "FAIL: $1"
  failures=$((failures + 1))
}

# expect_decision <說明> <預期輸出> <EVENT> <REF_NAME> <DRY_RUN> <目前版本> <合併前版本>
expect_decision() {
  description="$1"; expected="$2"
  actual="$(EVENT="$3" REF_NAME="$4" DRY_RUN="$5" sh "$decision" "$6" "$7" 2>/dev/null)" || actual="exit $?"
  [ "$actual" = "$expected" ] || fail "$description:預期 [$expected],實際 [$actual]"
}

released="$(printf 'release=true\ndry_run=false')"
not_released="$(printf 'release=false\ndry_run=false')"
dry_run="$(printf 'release=true\ndry_run=true')"

expect_decision "master 版本號有變就發行" "$released" push master false 0.56.0 0.55.0
expect_decision "master 版本號沒變不發行" "$not_released" push master false 0.55.0 0.55.0
expect_decision "release/* 版本號有變就發行" "$released" push release/0.55 false 0.55.3 0.55.2
expect_decision "release/* 版本號沒變不發行" "$not_released" push release/0.55 false 0.55.2 0.55.2
expect_decision "手動從 master 發行" "$released" workflow_dispatch master false 0.55.0 0.55.0
expect_decision "手動從 release/* 發行" "$released" workflow_dispatch release/0.55 false 0.55.2 0.55.2
expect_decision "手動從其他分支正式發行要擋" "exit 1" workflow_dispatch feature/x false 0.55.0 0.55.0
expect_decision "名稱只是含 release 的分支要擋" "exit 1" workflow_dispatch feat/release/x false 0.55.0 0.55.0
expect_decision "試跑可從任何分支" "$dry_run" workflow_dispatch feature/x true 0.55.0 0.55.0
expect_decision "從 release/* 試跑" "$dry_run" workflow_dispatch release/0.55 true 0.55.2 0.55.2

# workflow 結構：觸發條件、試跑不上傳。
python3 - "$workflow" <<'PY' || failures=$((failures + 1))
import sys
import yaml

with open(sys.argv[1], encoding="utf-8") as stream:
    workflow = yaml.safe_load(stream)
triggers = workflow[True]  # PyYAML 把 `on` 讀成 True
problems = []
push = triggers["push"]
if push.get("branches") != ["master", "release/*"]:
    problems.append(f"push.branches 應為 master 與 release/*:{push.get('branches')}")
if push.get("paths") != ["host-service/service/Cargo.toml"]:
    problems.append(f"push.paths 應只有 Cargo.toml:{push.get('paths')}")
dry_run_input = ((triggers["workflow_dispatch"] or {}).get("inputs") or {}).get("dry_run") or {}
if dry_run_input.get("type") != "boolean" or dry_run_input.get("default") is not False:
    problems.append("workflow_dispatch 要有 dry_run 布林輸入，預設 false")
jobs = workflow["jobs"]
if "dry_run" not in str(jobs["notarize"].get("if", "")):
    problems.append("試跑不該進 notarize(release environment 只開給 master)")
uploads = [step for step in jobs["publish"]["steps"] if "gh release create" in step.get("run", "")]
if len(uploads) != 1 or "dry_run != 'true'" not in str(uploads[0].get("if", "")):
    problems.append("gh release create 要單獨一步，且試跑時跳過")
for problem in problems:
    print(f"FAIL: {problem}")
sys.exit(1 if problems else 0)
PY

if [ "$failures" -ne 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
