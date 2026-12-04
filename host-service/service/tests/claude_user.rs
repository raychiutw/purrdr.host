//! claude 子程序缺 `USER` 時補上目前帳號名稱(raychiutw/purrdr.host#191)。
#![cfg(unix)]

use purrdr_host_service::claude_cli::ensure_user;
use tokio::process::Command;

fn user_set_for(inherited: Option<&str>) -> Option<String> {
    let mut command = Command::new("claude");
    ensure_user(&mut command, inherited.map(Into::into));
    command
        .as_std()
        .get_envs()
        .find(|(key, _)| *key == "USER")
        .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
}

#[test]
fn a_missing_user_is_filled_with_the_current_account_name() {
    let id = std::process::Command::new("id").arg("-un").output().unwrap();
    let account = String::from_utf8(id.stdout).unwrap().trim().to_owned();

    assert_eq!(user_set_for(None), Some(account.clone()));
    assert_eq!(user_set_for(Some("")), Some(account), "空字串等於沒有");
}

#[test]
fn an_inherited_user_is_left_alone() {
    assert_eq!(user_set_for(Some("someone")), None);
}
