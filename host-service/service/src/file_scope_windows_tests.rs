//! `FileScope` 在 Windows 的 junction 與 8.3 短名案例(raychiutw/purrdr.host#303)。只在 Windows 編譯,macOS 本機跑不到,靠 CI 的 Windows 工作。
//! 建 junction 與查 8.3 短名要執行 `cmd`,所以獨立成檔,並列在 `no_command_execution` 的允許清單。

use super::*;

struct Fixture {
    _temporary: tempfile::TempDir,
    home: PathBuf,
    outside: PathBuf,
    scope: FileScope,
}

fn fixture() -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let base = host_files::resolve(temporary.path()).unwrap();
    let home = base.join("home");
    let outside = base.join("outside");
    let state = base.join("state");
    for directory in [&home, &outside, &state] {
        std::fs::create_dir(directory).unwrap();
    }
    let scope = FileScope::new(vec![home.clone()], &state);
    Fixture {
        _temporary: temporary,
        home,
        outside,
        scope,
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `mklink /J 連結 目標`(junction 不需要系統管理員權限)。命令列以 `raw_arg` 組:`cmd /C` 的跳脫規則與 Rust 預設的不同,路徑可能有空白。
fn make_junction(link: &Path, target: &Path) {
    use std::os::windows::process::CommandExt;
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .raw_arg(format!("mklink /J \"{}\" \"{}\"", link.display(), target.display()))
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J 失敗");
}

/// 8.3 短名(`cmd` 的 `%~sI`);磁碟區沒開 8.3 時原樣回傳長名,測試仍成立但沒有驗到短名。
fn short_name(path: &Path) -> String {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new("cmd")
        .arg("/C")
        .raw_arg(format!("for %I in (\"{}\") do @echo %~sI", path.display()))
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn a_junction_pointing_outside_the_root_is_out_of_scope_and_one_inside_is_followed() {
    let fixture = fixture();
    std::fs::write(fixture.outside.join("secret.txt"), "x").unwrap();
    make_junction(&fixture.home.join("escape"), &fixture.outside);
    std::fs::create_dir(fixture.home.join("real")).unwrap();
    make_junction(&fixture.home.join("alias"), &fixture.home.join("real"));

    assert_eq!(
        fixture.scope.resolve(&format!("{}\\escape\\secret.txt", text(&fixture.home))),
        Err(ScopeError::OutOfScope)
    );
    assert_eq!(
        fixture.scope.resolve(&format!("{}\\escape\\new.txt", text(&fixture.home))),
        Err(ScopeError::OutOfScope)
    );
    assert_eq!(fixture.scope.visible_child(&fixture.home, "escape"), None);
    assert_eq!(
        fixture.scope.resolve_existing(text(&fixture.home.join("alias"))).unwrap().resolved,
        fixture.home.join("real")
    );
}

#[test]
fn an_8_3_short_name_cannot_reach_outside_the_root_and_resolves_to_the_long_name_inside() {
    let fixture = fixture();
    let long_inside = fixture.home.join("Long Inside Folder");
    let long_outside = fixture.outside.join("Long Outside Folder");
    std::fs::create_dir(&long_inside).unwrap();
    std::fs::create_dir(&long_outside).unwrap();
    std::fs::write(long_inside.join("a.txt"), "x").unwrap();
    std::fs::write(long_outside.join("b.txt"), "x").unwrap();

    let short_inside = short_name(&long_inside);
    let short_outside = short_name(&long_outside);

    assert_eq!(
        fixture.scope.resolve_existing(&format!("{short_inside}\\a.txt")).unwrap().resolved,
        long_inside.join("a.txt")
    );
    assert_eq!(fixture.scope.resolve_existing(&format!("{short_outside}\\b.txt")), Err(ScopeError::OutOfScope));
}

#[test]
fn an_excluded_item_is_found_out_by_its_8_3_short_name_too() {
    let fixture = fixture();
    let keys = fixture.home.join(".ssh");
    let plain = fixture.home.join("Long Plain Folder");
    let link = fixture.home.join("Long Link To Keys");
    std::fs::create_dir(&keys).unwrap();
    std::fs::create_dir(&plain).unwrap();
    make_junction(&link, &keys);

    for spelling in [short_name(&keys), format!("{}.", text(&keys))] {
        assert!(Path::new(&spelling).exists(), "{spelling}");
        assert_eq!(fixture.scope.resolve_entry(&spelling), Err(ScopeError::NotFound), "{spelling}");
    }
    for spelling in [short_name(&plain), format!("{}.", text(&plain))] {
        assert_eq!(fixture.scope.resolve_entry(&spelling), Ok(plain.clone()), "{spelling}");
    }
    assert_eq!(fixture.scope.resolve_entry(&format!("{}.", text(&link))), Ok(link));
}
