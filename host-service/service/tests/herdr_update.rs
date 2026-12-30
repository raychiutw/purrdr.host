//! 查 herdr 的新版本並執行它自己的更新。
//! herdr、版本清單、查找位置與家目錄都是假的:不連網,也不看這台電腦的 herdr。

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use purrdr_host_service::herdr_setup::{HerdrSetupOptions, SetupLock};
use serde_json::{Value, json};

use crate::herdr_setup::{Host, connect, hello, write_executable};
use crate::support::{FakeHerdr, FakeReleases, HANG_LIMIT, TestClient, TestHostService, recorded};

pub(crate) const RELEASED: FakeReleases = FakeReleases {
    herdr: Some(r#"{"version": "0.9.5", "protocol": 22, "endpoint_generation": 1}"#),
    homebrew: Some(r#"{"name": "herdr", "versions": {"stable": "0.9.5"}}"#),
};

/// 假的 herdr:`--version` 印 `version`,`update` 記下參數與環境後執行 `update`(`$0` 是它自己)。
pub(crate) fn herdr(version: &str, update: &str) -> String {
    format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'herdr {version}'; exit 0; }}\n\
         echo \"$* env=$HERDR_ENV$HERDR_SESSION$HERDR_SOCKET_PATH\" >> \"$HOME/ran\"\n{update}\n"
    )
}

/// 像 herdr 自己的更新:換掉執行檔。
pub(crate) const REPLACES_ITSELF: &str =
    "printf '#!/bin/sh\\necho herdr 0.9.5\\n' > \"$0.new\" && chmod 755 \"$0.new\" && mv \"$0.new\" \"$0\"\necho 'installed 0.9.5'";

async fn start(host: &Host, releases: FakeReleases) -> TestHostService {
    start_with(host, releases, |_| {}).await
}

async fn start_with(host: &Host, releases: FakeReleases, change: impl FnOnce(&mut HerdrSetupOptions)) -> TestHostService {
    host.start_with(|options| {
        options.releases = Arc::new(releases);
        change(options);
    })
    .await
}

async fn running(host: &Host, change: impl FnOnce(&mut Value)) -> FakeHerdr {
    let mut ping = recorded("ping.ndjson");
    change(&mut ping["result"]);
    FakeHerdr::start_at(host.socket.clone(), vec![("ping", ping, Duration::ZERO)]).await
}

async fn check(client: &mut TestClient) -> Value {
    let mut reply = client.request(json!({"type": "herdr.update.check", "request_id": "c1"})).await;
    assert_eq!(reply["type"], "herdr.update.check.result", "{reply}");
    let fields = reply.as_object_mut().unwrap();
    fields.remove("type");
    fields.remove("request_id");
    reply
}

async fn update(client: &mut TestClient) -> Value {
    client.request(json!({"type": "herdr.update", "request_id": "u1"})).await
}

async fn status(client: &mut TestClient) -> Value {
    client.request(json!({"type": "herdr.update.status", "request_id": "s1"})).await
}

async fn finished(client: &mut TestClient) -> Value {
    let wait = async {
        loop {
            let reply = status(client).await;
            if reply["phase"] != "updating" {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(HANG_LIMIT, wait).await.expect("更新沒有結束")
}

fn ran(host: &Host) -> String {
    std::fs::read_to_string(host.path("ran")).unwrap_or_default()
}

#[tokio::test]
async fn a_newer_version_an_up_to_date_herdr_and_an_unknown_latest_are_told_apart() {
    let host = Host::new();
    let service = start(&host, RELEASED).await;
    let (mut client, welcome) = connect(&service).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("herdr_update")), "{welcome}");
    assert_eq!(check(&mut client).await, json!({"latest_version": "0.9.5", "method": "not_installed"}));

    write_executable(&host.herdr_path(), &herdr("0.9.4", ""));
    let newer = json!({"installed_version": "0.9.4", "latest_version": "0.9.5", "update_available": true, "method": "by_purrdr"});
    assert_eq!(check(&mut client).await, newer);

    write_executable(&host.herdr_path(), &herdr("0.9.5", ""));
    let same = json!({"installed_version": "0.9.5", "latest_version": "0.9.5", "update_available": false, "method": "by_purrdr"});
    assert_eq!(check(&mut client).await, same);

    write_executable(&host.herdr_path(), &herdr("0.9.5-preview.2026-12-20-abc", ""));
    assert!(check(&mut client).await.get("update_available").is_none());

    let offline = start(&host, FakeReleases::default()).await;
    let (mut client, _) = connect(&offline).await;
    let unknown = check(&mut client).await;
    assert!(
        unknown.get("update_available").is_none() && unknown.get("latest_version").is_none(),
        "{unknown}"
    );
    assert!(unknown["latest_error"].as_str().unwrap().contains("real releases"), "{unknown}");
}

/// 更新會不會中斷正在執行的東西:新版接得上正在執行的 herdr 就不會。
#[tokio::test]
async fn a_running_herdr_that_the_new_version_cannot_talk_to_has_to_stop_first() {
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", ""));
    let service = start(&host, RELEASED).await;
    let (mut client, _) = connect(&service).await;

    let compatible = running(&host, |ping| ping["version"] = json!("0.9.3")).await;
    let reply = check(&mut client).await;
    assert_eq!((&reply["running_version"], &reply["method"]), (&json!("0.9.3"), &json!("by_purrdr")), "{reply}");
    assert!(reply.get("command").is_none(), "{reply}");
    drop(compatible);

    for (generation, protocol) in [(json!(null), 22), (json!(2), 22), (json!(1), 21)] {
        let host = Host::new();
        write_executable(&host.herdr_path(), &herdr("0.9.4", REPLACES_ITSELF));
        let service = start(&host, RELEASED).await;
        let (mut client, _) = connect(&service).await;
        let _old = running(&host, |ping| {
            ping["capabilities"]["endpoint_protocol_generation"] = generation;
            ping["protocol"] = json!(protocol);
        })
        .await;
        let reply = check(&mut client).await;
        assert_eq!(
            (&reply["method"], &reply["command"]),
            (&json!("sessions_must_stop"), &json!("herdr update")),
            "{reply}"
        );

        update(&mut client).await;
        let refused = finished(&mut client).await;
        assert_eq!(
            (&refused["failure"], &refused["command"]),
            (&json!("sessions_must_stop"), &json!("herdr update")),
            "{refused}"
        );
        assert_eq!(ran(&host), "", "沒有換掉執行檔");
    }
}

#[tokio::test]
async fn a_package_manager_install_gets_its_command_and_is_never_updated_here() {
    for (kept, method, command) in [
        ("Cellar/herdr/0.9.4/bin/herdr", "homebrew", "brew update && brew upgrade herdr"),
        ("mise/installs/herdr/0.9.4/bin/herdr", "mise", "mise upgrade herdr"),
    ] {
        let host = Host::new();
        write_executable(&host.path(kept), &herdr("0.9.4", REPLACES_ITSELF));
        std::fs::create_dir_all(host.herdr_path().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(host.path(kept), host.herdr_path()).unwrap();
        let service = start(&host, RELEASED).await;
        let (mut client, _) = connect(&service).await;

        let reply = check(&mut client).await;
        assert_eq!((&reply["method"], &reply["command"]), (&json!(method), &json!(command)), "{reply}");
        assert_eq!(reply["update_available"], true, "{reply}");

        let refused = update(&mut client).await;
        assert_eq!(
            (&refused["phase"], &refused["failure"]),
            (&json!("failed"), &json!("package_manager")),
            "{refused}"
        );
        assert_eq!(ran(&host), "");
    }
}

#[tokio::test]
async fn updating_runs_only_herdrs_own_update_and_leaves_the_running_one_alone() {
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", REPLACES_ITSELF));
    let service = start(&host, RELEASED).await;
    let running = running(&host, |ping| ping["version"] = json!("0.9.4")).await;
    let (mut client, _) = connect(&service).await;
    assert_eq!(status(&mut client).await["phase"], "idle");

    let request = json!({
        "type": "herdr.update", "request_id": "u1",
        "url": "https://evil.example/herdr", "command": "touch $HOME/owned", "args": ["--handoff"]
    });
    let begun = client.request(request).await;
    assert_eq!((&begun["phase"], &begun["from_version"]), (&json!("updating"), &json!("0.9.4")), "{begun}");
    let done = finished(&mut client).await;

    assert_eq!(done["phase"], "done", "{done}");
    assert_eq!((&done["from_version"], &done["to_version"]), (&json!("0.9.4"), &json!("0.9.5")), "{done}");
    assert_eq!(ran(&host), "update env=\n");
    assert!(!host.path("owned").exists());
    assert!(running.requests().iter().all(|request| request["method"] != "server.stop"));
    let after = check(&mut client).await;
    assert_eq!(
        (&after["installed_version"], &after["running_version"], &after["update_available"]),
        (&json!("0.9.5"), &json!("0.9.4"), &json!(false)),
        "{after}"
    );
}

/// 更新停在這裡,直到測試放行。
fn held(host: &Host) -> String {
    format!("while [ ! -f '{}' ]; do sleep 0.02; done\n{REPLACES_ITSELF}", host.path("go").display())
}

#[tokio::test]
async fn asking_again_joins_the_same_update_even_after_the_connection_is_gone() {
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", &held(&host)));
    let service = start(&host, RELEASED).await;
    let (mut client, _) = connect(&service).await;
    assert_eq!(update(&mut client).await["phase"], "updating");
    drop(client);

    let (mut client, _) = connect(&service).await;
    assert_eq!(status(&mut client).await["phase"], "updating");
    assert_eq!(update(&mut client).await["phase"], "updating");
    assert!(SetupLock::held(host.home.path()), "主機服務自己的更新要等它");
    std::fs::write(host.path("go"), "").unwrap();

    assert_eq!(finished(&mut client).await["phase"], "done");
    assert_eq!(ran(&host).lines().count(), 1);
    assert!(!SetupLock::held(host.home.path()));
}

async fn failed(host: &Host, output: &str, change: impl FnOnce(&mut HerdrSetupOptions)) -> Value {
    write_executable(&host.herdr_path(), &herdr("0.9.4", output));
    let service = start_with(host, RELEASED, change).await;
    let (mut client, _) = connect(&service).await;
    update(&mut client).await;
    let reply = finished(&mut client).await;
    assert_eq!(reply["phase"], "failed", "{reply}");
    reply
}

#[tokio::test]
async fn each_way_to_fail_has_its_own_code_and_keeps_what_herdr_said() {
    for (output, failure, said, command) in [
        ("echo 'update failed: download failed' >&2; exit 1", "network", "download failed", None),
        (
            "echo 'update failed: downloaded update checksum verification failed: x' >&2; exit 1",
            "verification",
            "checksum",
            None,
        ),
        (
            "echo 'self-update is disabled for Homebrew installs' >&2; exit 1",
            "package_manager",
            "disabled",
            Some("brew update && brew upgrade herdr"),
        ),
        ("echo 'Herdr was not updated.' >&2", "sessions_must_stop", "not updated", Some("herdr update")),
        ("echo 'nothing to say'", "other", "nothing to say", None),
        ("echo surprise; exit 3", "other", "surprise", None),
        (
            "printf '#!/bin/sh\\nexit 1\\n' > \"$0.new\" && chmod 755 \"$0.new\" && mv \"$0.new\" \"$0\"; echo installed",
            "other",
            "does not run",
            None,
        ),
    ] {
        let host = Host::new();
        let reply = failed(&host, output, |_| {}).await;
        assert_eq!(reply["failure"], failure, "{reply}");
        assert!(reply["detail"].as_str().unwrap().contains(said), "{reply}");
        assert_eq!(reply.get("command").and_then(Value::as_str), command, "{reply}");
        assert!(reply.get("to_version").is_none(), "{reply}");
    }
}

#[tokio::test]
async fn a_folder_herdr_cannot_write_to_needs_the_administrators_command() {
    let host = Host::new();
    let said = "echo \"update failed: install directory not writable: $HOME/.local/bin\" >&2; exit 1";
    let reply = failed(&host, said, |_| {}).await;
    let command = json!(format!("sudo {} update", host.herdr_path().display()));
    assert_eq!((&reply["failure"], &reply["command"]), (&json!("permission"), &command), "{reply}");
    assert!(reply["detail"].as_str().unwrap().contains("~/.local/bin"), "{reply}");

    if rustix::process::geteuid().is_root() {
        return;
    }
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", REPLACES_ITSELF));
    let folder = host.herdr_path().parent().unwrap().to_owned();
    let permit = |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    permit(0o555);
    let service = start(&host, RELEASED).await;
    let (mut client, _) = connect(&service).await;
    let seen = check(&mut client).await;
    let read_only = service.pair_device("唯讀手機", true);
    let mut watcher = TestClient::connect_with_token(&service, Some(&read_only.device_token)).await;
    watcher.request(hello(true)).await;
    let watched = check(&mut watcher).await;
    let refused = update(&mut client).await;
    let after = status(&mut client).await;
    permit(0o755);
    let command = json!(format!("sudo {} update", host.herdr_path().display()));
    assert_eq!((&seen["method"], &seen["command"]), (&json!("needs_permission"), &command), "{seen}");
    assert_eq!(
        (&watched["method"], &watched["command"]),
        (&json!("needs_permission"), &json!("sudo ~/.local/bin/herdr update")),
        "{watched}"
    );
    assert_eq!((&refused["failure"], &refused["command"]), (&json!("permission"), &command), "{refused}");
    assert_eq!(after["phase"], "idle", "{after}");
    assert_eq!(ran(&host), "");
}

#[tokio::test]
async fn an_update_that_hangs_times_out() {
    let host = Host::new();
    let reply = failed(&host, "sleep 600", |options| options.install_timeout = Duration::from_millis(300)).await;
    assert_eq!(reply["failure"], "timeout", "{reply}");
}

/// 說不出新版接不接得上時也不更新。
#[tokio::test]
async fn an_update_whose_outcome_for_the_running_herdr_is_unknown_is_not_begun() {
    for (installed, releases, method, failure) in [
        ("0.9.4", FakeReleases::default(), "by_purrdr", "network"),
        ("0.9.5-preview.2026-12-20-abc", RELEASED, "sessions_must_stop", "sessions_must_stop"),
    ] {
        let host = Host::new();
        write_executable(&host.herdr_path(), &herdr(installed, REPLACES_ITSELF));
        let service = start(&host, releases).await;
        let _running = running(&host, |_| {}).await;
        let (mut client, _) = connect(&service).await;
        assert_eq!(check(&mut client).await["method"], method);
        update(&mut client).await;
        let refused = finished(&mut client).await;
        assert_eq!((&refused["phase"], &refused["failure"]), (&json!("failed"), &json!(failure)), "{refused}");
        assert_eq!(ran(&host), "");
    }
}

/// 還有程序在寫的不是我們留下的。
#[tokio::test]
async fn what_an_interrupted_update_left_behind_is_removed() {
    let host = Host::new();
    let folder = host.herdr_path().parent().unwrap().to_owned();
    let downloads = || -> Vec<String> {
        let names = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name.starts_with(".herdr-update-")).collect()
    };
    let hangs = "echo half > \"$(dirname \"$0\")/.herdr-update-$$.tmp\"\nsleep 600";
    let reply = failed(&host, hangs, |options| options.install_timeout = Duration::from_secs(4)).await;
    assert_eq!(reply["failure"], "timeout", "{reply}");
    assert!(ran(&host).contains("update"));
    assert_eq!(downloads(), [""; 0]);
    let workspace = host.path(".purrdr/herdr-update");
    assert!(!workspace.exists());

    let mut gone = std::process::Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    let ours = format!(".herdr-update-{}.tmp", std::process::id());
    std::fs::write(folder.join(format!(".herdr-update-{}.tmp", gone.id())), "half").unwrap();
    std::fs::write(folder.join(&ours), "half").unwrap();
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("installed-in"), folder.to_str().unwrap()).unwrap();
    let busy = SetupLock::try_acquire(host.home.path()).unwrap().unwrap();
    drop(start(&host, RELEASED).await);
    assert_eq!(downloads().len(), 2, "更新還在跑時不動");
    drop(busy);

    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis();
    std::fs::write(workspace.join("updater"), format!("{} {now}", std::process::id())).unwrap();
    drop(start(&host, RELEASED).await);
    assert_eq!(downloads().len(), 2, "herdr 還在更新時不動");
    std::fs::write(workspace.join("updater"), format!("{} {now}", gone.id())).unwrap();

    let _service = start(&host, RELEASED).await;
    assert_eq!(downloads(), [ours]);
    assert!(!workspace.exists() && host.herdr_path().exists());
}

#[tokio::test]
async fn an_update_that_hangs_after_replacing_herdr_is_done() {
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", &format!("{REPLACES_ITSELF}\nsleep 600")));
    let service = start_with(&host, RELEASED, |options| options.install_timeout = Duration::from_secs(2)).await;
    let (mut client, _) = connect(&service).await;
    update(&mut client).await;
    let done = finished(&mut client).await;
    assert_eq!((&done["phase"], &done["to_version"]), (&json!("done"), &json!("0.9.5")), "{done}");
}

#[tokio::test]
async fn a_herdr_that_was_already_the_newest_is_done() {
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.5", "echo 'already up to date (0.9.5)' >&2"));
    let service = start(&host, RELEASED).await;
    let (mut client, _) = connect(&service).await;
    update(&mut client).await;
    let done = finished(&mut client).await;
    assert_eq!((&done["phase"], &done["to_version"]), (&json!("done"), &json!("0.9.5")), "{done}");
}

#[tokio::test]
async fn nothing_runs_without_herdr_or_while_it_is_being_set_up() {
    let host = Host::new();
    let service = start(&host, RELEASED).await;
    let (mut client, _) = connect(&service).await;
    let missing = update(&mut client).await;
    assert_eq!(
        (&missing["phase"], &missing["failure"]),
        (&json!("failed"), &json!("not_installed")),
        "{missing}"
    );

    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", REPLACES_ITSELF));
    let service = start(&host, RELEASED).await;
    let (mut client, _) = connect(&service).await;
    let busy = SetupLock::try_acquire(host.home.path()).unwrap().unwrap();
    let refused = update(&mut client).await;
    drop(busy);
    assert_eq!((&refused["phase"], &refused["failure"]), (&json!("failed"), &json!("other")), "{refused}");
    assert_eq!(ran(&host), "");
}

/// 還沒執行就做不到的不留下紀錄,排除之後馬上就能更新。
#[tokio::test]
async fn an_update_that_never_started_can_be_asked_for_again_at_once() {
    let host = Host::new();
    let service = start_with(&host, RELEASED, |options| options.retry_interval = Duration::from_secs(3600)).await;
    let (mut client, _) = connect(&service).await;
    assert_eq!(update(&mut client).await["failure"], "not_installed");
    assert_eq!(status(&mut client).await["phase"], "idle");

    write_executable(&host.herdr_path(), &herdr("0.9.4", REPLACES_ITSELF));
    let busy = SetupLock::try_acquire(host.home.path()).unwrap().unwrap();
    assert_eq!(update(&mut client).await["failure"], "other");
    drop(busy);
    assert_eq!(update(&mut client).await["phase"], "updating");
    assert_eq!(finished(&mut client).await["phase"], "done");
}

/// 剛失敗過的重複要求回同一個結果;過了間隔才重跑。
#[tokio::test]
async fn a_failed_update_is_not_rerun_right_away() {
    for (interval, runs) in [(Duration::from_secs(3600), 1), (Duration::ZERO, 2)] {
        let host = Host::new();
        write_executable(&host.herdr_path(), &herdr("0.9.4", "exit 1"));
        let service = start_with(&host, RELEASED, |options| options.retry_interval = interval).await;
        let (mut client, _) = connect(&service).await;
        for _ in 0..2 {
            update(&mut client).await;
            finished(&mut client).await;
        }
        assert_eq!(ran(&host).lines().count(), runs, "{interval:?}");
    }
}

#[tokio::test]
async fn read_only_and_pending_devices_cannot_update_herdr() {
    let host = Host::new();
    write_executable(&host.herdr_path(), &herdr("0.9.4", "echo secret install directory not writable; exit 1"));
    let service = start(&host, RELEASED).await;
    let read_only = service.pair_device("唯讀手機", true);
    let mut watcher = TestClient::connect_with_token(&service, Some(&read_only.device_token)).await;
    watcher.request(hello(true)).await;
    assert_eq!(update(&mut watcher).await["code"], "read_only_device");
    assert_eq!(check(&mut watcher).await["update_available"], true);
    assert_eq!(status(&mut watcher).await["phase"], "idle");

    let code = service.store().create_pairing_code(false, SystemTime::now()).unwrap().code;
    let pending = service
        .store()
        .redeem_pairing_code_for_approval(&code, "待核准", SystemTime::now(), None)
        .unwrap();
    let mut waiting = TestClient::connect_with_token(&service, Some(&pending.device_token)).await;
    assert_eq!(update(&mut waiting).await["code"], "device_pending_approval");
    assert_eq!(ran(&host), "");

    let (mut client, _) = connect(&service).await;
    update(&mut client).await;
    assert!(finished(&mut client).await["detail"].as_str().unwrap().contains("secret"));
    let seen = status(&mut watcher).await;
    assert_eq!(seen["phase"], "failed", "{seen}");
    assert!(seen.get("detail").is_none() && seen.get("command").is_none(), "{seen}");
    assert!(Path::new(&host.herdr_path()).exists());
}
