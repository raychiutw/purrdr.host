//! client 以 SSH 加入主機:假的 `ssh` 在本機執行遠端指令,接到行程內的主機服務;資料都在暫存資料夾。

use std::process::Command;
use std::time::Duration;

use crate::support;

use purrdr_host_service::running_service;
use purrdr_relay_client::{Client, ConnectionMethod, ConnectionStatus, Credentials, Error, SshDestination, SshJoin, SshSettings, TailscaleSignIns};
use support::fake_ssh::{ANOTHER_FINGERPRINT, FINGERPRINT};
use support::relay_host::{RelayHost, Way, within};
use support::{FakeHerdr, recorded};

async fn host() -> RelayHost {
    RelayHost::start(
        FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await,
    )
    .await
}

fn studio() -> SshDestination {
    SshDestination::parse("me@studio -p 2222").unwrap()
}

async fn join(client: &Client) -> Result<SshJoin, Error> {
    within(client.join_ssh(&studio(), "Laptop")).await
}

async fn joined(client: &Client) -> Credentials {
    match join(client).await.unwrap() {
        SshJoin::Joined(credentials) => credentials,
        other => panic!("沒有加入:{other:?}"),
    }
}

async fn works(client: &Client, credentials: &Credentials) {
    let connection = within(client.connect(credentials)).await.unwrap();
    assert!(!within(connection.chats()).await.unwrap().is_empty());
}

fn devices(host: &RelayHost) -> usize {
    let devices = host.service.store().devices().unwrap();
    let here = devices
        .into_iter()
        .filter(|device| device.revoked_at.is_none() && device.name.starts_with("Laptop"));
    here.count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_the_user_already_knows_is_joined_at_once() {
    let host = host().await;
    let client = host.client_over_ssh();

    let credentials = joined(&client).await;

    assert_eq!(credentials.method(), ConnectionMethod::Ssh);
    assert_eq!(credentials.ssh_destination(), Some(&studio()));
    let stored = Credentials::from_secret_string(&credentials.to_secret_string()).unwrap();
    works(&client, &stored).await;
    assert!(!host.ssh.known_hosts().exists(), "使用者已經有紀錄,不必另外記");

    within(client.revoke(&stored)).await.unwrap();
    assert_eq!(devices(&host), 0);
    assert_eq!(within(client.connect(&stored)).await.err(), Some(Error::DeviceRevoked));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_host_is_logged_in_to_only_after_its_fingerprint_is_confirmed() {
    let host = host().await;
    host.ssh.is_new_to_the_user();
    let client = host.client_over_ssh();

    let Ok(SshJoin::ConfirmHostKey(host_key)) = join(&client).await else {
        panic!("要先確認")
    };
    assert_eq!(
        (host_key.destination(), host_key.algorithm(), host_key.fingerprint()),
        (&studio(), "ssh-ed25519", FINGERPRINT)
    );
    assert_eq!((host.ssh.logins(), host.ssh.known_hosts().exists()), (0, false));

    within(client.trust_ssh_host_key(&host_key)).await.unwrap();
    let credentials = joined(&client).await;

    works(&client, &credentials).await;
    assert_eq!(host.ssh.read("user_known_hosts"), "", "不改使用者的紀錄");
    joined(&client).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_key_that_changed_is_always_refused() {
    let host = host().await;
    let client = host.client_over_ssh();
    let known_to_the_user = joined(&client).await;
    host.ssh.is_new_to_the_user();
    let Ok(SshJoin::ConfirmHostKey(host_key)) = join(&client).await else {
        panic!("要先確認")
    };
    within(client.trust_ssh_host_key(&host_key)).await.unwrap();
    let confirmed_in_purrdr = joined(&client).await;
    let logins = host.ssh.logins();

    host.ssh.changes_host_key();
    assert_eq!(join(&client).await.err(), Some(Error::SshHostKeyChanged), "Purrdr 記的不同");
    assert_eq!(within(client.connect(&confirmed_in_purrdr)).await.err(), Some(Error::SshHostKeyChanged));
    assert_eq!(within(client.trust_ssh_host_key(&host_key)).await.err(), Some(Error::SshHostKeyChanged));
    assert_eq!(within(client.connect(&known_to_the_user)).await.err(), Some(Error::SshHostKeyUnknown));

    host.ssh.write("user_known_hosts", &host.ssh.read("purrdr/known_hosts"));
    assert_eq!(join(&client).await.err(), Some(Error::SshHostKeyChanged), "使用者記的不同");
    assert_eq!(within(client.connect(&known_to_the_user)).await.err(), Some(Error::SshHostKeyChanged));
    assert_eq!(host.ssh.logins(), logins, "都沒有登入");
}

fn to(destination: &str) -> SshDestination {
    SshDestination::parse(destination).unwrap()
}

/// 使用者第一次加入時確認了指紋,Purrdr 記下金鑰。
async fn confirmed(client: &Client, destination: &SshDestination) {
    let Ok(SshJoin::ConfirmHostKey(host_key)) = within(client.join_ssh(destination, "Laptop")).await else {
        panic!("{destination} 要先確認")
    };
    within(client.trust_ssh_host_key(&host_key)).await.unwrap();
}

async fn has_to_be_confirmed(client: &Client, destination: &SshDestination) -> bool {
    matches!(within(client.join_ssh(destination, "Laptop")).await.unwrap(), SshJoin::ConfirmHostKey(_))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forgotten_host_is_confirmed_again_and_the_others_are_not() {
    let host = host().await;
    host.ssh.write("user_known_hosts", "nas ssh-ed25519 AAAA\n");
    let (client, settings) = (host.client_over_ssh(), host.ssh.settings());
    assert_eq!(within(settings.forget_host_key(&studio(), &[])).await, Ok(()), "還沒記過");
    assert!(host.ssh.processes().is_empty() && !host.ssh.known_hosts().exists());
    let another = to("lab");
    confirmed(&client, &studio()).await;
    confirmed(&client, &another).await;

    host.ssh.write("unreachable", "ssh: connect to host studio port 2222: Connection refused");
    within(settings.forget_host_key(&studio(), std::slice::from_ref(&another))).await.unwrap();
    within(settings.forget_host_key(&studio(), &[])).await.unwrap();
    host.ssh.remove("unreachable");

    assert!(!host.ssh.read("purrdr/known_hosts").contains("studio"));
    assert!(!has_to_be_confirmed(&client, &another).await);
    host.ssh.changes_host_key();
    assert!(has_to_be_confirmed(&client, &studio()).await, "主機重裝後不是「金鑰變了」");
    assert_eq!(host.ssh.read("user_known_hosts"), "nas ssh-ed25519 AAAA\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_is_forgotten_under_the_name_the_ssh_settings_give_it() {
    for config in ["host=192.0.2.7 port=2200", "host=192.0.2.7 port=22", "key_alias=lab"] {
        let host = host().await;
        host.ssh.is_new_to_the_user();
        host.ssh.is_configured(config);
        let client = host.client_over_ssh();
        confirmed(&client, &to("studio")).await;
        assert!(!host.ssh.read("purrdr/known_hosts").contains("studio"), "{config}");

        within(host.ssh.settings().forget_host_key(&to("studio"), &[])).await.unwrap();

        assert_eq!(host.ssh.read("purrdr/known_hosts"), "", "{config}");
        assert!(has_to_be_confirmed(&client, &to("studio")).await, "{config}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_another_destination_still_uses_is_kept() {
    let host = host().await;
    host.ssh.is_new_to_the_user();
    let client = host.client_over_ssh();
    confirmed(&client, &studio()).await;
    host.ssh.is_configured(r#"[ "$host" = shouted ] && host=STUDIO"#);
    let recorded = host.ssh.read("purrdr/known_hosts");
    let forget = async |still_used: &[&str]| {
        let still_used: Vec<_> = still_used.iter().map(|used| to(used)).collect();
        within(host.ssh.settings().forget_host_key(&studio(), &still_used)).await.unwrap();
        host.ssh.read("purrdr/known_hosts")
    };

    assert_eq!(forget(&["lab", "root@studio -p 2222"]).await, recorded);
    assert_eq!(forget(&["lab", "shouted -p 2222"]).await, recorded);
    assert_eq!(forget(&["lab", "me@studio"]).await, "", "別的埠是另一份紀錄");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_could_not_be_forgotten_says_so() {
    use std::os::unix::fs::PermissionsExt;

    let host = host().await;
    host.ssh.is_new_to_the_user();
    confirmed(&host.client_over_ssh(), &studio()).await;
    let recorded = host.ssh.read("purrdr/known_hosts");
    let forget = async |settings: SshSettings| within(settings.forget_host_key(&studio(), &[])).await;

    host.ssh
        .write("bad_config", "/home/me/.ssh/config: line 3: Bad configuration option: secret-detail");
    assert_eq!(forget(host.ssh.settings()).await, Err(Error::ConnectionFailed));
    host.ssh.remove("bad_config");
    host.ssh.is_configured(r#"[ "$host" = lab ] && refuse 'Bad configuration option'"#);
    let shared_with_lab = within(host.ssh.settings().forget_host_key(&studio(), &[to("lab")])).await;
    assert_eq!(shared_with_lab, Err(Error::ConnectionFailed), "看不出有沒有共用就不刪");
    assert_eq!(host.ssh.read("purrdr/known_hosts"), recorded);
    host.ssh.remove("config");
    let without_ssh = host.ssh.settings().with_program(host.ssh.path("nothing-here"));
    assert_eq!(forget(without_ssh).await, Err(Error::SshNotInstalled));
    let mode = |path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(host.ssh.path("purrdr"), 0o500);
    assert_eq!(forget(host.ssh.settings()).await, Err(Error::LocalFile));
    mode(host.ssh.path("purrdr"), 0o700);
    assert_eq!(host.ssh.read("purrdr/known_hosts"), recorded);

    host.ssh.write("purrdr/known_hosts", &format!("{recorded}lab ssh-ed25519 AAAA\n"));
    mode(host.ssh.known_hosts(), 0o644);
    assert_eq!(forget(host.ssh.settings()).await, Ok(()));
    assert_eq!(host.ssh.read("purrdr/known_hosts"), "lab ssh-ed25519 AAAA\n");
    let now = std::fs::metadata(host.ssh.known_hosts()).unwrap().permissions().mode();
    assert_eq!(now & 0o777, 0o600);
    assert_eq!(std::fs::read_dir(host.ssh.path("purrdr")).unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_swapped_while_the_user_is_confirming_is_not_trusted() {
    let host = host().await;
    host.ssh.is_new_to_the_user();
    let client = host.client_over_ssh();
    let Ok(SshJoin::ConfirmHostKey(host_key)) = join(&client).await else {
        panic!("要先確認")
    };

    host.ssh.changes_host_key();

    assert_eq!(within(client.trust_ssh_host_key(&host_key)).await.err(), Some(Error::SshHostKeyChanged));
    assert!(!host.ssh.known_hosts().exists());
    let Ok(SshJoin::ConfirmHostKey(now)) = join(&client).await else {
        panic!("要重新確認")
    };
    assert_eq!(now.fingerprint(), ANOTHER_FINGERPRINT);
    assert_eq!(host.ssh.logins(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_kind_of_key_for_a_known_host_counts_as_changed() {
    let host = host().await;
    host.ssh.is_new_to_the_user();
    host.ssh.write("other_kind_recorded", "");
    assert_eq!(join(&host.client_over_ssh()).await.err(), Some(Error::SshHostKeyChanged));
}

#[tokio::test(flavor = "multi_thread")]
async fn each_reason_it_did_not_work_is_told_apart() {
    let host = host().await;
    let client = host.client_over_ssh();
    for (stage, log, expected) in [
        (
            "refused",
            "me@studio: Permission denied (publickey,password,keyboard-interactive).",
            Error::SshPasswordRequired,
        ),
        ("refused", "me@studio: Permission denied (publickey).", Error::SshKeyRefused),
        (
            "refused",
            "Received disconnect from 192.0.2.1 port 22:2: Too many authentication failures",
            Error::SshKeyRefused,
        ),
        (
            "unreachable",
            "ssh: Could not resolve hostname studio: nodename nor servname provided, or not known",
            Error::SshUnreachable,
        ),
        ("unreachable", "ssh: connect to host studio port 22: Connection refused", Error::SshUnreachable),
        (
            "unreachable",
            "ssh: Could not resolve hostname studio.tail1234.ts.net: nodename nor servname provided, or not known",
            Error::TailscaleOffline,
        ),
        (
            "unreachable",
            "ssh: connect to host 100.101.102.103 port 22: Operation timed out",
            Error::TailscaleOffline,
        ),
        (
            "turned_away",
            "tailscale: tailnet policy does not permit you to SSH to this node secret-detail\n",
            Error::TailscaleNotAllowed,
        ),
        ("turned_away", "tailscale: failed to fetch next SSH action\n", Error::ConnectionFailed),
        ("unreachable", "Connection closed by UNKNOWN port 65535", Error::SshUnreachable),
        ("unreachable", "something nobody has seen secret-detail", Error::ConnectionFailed),
    ] {
        host.ssh.write(stage, log);
        let error = join(&client).await.unwrap_err();
        assert_eq!(error, expected, "{log}");
        assert!(!format!("{error} {error:?}").contains("secret-detail"));
        host.ssh.remove(stage);
    }

    running_service::remove(&host.service.state_path);
    assert_eq!(join(&client).await.err(), Some(Error::HostNotRunning));
    host.ssh.remove("home/.purrdr/host-service/bin/purrdr-host-service");
    assert_eq!(join(&client).await.err(), Some(Error::HostNotInstalled));

    let without_ssh = Client::with_ssh(None, SshSettings::new(host.ssh.known_hosts()).with_program(host.ssh.path("nothing-here")));
    assert_eq!(join(&without_ssh).await.err(), Some(Error::SshNotInstalled));
    assert_eq!(devices(&host), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_login_shell_prints_first_is_skipped() {
    let host = host().await;
    host.ssh.write("greeting", "Welcome to {studio}!\nLast login: Mon {\"not\": \"it\"} ");
    let client = host.client_over_ssh();
    works(&client, &joined(&client).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_windows_host_runs_the_host_service_through_powershell() {
    for uname in ["exit 1\n", "echo MINGW64_NT-10.0-26100\n"] {
        let host = host().await;
        host.ssh.is_windows(uname);
        let client = host.client_over_ssh();

        works(&client, &joined(&client).await).await;

        assert!(
            host.ssh
                .read("powershell")
                .contains(r"Join-Path $env:USERPROFILE '.purrdr\host-service\bin\purrdr-host-service.exe'")
        );
        let through_any_shell = |login: &&str| login.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"+/= .-".contains(&byte));
        let logins = host.ssh.read("logins");
        assert_eq!(
            logins
                .lines()
                .filter(|login| login.starts_with("powershell.exe "))
                .filter(through_any_shell)
                .count(),
            3,
            "{logins}"
        );

        host.ssh.remove("home/.purrdr/host-service/bin/purrdr-host-service");
        assert_eq!(join(&client).await.err(), Some(Error::HostNotInstalled));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_destination_is_never_an_option_and_secrets_stay_out_of_the_arguments() {
    let host = host().await;
    let client = host.client_over_ssh();
    let SshJoin::Joined(credentials) = within(client.join_ssh(&studio(), "Laptop of Someone")).await.unwrap() else {
        panic!("沒有加入")
    };
    works(&client, &credentials).await;

    let runs = host.ssh.read("runs");
    for run in runs.lines() {
        assert!(run.contains(" -p 2222 ") && run.contains(" -- me@studio "), "{run}");
        for option in [
            "BatchMode=yes",
            "ControlPath=none",
            "ClearAllForwardings=yes",
            "RemoteCommand=none",
            "PermitLocalCommand=no",
            "UpdateHostKeys=no",
        ] {
            assert!(run.contains(&format!(" -o {option} ")), "{option}:{run}");
        }
    }
    for secret in [credentials.device_token(), "Laptop of Someone"] {
        assert!(!runs.contains(secret), "{runs}");
    }
}

fn is_running(pid: &str) -> bool {
    Command::new("kill").args(["-0", pid]).output().unwrap().status.success()
}

async fn all_end(processes: Vec<String>) {
    within(async {
        for pid in processes {
            while is_running(&pid) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_program_is_left_behind() {
    let host = host().await;
    let connection = host.connect(Way::Ssh).await;
    assert!(!within(connection.chats()).await.unwrap().is_empty());
    drop(connection);
    all_end(host.ssh.processes()).await;

    host.ssh.remove("runs");
    host.ssh.write("stuck", "");
    let client = host.client_over_ssh();
    let destination = studio();
    let mut joining = Box::pin(client.join_ssh(&destination, "Laptop"));
    within(async {
        let both_started = async {
            while host.ssh.processes().len() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            _ = &mut joining => panic!("加入在 ssh 停住之前就結束了"),
            () = both_started => {}
        }
    })
    .await;
    drop(joining);
    all_end(host.ssh.processes()).await;
}

fn signing_in(host: &RelayHost) -> (Client, TailscaleSignIns) {
    let (settings, sign_ins) = host.ssh.settings().with_tailscale_sign_ins();
    (Client::with_ssh(None, settings), sign_ins)
}

/// 使用者看到登入頁,在瀏覽器登入完。
async fn sign_in(host: &RelayHost, sign_ins: &mut TailscaleSignIns) {
    let asked = within(host.ssh.sign_in(sign_ins)).await;
    assert_eq!(asked.destination(), &studio());
    assert!(!format!("{asked:?} {sign_ins:?}").contains("l1a2b3c4d5"));
}

#[tokio::test(flavor = "multi_thread")]
async fn joining_and_connecting_go_on_by_themselves_after_a_tailscale_sign_in() {
    let host = host().await;
    host.ssh.wants_a_tailscale_sign_in();
    let (client, mut sign_ins) = signing_in(&host);

    let (credentials, ()) = tokio::join!(joined(&client), sign_in(&host, &mut sign_ins));
    assert_eq!(devices(&host), 1);
    let runs = host.ssh.processes().len();

    host.ssh.remove("signed_in");
    let (connection, ()) = tokio::join!(within(client.connect(&credentials)), sign_in(&host, &mut sign_ins));
    assert!(!within(connection.unwrap().chats()).await.unwrap().is_empty());
    assert_eq!(host.ssh.processes().len(), runs + 1, "同一次 ssh 繼續,沒有重新開始");

    host.ssh.remove("signed_in");
    let (revoked, ()) = tokio::join!(within(client.revoke(&credentials)), sign_in(&host, &mut sign_ins));
    assert_eq!((revoked, devices(&host)), (Ok(()), 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tailscale_sign_in_can_be_given_up_at_any_time() {
    let host = host().await;
    let (client, mut sign_ins) = signing_in(&host);
    let credentials = joined(&client).await;
    host.ssh.wants_a_tailscale_sign_in();

    let dismiss = async |sign_ins: &mut TailscaleSignIns| drop(within(sign_ins.next()).await.unwrap());
    let (joining, ()) = tokio::join!(join(&client), dismiss(&mut sign_ins));
    assert_eq!(joining.err(), Some(Error::TailscaleSignInRequired));
    let (connecting, ()) = tokio::join!(within(client.connect(&credentials)), dismiss(&mut sign_ins));
    assert_eq!(connecting.err(), Some(Error::TailscaleSignInRequired));

    host.ssh.wants_a_tailscale_sign_in_only_for("ssh-pair");
    let destination = studio();
    let mut joining = Box::pin(client.join_ssh(&destination, "Laptop of Someone"));
    let asked = tokio::select! {
        _ = &mut joining => panic!("還沒登入就結束了"),
        asked = within(sign_ins.next()) => asked.unwrap(),
    };
    drop(joining);
    within(asked.over()).await;
    all_end(host.ssh.processes()).await;
    assert_eq!(devices(&host), 1);

    drop(sign_ins);
    assert_eq!(join(&client).await.err(), Some(Error::TailscaleSignInRequired), "沒有人處理");
    assert_eq!(join(&host.client_over_ssh()).await.err(), Some(Error::TailscaleSignInRequired), "沒有設定");
    all_end(host.ssh.processes()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fingerprint_is_confirmed_before_any_tailscale_sign_in() {
    let host = host().await;
    host.ssh.is_new_to_the_user();
    host.ssh.wants_a_tailscale_sign_in();
    let (client, mut sign_ins) = signing_in(&host);
    let Ok(SshJoin::ConfirmHostKey(host_key)) = join(&client).await else {
        panic!("要先確認")
    };

    within(client.trust_ssh_host_key(&host_key)).await.unwrap();
    assert_eq!(host.ssh.logins(), 0);
    let (credentials, ()) = tokio::join!(joined(&client), sign_in(&host, &mut sign_ins));

    host.ssh.changes_host_key();
    host.ssh.remove("signed_in");
    assert_eq!(join(&client).await.err(), Some(Error::SshHostKeyChanged));
    assert_eq!(within(client.connect(&credentials)).await.err(), Some(Error::SshHostKeyChanged));
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnecting_asks_for_a_tailscale_sign_in_and_stops_when_it_is_given_up() {
    let host = host().await;
    let (client, mut sign_ins) = signing_in(&host);
    let credentials = joined(&client).await;
    let connection = within(client.connect(&credentials)).await.unwrap();
    let mut status = connection.status();
    host.ssh.wants_a_tailscale_sign_in();

    host.ssh.is_cut_off();
    sign_in(&host, &mut sign_ins).await;
    assert!(!within(connection.chats()).await.unwrap().is_empty());

    host.ssh.remove("signed_in");
    host.ssh.is_cut_off();
    drop(within(sign_ins.next()).await.unwrap());
    within(async { while status.next().await != Some(ConnectionStatus::Ended(Error::TailscaleSignInRequired)) {} }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn other_banners_are_not_sign_in_pages() {
    let host = host().await;
    host.ssh.write(
        "banner",
        "Authorized use only: https://example.com/a/x https://login.tailscale.com.example.com/a/x http://login.tailscale.com/a/x\n",
    );
    let (client, _sign_ins) = signing_in(&host);
    joined(&client).await;
}

/// 拒絕時 Tailscale 只說理由,不說登入過了;說了之後才被拒絕,是主機自己的 SSH 不接受金鑰。
#[tokio::test(flavor = "multi_thread")]
async fn being_turned_away_after_signing_in_is_told_from_the_key_being_refused() {
    for (says_signed_in, expected) in [(false, Error::TailscaleNotAllowed), (true, Error::SshKeyRefused)] {
        let host = host().await;
        host.ssh.wants_a_tailscale_sign_in();
        if !says_signed_in {
            host.ssh.write("silent", "");
        }
        host.ssh.write("turned_away", "You may not use this machine.\n");
        let (client, mut sign_ins) = signing_in(&host);
        let (joining, ()) = tokio::join!(join(&client), sign_in(&host, &mut sign_ins));
        assert_eq!(joining.err(), Some(expected));
    }
}
