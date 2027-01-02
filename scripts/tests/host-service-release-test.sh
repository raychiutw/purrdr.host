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

# expect_decision <說明> <預期輸出> <EVENT> <REF_NAME> <DRY_RUN> <目前版本> <合併前版本> [已發行的最高正式版]
# 最高正式版不給(空)代表還沒有任何正式版。
expect_decision() {
  description="$1"; expected="$2"
  actual="$(EVENT="$3" REF_NAME="$4" DRY_RUN="$5" HIGHEST_STABLE="${8:-}" sh "$decision" "$6" "$7" 2>/dev/null)" || actual="exit $?"
  [ "$actual" = "$expected" ] || fail "$description:預期 [$expected],實際 [$actual]"
}

out() { printf 'release=%s\ndry_run=%s\nchannel=%s\nlatest=%s' "$1" "$2" "$3" "$4"; }
stable_latest="$(out true false stable true)"
stable_not_latest="$(out true false stable false)"
beta="$(out true false beta false)"
none="$(out false false none false)"
dry_run="$(out true true stable false)"

expect_decision "master 版本號有變就發正式版並標 Latest" "$stable_latest" push master false 0.56.0 0.55.0 0.55.0
expect_decision "master 版本號沒變發 beta(不標 Latest)" "$beta" push master false 0.55.0 0.55.0 0.55.0
expect_decision "release/* 修正版是目前最高的正式版就標 Latest" "$stable_latest" push release/0.55 false 0.55.3 0.55.2 0.55.2
expect_decision "release/* 修正版比已發行的最高正式版舊就不標 Latest" "$stable_not_latest" push release/0.55 false 0.55.3 0.55.2 0.56.0
expect_decision "release/* 修正版與最高正式版版本相同不標 Latest(不該發生,保守)" "$stable_not_latest" push release/0.55 false 0.55.3 0.55.2 0.55.3
expect_decision "版本比較用數字(0.10.0 > 0.9.5)" "$stable_latest" push release/0.9 false 0.10.0 0.9.5 0.9.5
expect_decision "版本比較用數字(0.9.6 < 0.10.0)" "$stable_not_latest" push release/0.9 false 0.9.6 0.9.5 0.10.0
expect_decision "master 版本比最高正式版舊也不標 Latest" "$stable_not_latest" push master false 0.55.0 0.54.0 0.56.0
expect_decision "還沒有任何正式版時標 Latest" "$stable_latest" push master false 0.1.0 0.0.9
expect_decision "release/* 版本號沒變不發行(也不發 beta)" "$none" push release/0.55 false 0.55.2 0.55.2
expect_decision "手動從 master 發正式版並標 Latest" "$stable_latest" workflow_dispatch master false 0.56.0 0.56.0 0.55.0
expect_decision "手動從 release/* 發舊版本線的正式版不標 Latest" "$stable_not_latest" workflow_dispatch release/0.55 false 0.55.0 0.55.0 0.56.0
expect_decision "手動從其他分支正式發行要擋" "exit 1" workflow_dispatch feature/x false 0.55.0 0.55.0
expect_decision "名稱只是含 release 的分支要擋" "exit 1" workflow_dispatch feat/release/x false 0.55.0 0.55.0
expect_decision "試跑可從任何分支" "$dry_run" workflow_dispatch feature/x true 0.55.0 0.55.0
expect_decision "從 release/* 試跑" "$dry_run" workflow_dispatch release/0.55 true 0.55.2 0.55.2

# host-service-latest.sh:嚴格高於已發行的最高正式版才標 Latest(公開前重算與發行判斷共用)。
latest_script="scripts/host-service-latest.sh"
expect_latest() {
  description="$1"; expected="$2"; shift 2
  actual="$(sh "$latest_script" "$@" 2>/dev/null)" || actual="exit $?"
  [ "$actual" = "$expected" ] || fail "$description:預期 [$expected],實際 [$actual]"
}
expect_latest "沒有已發行的正式版就標 Latest" true 0.58.0
expect_latest "最高正式版參數是空字串也算沒有" true 0.58.0 ""
expect_latest "高於最高正式版標 Latest" true 0.58.0 0.57.1
expect_latest "低於最高正式版不標(同時發行時 release/0.57 的 0.57.1 在 0.58.0 之後才公開)" false 0.57.1 0.58.0
expect_latest "與最高正式版相同不標" false 0.58.0 0.58.0
expect_latest "版本比較用數字(0.10.0 > 0.9.5)" true 0.10.0 0.9.5
expect_latest "版本比較用數字(0.9.6 < 0.10.0)" false 0.9.6 0.10.0

# 公開 Release 時 latest 要在當下重算(同時發行的兩個 run 各自在 version job 算出 true,後公開的會搶走 Latest):
# 不能直接用 version job 一開始算好的 latest 輸出,公開那一步要用已發行的最高正式版呼叫 host-service-latest.sh。
if grep -q 'needs\.version\.outputs\.latest' "$workflow"; then
  fail "workflow 不能把 version job 算好的 latest 直接拿去公開,要在公開前重算"
fi
publish_block="$(sed -n '/name: 公開 Release/,/name: 清理舊 beta/p' "$workflow")"
printf '%s' "$publish_block" | grep -q 'host-service-release-tags.sh' || fail "公開前要重新取得已發行的 Release 清單"
printf '%s' "$publish_block" | grep -q 'host-service-latest.sh' || fail "公開前要用 host-service-latest.sh 重算 latest"
printf '%s' "$publish_block" | grep -q -- '--latest="\$latest"' || fail "gh release edit 要用重算後的 latest"

# 版號只增不減(#368):version job 與公開前都要呼叫 host-service-beta.sh guard,拿掉就紅。
version_block="$(sed -n '/^  version:/,/^  build:/p' "$workflow")"
printf '%s' "$version_block" | grep -q 'host-service-beta.sh guard' || fail "version job 要呼叫 host-service-beta.sh guard(版號只增不減)"
prepare_block="$(sed -n '/name: 準備 Release 檔案與說明/,/name: 公開 Release/p' "$workflow" | sed -n '1,/gh release view/p')"
printf '%s' "$prepare_block" | grep -q 'host-service-beta.sh guard' || fail "建立 Release 前要再呼叫一次 guard(版號只增不減)"

# workflow 結構：觸發條件、試跑不上傳。
python3 - "$workflow" <<'PY' || failures=$((failures + 1))
import re
import sys
import yaml

with open(sys.argv[1], encoding="utf-8") as stream:
    workflow = yaml.safe_load(stream)
triggers = workflow[True]  # PyYAML 把 `on` 讀成 True
problems = []
push = triggers["push"]
if push.get("branches") != ["master", "release/*"]:
    problems.append(f"push.branches 應為 master 與 release/*:{push.get('branches')}")
if push.get("paths") != ["host-service/**", "!host-service/**/*.md"]:
    problems.append(f"push.paths 應為主機服務目錄(排除 md):{push.get('paths')}")
dry_run_input = ((triggers["workflow_dispatch"] or {}).get("inputs") or {}).get("dry_run") or {}
if dry_run_input.get("type") != "boolean" or dry_run_input.get("default") is not False:
    problems.append("workflow_dispatch 要有 dry_run 布林輸入，預設 false")
jobs = workflow["jobs"]
if "dry_run" not in str(jobs["notarize"].get("if", "")):
    problems.append("試跑不該進 notarize(release environment 只開給 master)")
uploads = [step for step in jobs["publish"]["steps"] if "gh release create" in step.get("run", "")]
if len(uploads) != 1 or "dry_run != 'true'" not in str(uploads[0].get("if", "")):
    problems.append("gh release create 要單獨一步，且試跑時跳過")
create = uploads[0]["run"] if uploads else ""
if "--draft" not in create:
    problems.append("Release 要先以 draft 建立")
publish_steps = [step for step in jobs["publish"]["steps"] if "--draft=false" in step.get("run", "")]
if len(publish_steps) != 1:
    problems.append("檔案上傳完要有單獨一步把 draft 公開(--draft=false)")
elif "prerelease" not in publish_steps[0]["run"] or "latest" not in publish_steps[0]["run"]:
    problems.append("公開時要依頻道設定 prerelease 與 latest")
if "set-version" not in str(jobs["build"]["steps"]):
    problems.append("build 要先把 Cargo 版號改成 beta 版號，執行檔回報的版本才會與 tag 一致")
if not any("prune" in step.get("run", "") for step in jobs["publish"]["steps"]):
    problems.append("publish 要有清理舊 beta 的步驟")
# 正式版的 run 不能被 beta 的 run 取消:不能有 workflow 層級的共用 concurrency(排隊中的 run 會被後到的取消),
# 序列化改在 publish job,依頻道分群組,正式版的群組帶版本號。
if "concurrency" in workflow:
    problems.append("不要有 workflow 層級的 concurrency:共用群組時排隊中的正式版 run 會被後到的 beta 取消")
concurrency = jobs["publish"].get("concurrency")
if not isinstance(concurrency, dict):
    problems.append("publish 要有 job 層級的 concurrency")
else:
    group = str(concurrency.get("group", ""))
    if concurrency.get("cancel-in-progress") is not False:
        problems.append("publish 的 concurrency 不可取消進行中的發行")
    for needed in ("needs.version.outputs.channel", "needs.version.outputs.version", "github.run_id"):
        if needed not in group:
            problems.append(f"publish 的 concurrency 群組要依 {needed} 區分(正式版、beta、試跑不同群組):{group}")
# 每個 target 各自一個 job 平行建置(purrdr.host#490),簽章維持獨立 job。
matrix = jobs["build"]["strategy"]["matrix"]["include"]
mac = [entry for entry in matrix if str(entry.get("os", "")).startswith("macos")]
targets = [entry.get("target") for entry in matrix]
wanted = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-pc-windows-msvc",
]
if sorted(targets) != sorted(wanted):
    problems.append(f"建置矩陣要涵蓋五個 target,各一次:{targets}")
if len(mac) != 2:
    problems.append(f"兩個 macOS target 要各自一個 macOS job:{mac}")
if any(set(entry) != {"os", "target"} for entry in matrix):
    problems.append(f"建置矩陣的每一項只有 os 與 target:{matrix}")
if "needs.build.result == 'success'" not in str(jobs["publish"].get("if", "")):
    problems.append("任何一個 target 建置失敗都不能發行")
steps = jobs["build"]["steps"]
for step in steps:
    if step.get("name") in ("安裝 Rust", "cargo build --release", "確認架構與版本", "打包"):
        if step.get("env", {}).get("TARGET") != "${{ matrix.target }}":
            problems.append(f"「{step.get('name')}」要用 matrix.target")
# 發行的執行檔與 CI 測過的用同一個 Rust:只由 host-service/rust-toolchain.toml 決定,在那個目錄裡執行才讀得到。
with open("host-service/rust-toolchain.toml", encoding="utf-8") as stream:
    if not re.search(r'^channel = "\d+\.\d+\.\d+"$', stream.read(), re.M):
        problems.append("rust-toolchain.toml 要釘住完整版號,不能是 stable 這類會自己變的頻道")
if re.search(r"rustup (default|override|run)|(cargo|rustc|rustup) +\+|RUSTUP_TOOLCHAIN|toolchain install +[^\s;&|\\]", str(workflow)):
    problems.append("發行不能繞過 rust-toolchain.toml 另外指定 Rust 版本")
rust_steps = [step for step in steps if re.search(r"\b(rustup|cargo) ", step.get("run", ""))]
if [step.get("name") for step in rust_steps] != ["安裝 Rust", "cargo build --release"]:
    problems.append(f"用到 Rust 的步驟變了,確認都讀得到 rust-toolchain.toml:{[step.get('name') for step in rust_steps]}")
if any(step.get("working-directory") != "host-service" for step in rust_steps):
    problems.append("安裝 Rust 與建置都要在 host-service/ 執行")
uploads = [
    (step.get("if", ""), step["with"]["name"], step["with"]["path"])
    for step in steps
    if str(step.get("uses", "")).startswith("actions/upload-artifact")
]
expected_uploads = [
    ("", "host-service-${{ matrix.target }}", "dist/${{ matrix.target }}/*"),
]
if uploads != expected_uploads:
    problems.append(f"每個 target 各自一個 artifact(名稱 host-service-<target>):{uploads}")
downloads = [step["with"] for step in jobs["notarize"]["steps"] if str(step.get("uses", "")).startswith("actions/download-artifact")]
if not downloads or downloads[0].get("pattern") != "host-service-*-apple-darwin":
    problems.append("簽章 job 要下載兩個 macOS 的 artifact")

for problem in problems:
    print(f"FAIL: {problem}")
sys.exit(1 if problems else 0)
PY

if [ "$failures" -ne 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
