//! `autotests = false` 之後，`tests/` 底下每個檔案都要編進某個測試執行檔(#286,規則見 AGENTS.md)。

use std::collections::BTreeSet;

use crate::support;

/// `tests/main.rs` 宣告的模組(容許前面有 `#[…]` 屬性或 `pub`)。
fn main_modules(main: &str) -> BTreeSet<String> {
    main.lines()
        .filter_map(|line| {
            let declaration = line.rsplit(']').next()?.trim();
            let declaration = declaration.strip_prefix("pub ").unwrap_or(declaration);
            let name = declaration.strip_prefix("mod ")?.trim_end().strip_suffix(';')?;
            Some(name.trim().to_owned())
        })
        .collect()
}

/// Cargo.toml 每個 `[[test]]` 的 `name`。
fn own_test_targets(manifest: &str) -> BTreeSet<String> {
    let manifest: toml::Table = manifest.parse().unwrap();
    manifest
        .get("test")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|target| target.get("name")?.as_str())
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_test_file_is_a_module_of_main_or_its_own_test_target() {
    let package = support::package_directory();
    let tests = package.join("tests");
    let test_file_stems: BTreeSet<String> = std::fs::read_dir(&tests)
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
    let compiled: BTreeSet<String> = modules.union(&own_targets).cloned().collect();
    let missing: Vec<_> = test_file_stems.difference(&compiled).collect();
    assert!(
        missing.is_empty(),
        "沒有編進任何測試執行檔，要在 tests/main.rs 加 mod 或在 Cargo.toml 列 [[test]]:{missing:?}"
    );
}

#[test]
fn main_modules_accept_attributes_and_visibility() {
    let main = "//! mod in_a_comment;\nmod plain;\n#[cfg(unix)] mod unix_only;\npub mod public;\n  mod indented ;\nuse crate::support;\n";

    let names: Vec<_> = main_modules(main).into_iter().collect();

    assert_eq!(names, ["indented", "plain", "public", "unix_only"]);
}
