//! 守住「走得到主機橋接的測試都在橋接那一輪」:CI 只重跑 `scripts/host-service-bridge-tests.sh` 列的測試,
//! 漏列的測試在直連那一輪、第一次用 `TestClient` 連線時就失敗。

const SCRIPT: &str = include_str!("../../../../scripts/host-service-bridge-tests.sh");

/// 橋接那一輪會不會跑 `target` 這個測試執行檔裡的 `test`。
fn repeats(script: &str, target: &str, test: &str) -> bool {
    script.lines().filter(|line| line.starts_with("cargo test ")).any(|command| {
        let words: Vec<&str> = command.split_whitespace().collect();
        let given = |flag: &str| -> Vec<&str> { words.windows(2).filter(|pair| pair[0] == flag).map(|pair| pair[1]).collect() };
        given("--test").contains(&target) && !given("--skip").iter().any(|skipped| test.contains(skipped))
    })
}

/// libtest 以測試名稱替執行緒命名;`harness = false` 的執行檔沒有,只看執行檔。
pub fn assert_repeats_this_test() {
    let target = env!("CARGO_CRATE_NAME");
    let thread = std::thread::current();
    let test = thread.name().unwrap_or_default();
    assert!(
        repeats(SCRIPT, target, test),
        "{target} 的 {test} 用 TestClient 連線,但橋接那一輪不會跑它:把執行檔加進 scripts/host-service-bridge-tests.sh,或改掉被 --skip 略過的測試名稱"
    );
}

#[test]
fn only_listed_targets_and_tests_that_are_not_skipped_are_repeated() {
    let script = "# cargo test --test commented\ncargo test --workspace --test main -- --skip relay_client\ncargo test --workspace --test push --test pane\n";

    assert!(repeats(script, "main", "pairing::a_code_works_once"));
    assert!(!repeats(script, "main", "relay_client_tabs::a_tab_is_renamed"));
    assert!(repeats(script, "push", "main"));
    assert!(repeats(script, "pane", "main"));
    assert!(!repeats(script, "commented", "main"));
    assert!(!repeats(script, "usage", "main"));
}
