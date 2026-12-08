//! `autotests = false`(#286):`tests/` 底下每個檔案都要編進某個測試執行檔，不能被默默略過。

use std::collections::BTreeSet;

use crate::support;

/// `tests/main.rs` 的 `mod xxx;`。
fn main_modules(main: &str) -> BTreeSet<String> {
    main.lines()
        .filter_map(|line| line.strip_prefix("mod ")?.strip_suffix(';'))
        .map(str::to_owned)
        .collect()
}

/// Cargo.toml 每個 `[[test]]` 的 `name`。
fn own_test_targets(manifest: &str) -> BTreeSet<String> {
    let lines: Vec<&str> = manifest.lines().map(str::trim).collect();
    lines
        .windows(2)
        .filter(|pair| pair[0] == "[[test]]")
        .filter_map(|pair| pair[1].strip_prefix("name = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_test_file_is_a_module_of_main_or_its_own_test_target() {
    let package = support::package_directory();
    let tests = package.join("tests");
    let files: BTreeSet<String> = std::fs::read_dir(&tests)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .filter(|stem| stem != "main")
        .collect();
    let modules = main_modules(&std::fs::read_to_string(tests.join("main.rs")).unwrap());
    let own_targets = own_test_targets(&std::fs::read_to_string(package.join("Cargo.toml")).unwrap());

    let overlap: Vec<_> = modules.intersection(&own_targets).collect();
    assert!(overlap.is_empty(), "同時是 main 的模組又是獨立的 [[test]]:{overlap:?}");
    let built: BTreeSet<String> = modules.union(&own_targets).cloned().collect();
    let missing: Vec<_> = files.difference(&built).collect();
    assert!(
        missing.is_empty(),
        "沒有編進任何測試執行檔，要在 tests/main.rs 加 mod 或在 Cargo.toml 列 [[test]]:{missing:?}"
    );
}
