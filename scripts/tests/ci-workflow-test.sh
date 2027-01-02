#!/bin/sh
# .github/workflows/ci.yml 的結構:往 master 的 PR 代表三個平台都通過、一次最多占一台 runner、略過的條件與快取的寫入權。
# 用法(repo 根目錄):scripts/tests/ci-workflow-test.sh [workflow]
# 這份檢查自己也要驗:最後逐一把 workflow 改壞,每一種都必須失敗。需要 python3 與 PyYAML。
set -u

workflow="${1:-.github/workflows/ci.yml}"
python3 - "$workflow" <<'PY'
import copy
import re
import sys
import yaml

with open(sys.argv[1], encoding="utf-8") as stream:
    original = yaml.safe_load(stream)

CHECKS = "steps.verified.outputs.verified != 'true'"


def step(job, name):
    return next((s for s in job.get("steps", []) if s.get("name") == name), {})


def problems(workflow):
    found = []

    def need(condition, message):
        if not condition:
            found.append(message)

    triggers = workflow[True]  # PyYAML 把 `on` 讀成 True
    need("pull_request" in triggers and not triggers["pull_request"], "pull_request 不能有條件:有條件時必要檢查會永遠停在 pending")
    need(triggers.get("push") == {"branches": ["master"]}, "push 到 master 都要跑,不能以 paths 濾掉")
    concurrency = workflow["concurrency"]
    need(concurrency["cancel-in-progress"] == "${{ github.event_name == 'pull_request' }}", "只有 PR 可以取消舊的")
    need("github.event_name == 'pull_request' && github.ref || github.run_id" in concurrency["group"], "push 各跑各的,不能被後面的取代")

    jobs = workflow["jobs"]
    need(list(jobs) == ["plan", "host-service", "result"], f"job 清單變了,確認仍是一個接一個:{list(jobs)}")
    plan, tests, result = jobs["plan"], jobs["host-service"], jobs["result"]

    # 一次最多占一台
    need("strategy" not in plan and "strategy" not in result, "只有測試可以有 matrix")
    need(tests["needs"] == "plan" and result["needs"] == ["plan", "host-service"], "job 要一個接一個")
    strategy = tests["strategy"]
    need(strategy.get("max-parallel") == 1, "平台要依序跑")
    need(strategy.get("fail-fast") is True, "前一個平台失敗,後面的就不跑")
    need(strategy["matrix"] == {"os": "${{ fromJSON(needs.plan.outputs.platforms) }}"}, "matrix 只有平台,清單來自 plan")
    need(tests["runs-on"] == "${{ matrix.os }}", "測試要在清單上的平台跑")

    # 跑哪些平台由 ci-plan.sh 決定(它的規則由 ci-plan-test.sh 驗)
    decide = step(plan, "決定要跑的平台")
    need(decide.get("run") == "scripts/ci-plan.sh" and "if" not in decide, "平台由 scripts/ci-plan.sh 決定")
    need(
        decide.get("env")
        == {
            "EVENT": "${{ github.event_name }}",
            "BASE_REF": "${{ github.base_ref }}",
            "VERIFIED": "${{ steps.verified.outputs.verified }}",
        },
        "ci-plan.sh 的輸入",
    )
    verified = step(plan, "這個 tree 是否已由 PR 驗證")
    need(verified.get("run") == "scripts/verified-tree.sh" and verified.get("if") == "github.event_name == 'push'", "只有 push 看 tree 是否驗證過")
    need(plan["steps"][0].get("with", {}).get("fetch-depth") == 2, "要有合併 commit 的 parent 才看得出改了什麼")
    need(
        plan["outputs"].get("complete") == "${{ steps.plan.outputs.complete }}"
        and plan["outputs"].get("platforms") == "${{ steps.jobs.outputs.platforms }}"
        and plan["outputs"].get("tests") == "${{ steps.jobs.outputs.tests }}",
        "plan 的輸出",
    )
    need("steps.plan.outputs.platforms" in str(step(plan, "快取與要開的 job").get("env")), "要開的 job 以 ci-plan.sh 的結果為準")
    for name in ("版本說明", "CI 流程測試", "發行流程測試", "beta 版號與清理測試", "中繼服務的來源", "終端機延遲量測腳本測試"):
        need(step(plan, name).get("if") == CHECKS, f"「{name}」只在 tree 已驗證過時略過")
    for script in ("ci-workflow-test.sh", "ci-plan-test.sh", "ci-cache-key-test.sh", "verified-tree-test.sh", "sync-relay-service-test.sh"):
        need(script in step(plan, "CI 流程測試").get("run", ""), f"要跑 {script}")

    # 副本過期只提醒:緊接在比對之後、有短時限,出錯也不擋;比對本身照樣擋(continue-on-error 的名單在下面)。
    names = [s.get("name") for s in plan["steps"]]
    need("中繼服務的來源" in names and names[names.index("中繼服務的來源") + 1] == "中繼服務是否過期", "提醒緊接在比對之後")
    need(step(plan, "中繼服務的來源").get("run") == "scripts/sync-relay-service.sh --check", "要比對中繼服務的來源")
    latest = step(plan, "中繼服務是否過期")
    need(latest.get("run") == "scripts/sync-relay-service.sh --check-latest", "提醒要執行 --check-latest")
    need(latest.get("if") == f"${{{{ !cancelled() && {CHECKS} }}}}", "連不到來源時比對會先失敗,提醒仍要說出「無法確認」")
    need(latest.get("continue-on-error") is True and latest.get("timeout-minutes") in (1, 2), "提醒不能擋合併,也不能拖住 CI")

    # 測試:直連跑全部,橋接只重跑走得到橋接的(範圍由 support/bridge_round.rs 守)
    run_tests = "needs.plan.outputs.tests == 'true'"
    need(tests.get("if") == "needs.plan.outputs.platforms != '[]'", "沒有平台要跑才略過")
    direct, bridge = step(tests, "cargo test"), step(tests, "協定測試走主機橋接")
    need(direct.get("run") == "cargo test --workspace --locked" and direct.get("if") == run_tests, "直連要跑全部測試")
    need(bridge.get("run") == "../scripts/host-service-bridge-tests.sh" and bridge.get("if") == run_tests, "每個平台都要跑橋接")
    need("PURRDR_TEST_TRANSPORT" not in str(workflow), "傳輸只由橋接腳本切換,直連那一輪不能被改掉")
    lint = step(tests, "格式與 clippy")
    need("cargo clippy --workspace --all-targets --locked -- -D warnings" in lint.get("run", "") and lint.get("if") == "runner.os == 'Linux'", "Linux 要跑 clippy")
    # Rust 版本只由 host-service/rust-toolchain.toml 決定,rustup 在那個目錄裡才讀得到它
    need(tests["defaults"]["run"].get("working-directory") == "host-service", "cargo 要在 host-service/ 執行")
    install = step(tests, "安裝 Rust")
    need((install.get("run") or "").splitlines()[:1] == ["rustup toolchain install"], "安裝 rust-toolchain.toml 釘住的 Rust,不另外指定版本")
    need(not re.search(r"rustup (default|override|run)|(cargo|rustc|rustup) +\+|RUSTUP_TOOLCHAIN|toolchain install +[^\s;&|\\]", str(workflow)), "不能繞過 rust-toolchain.toml")
    save = step(tests, "存相依套件的快取")
    for job in jobs.values():
        need("continue-on-error" not in job, "job 失敗不能當成通過")
        for each in job["steps"]:
            need("continue-on-error" not in each or each.get("name") in ("中繼服務是否過期", "快取只留相依套件", "存相依套件的快取", "上傳紀錄"), f"「{each.get('name')}」失敗不能當成通過")
            need("actions/cache@" not in each.get("uses", ""), "快取的讀與存要分開,PR 不能存")
    need(str(save.get("if", "")).startswith("github.event_name == 'push' && "), "只有 master 存快取")

    # 結果
    need(result.get("if") == "always()", "結果一定要跑:被略過的 job 在必要檢查裡算通過")
    need(
        result["name"] == "${{ startsWith(github.base_ref, 'integration/') && 'CI 通過(只跑 Linux)' || 'CI 通過(三平台)' }}",
        "只跑 Linux 的結果要用另一個名稱",
    )
    verdict = result["steps"][0]
    need(
        "if" not in verdict
        and verdict.get("env")
        == {
            "PLAN": "${{ needs.plan.result }}",
            "PLATFORMS": "${{ needs.plan.outputs.platforms }}",
            "TESTS": "${{ needs.host-service.result }}",
        },
        "結果要看 plan 與測試",
    )
    need('[ "$PLAN" = success ] || exit 1' in verdict["run"], "plan 沒成功就不算通過")
    need('then [ "$TESTS" = skipped ]; else [ "$TESTS" = success ]; fi' in verdict["run"], "該跑的平台沒有成功就不算通過")
    record = step(result, "記下三個平台都測過的 tree")
    need(
        record.get("if") == "github.event_name == 'pull_request' && needs.plan.outputs.complete == 'true'",
        "三個平台都測過的 PR 才能記下 tree",
    )
    upload = step(result, "上傳紀錄")
    need(
        upload.get("if") == "steps.tree.outcome == 'success'" and upload.get("with", {}).get("name") == "ci-tree-${{ needs.plan.outputs.tree }}",
        "紀錄的名稱是測過的 tree",
    )
    return found


def change(path, value):
    def apply(workflow):
        target = workflow
        for key in path[:-1]:
            target = target[key]
        if value is None:
            del target[path[-1]]
        else:
            target[path[-1]] = value

    return apply


def edit(job, name, key, value):
    def apply(workflow):
        target = step(workflow["jobs"][job], name)
        if value is None:
            del target[key]
        else:
            target[key] = value

    return apply


TESTS, RESULT = ("jobs", "host-service"), ("jobs", "result")
MUTATIONS = {
    "PR 以 paths 濾掉": change((True, "pull_request"), {"paths": ["host-service/**"]}),
    "push 以 paths 濾掉": change((True, "push"), {"branches": ["master"], "paths": ["host-service/**"]}),
    "push 也取消舊的": change(("concurrency", "cancel-in-progress"), True),
    "push 共用群組": change(("concurrency", "group"), "ci-${{ github.ref }}"),
    "平台同時跑": change((*TESTS, "strategy", "max-parallel"), None),
    "前一個失敗仍繼續": change((*TESTS, "strategy", "fail-fast"), False),
    "測試不等 plan": change((*TESTS, "needs"), []),
    "matrix 多一維": change((*TESTS, "strategy", "matrix", "transport"), ["direct", "bridge"]),
    "平台寫死": change((*TESTS, "strategy", "matrix"), {"os": ["ubuntu-24.04"]}),
    "測試失敗算通過": change((*TESTS, "continue-on-error"), True),
    "往 master 也略過測試": change((*TESTS, "if"), "github.base_ref != 'master'"),
    "多一個 job": change(("jobs", "extra"), {"runs-on": "ubuntu-24.04", "steps": []}),
    "PR 也看 verified": edit("plan", "這個 tree 是否已由 PR 驗證", "if", None),
    "平台不看 base": edit("plan", "決定要跑的平台", "env", {"EVENT": "pull_request"}),
    "拿掉橋接": edit("host-service", "協定測試走主機橋接", "run", "true"),
    "橋接只在 Linux": edit("host-service", "協定測試走主機橋接", "if", "runner.os == 'Linux'"),
    "直連少跑": edit("host-service", "cargo test", "run", "cargo test --workspace --locked --lib"),
    "直連失敗算通過": edit("host-service", "cargo test", "continue-on-error", True),
    "Rust 用浮動版本": edit("host-service", "安裝 Rust", "run", "rustup toolchain install stable"),
    "Rust 另外指定預設版本": edit("host-service", "安裝 Rust", "run", "rustup toolchain install\nrustup default stable"),
    "單一指令換 Rust 版本": edit("host-service", "只為快取編譯", "run", "cargo +nightly test --workspace --locked --no-run"),
    "這個目錄改用別的 Rust": edit("host-service", "安裝 Rust", "run", "rustup toolchain install\nrustup override set nightly"),
    "環境變數蓋掉 Rust 版本": change(("env", "RUSTUP_TOOLCHAIN"), "stable"),
    "在讀不到 rust-toolchain.toml 的目錄執行": change((*TESTS, "defaults", "run", "working-directory"), "."),
    "PR 也存快取": edit("host-service", "存相依套件的快取", "if", "steps.cache.outputs.cache-hit != 'true'"),
    "結果被略過": change((*RESULT, "if"), None),
    "結果不分 base": change((*RESULT, "name"), "CI 通過"),
    "結果不看測試": edit("result", "該跑的都通過", "run", '[ "$PLAN" = success ] || exit 1'),
    "只跑 Linux 也記 tree": edit("result", "記下三個平台都測過的 tree", "if", "github.event_name == 'pull_request'"),
    "沒有提醒中繼服務過期": edit("plan", "中繼服務是否過期", "run", "scripts/sync-relay-service.sh --check"),
    "連不到時沒有說明": edit("plan", "中繼服務是否過期", "if", CHECKS),
    "中繼服務過期會擋合併": edit("plan", "中繼服務是否過期", "continue-on-error", None),
    "中繼服務過期的提醒沒有時限": edit("plan", "中繼服務是否過期", "timeout-minutes", None),
    "中繼服務的比對不擋合併": edit("plan", "中繼服務的來源", "continue-on-error", True),
    "沒有比對中繼服務的來源": edit("plan", "中繼服務的來源", "run", "true"),
    "略過腳本測試": edit("plan", "發行流程測試", "if", "false"),
}

failures = [f"FAIL: {problem}" for problem in problems(original)]
if not failures:
    for name, mutate in MUTATIONS.items():
        mutated = copy.deepcopy(original)
        mutate(mutated)
        if not problems(mutated):
            failures.append(f"FAIL: 改壞了卻沒有發現:{name}")
print("\n".join(failures) or "全部通過")
sys.exit(1 if failures else 0)
PY
