use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::FutureExt;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::*;
use crate::cloudflare::{API, Web, WebAnswer, WebFailure};
use crate::connector::BoxFuture;

const TOKEN: &str = "cloudflare-api-token-value";
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

/// 一個帳號的 Cloudflare 與它執行的中繼服務;照收到的請求改變自己的狀態。
#[derive(Default)]
struct Account {
    /// 權杖的狀態;空的是 Cloudflare 不認得它。
    token: Option<&'static str>,
    accounts: Vec<(&'static str, &'static str)>,
    /// 少給的權限,這些路徑回 403。
    forbidden: Vec<&'static str>,
    subdomain: Option<String>,
    /// 前幾個新名稱都被別人用走了。
    taken: usize,
    /// 上傳過的中繼服務:版本,以及是不是對外公開。
    relay: Option<(String, bool)>,
    /// 剛部署還沒生效時問不到版本。
    is_slow_to_appear: bool,
    /// 這個方法的請求沒有得到回答;真的是那個請求已經做了。
    cut: Option<(&'static str, bool)>,
    /// 對這個方法回的錯誤。
    refuses: Option<(&'static str, u16, Value)>,
    asked: Vec<WebRequest>,
}

#[derive(Clone)]
struct FakeCloudflare(Arc<Mutex<Account>>);

impl FakeCloudflare {
    fn new() -> Self {
        FakeCloudflare(Arc::new(Mutex::new(Account {
            token: Some("active"),
            accounts: vec![(ACCOUNT, "Demo")],
            ..Account::default()
        })))
    }

    fn with_relay(version: &str) -> Self {
        let fake = FakeCloudflare::new();
        fake.state().subdomain = Some("purrdr-demo1234".to_owned());
        fake.state().relay = Some((version.to_owned(), true));
        fake
    }

    fn state(&self) -> MutexGuard<'_, Account> {
        self.0.lock().unwrap()
    }

    fn cloudflare(&self) -> Cloudflare {
        Cloudflare::with_web(TOKEN, Arc::new(self.clone())).unwrap()
    }

    async fn deploy(&self, how: &RelayDeploy) -> Result<RelayDeployed, CloudflareError> {
        self.cloudflare().deploy_relay(how, |_| {}).await
    }

    /// 改變帳號的請求,依序。
    fn changes(&self) -> Vec<String> {
        let state = self.state();
        let changes = state.asked.iter().filter(|request| request.method != "GET");
        changes.map(|request| format!("{} {}", request.method, request.path)).collect()
    }
}

impl Account {
    fn answer(&mut self, request: &WebRequest) -> (u16, Value) {
        let result = |result: Value| (200, json!({"success": true, "errors": [], "result": result}));
        let error = |status: u16, code: i64, message: &str| {
            (
                status,
                json!({"success": false, "errors": [{"code": code, "message": message}], "result": null}),
            )
        };
        if request.host != API {
            let address = self.subdomain.as_deref().map(relay_host);
            return match &self.relay {
                Some((version, true)) if !self.is_slow_to_appear && address.as_deref() == Some(&request.host) && request.path == "/version" => {
                    (200, json!({"version": version}))
                }
                _ => (404, json!("error code: 1042")),
            };
        }
        let Some(status) = self.token else {
            return error(401, 1000, "Invalid API Token");
        };
        if let Some((method, status, body)) = &self.refuses
            && *method == request.method
        {
            return (*status, body.clone());
        }
        if self.forbidden.iter().any(|part| format!("{} {}", request.method, request.path).contains(part)) {
            return error(403, 10000, "Authentication error");
        }
        let path = request.path.strip_prefix("/client/v4").unwrap();
        let within = path.strip_prefix(&format!("/accounts/{ACCOUNT}/workers")).unwrap_or(path);
        let body = request
            .body
            .as_ref()
            .map(|body| String::from_utf8(body.content.clone()).unwrap())
            .unwrap_or_default();
        match (request.method, within) {
            ("GET", "/user/tokens/verify") => result(json!({"id": "token-id", "status": status, "expires_on": "2027-03-01T00:00:00Z"})),
            ("GET", "/accounts?per_page=50") => result(self.accounts.iter().map(|(id, name)| json!({"id": id, "name": name})).collect()),
            ("GET", "/subdomain") => match &self.subdomain {
                Some(name) => result(json!({"subdomain": name})),
                None => error(404, 10007, "This account does not have a workers.dev subdomain"),
            },
            ("PUT", "/subdomain") if self.subdomain.is_some() => error(409, 10036, "Account already has an associated subdomain"),
            ("PUT", "/subdomain") if self.taken > 0 => {
                self.taken -= 1;
                error(409, 10032, "Subdomain is unavailable")
            }
            ("PUT", "/subdomain") => {
                let asked: Value = serde_json::from_str(&body).unwrap();
                self.subdomain = Some(asked["subdomain"].as_str().unwrap().to_owned());
                result(asked)
            }
            ("GET", "/scripts") => {
                let mut scripts = vec![json!({"id": "someone-elses-worker"})];
                scripts.extend(self.relay.iter().map(|_| json!({"id": "purrdr-relay"})));
                result(json!(scripts))
            }
            ("PUT", "/scripts/purrdr-relay") => {
                let creates_the_rooms = body.contains("\"migrations\"");
                if creates_the_rooms != self.relay.is_none() {
                    return error(400, 10074, "Cannot apply migration");
                }
                let is_public = self.relay.as_ref().is_some_and(|(_, is_public)| *is_public);
                self.relay = Some((relay_service_version().to_owned(), is_public));
                result(json!({"id": "purrdr-relay"}))
            }
            ("POST", "/scripts/purrdr-relay/subdomain") => {
                assert_eq!(body, r#"{"enabled":true,"previews_enabled":false}"#);
                self.relay.as_mut().unwrap().1 = true;
                result(json!({"enabled": true}))
            }
            ("DELETE", "/scripts/purrdr-relay?force=true") => match self.relay.take() {
                Some(_) => result(Value::Null),
                None => error(404, 10007, "This Worker does not exist on your account."),
            },
            other => panic!("沒有這個請求:{other:?}"),
        }
    }
}

impl Web for FakeCloudflare {
    fn send(&self, request: WebRequest) -> BoxFuture<'_, Result<WebAnswer, WebFailure>> {
        let mut state = self.state();
        assert_eq!(request.token.is_some(), request.host == API, "權杖只送給 Cloudflare:{request:?}");
        assert!(request.token.as_deref().is_none_or(|token| token == TOKEN));
        state.asked.push(request.clone());
        let cut = state.cut.take_if(|(method, _)| *method == request.method);
        let answer = (!matches!(cut, Some((_, false)))).then(|| state.answer(&request)).filter(|_| cut.is_none());
        let answer = answer.map(|(status, body)| WebAnswer {
            status,
            body: body.to_string().into_bytes(),
        });
        async move { answer.ok_or(WebFailure::NoAnswer) }.boxed()
    }
}

fn account() -> CloudflareAccountId {
    CloudflareAccountId::parse(ACCOUNT).unwrap()
}

fn done(deployed: Result<RelayDeployed, CloudflareError>) -> RelayDeployment {
    match deployed {
        Ok(RelayDeployed::Done(deployment)) => deployment,
        other => panic!("沒有部署好:{other:?}"),
    }
}

#[tokio::test]
async fn a_new_account_gets_a_relay_the_mobile_app_would_recognise() {
    let fake = FakeCloudflare::new();
    let mut steps = Vec::new();

    let deployment = done(fake.cloudflare().deploy_relay(&RelayDeploy::default(), |step| steps.push(step)).await);

    let subdomain = fake.state().subdomain.clone().unwrap();
    let random = subdomain.strip_prefix("purrdr-").unwrap();
    assert!(
        random.len() == 8 && random.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()),
        "{subdomain}"
    );
    assert_eq!(deployment.address, format!("https://purrdr-relay.{subdomain}.workers.dev"));
    assert_eq!((deployment.account, deployment.change), (account(), RelayServiceChange::Deployed));
    assert_eq!(deployment.version, relay_service_version());
    assert_eq!(
        (deployment.token_id.as_str(), deployment.token_expires_at.as_deref()),
        ("token-id", Some("2027-03-01T00:00:00Z"))
    );
    assert_eq!(fake.state().relay, Some((relay_service_version().to_owned(), true)));
    use RelayDeployStep::*;
    assert_eq!(steps, [CheckingToken, FindingAccount, PreparingAddress, Uploading, Publishing]);

    let state = fake.state();
    let upload = state.asked.iter().find(|request| request.path.ends_with("/scripts/purrdr-relay")).unwrap();
    let body = upload.body.as_ref().unwrap();
    let boundary = body.content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
    let text = String::from_utf8(body.content.clone()).unwrap();
    let parts: Vec<&str> = text.split(&format!("--{boundary}")).collect();
    assert_eq!((parts.len(), parts[0], parts[3]), (4, "", "--\r\n"));
    let content = |part: &str, header: &str| {
        let (headers, content) = part.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains(header), "{headers}");
        content.strip_suffix("\r\n").unwrap().to_owned()
    };
    let metadata: Value = serde_json::from_str(&content(parts[1], "name=\"metadata\"")).unwrap();
    assert_eq!(metadata["migrations"], json!({"new_tag": "v1", "new_sqlite_classes": ["Room"]}));
    assert_eq!(
        content(
            parts[2],
            "name=\"index.js\"; filename=\"index.js\"\r\nContent-Type: application/javascript+module"
        )
        .as_bytes(),
        INDEX
    );
}

#[tokio::test]
async fn a_relay_that_is_already_there_is_only_ever_replaced_by_a_newer_one() {
    for (deployed, expected, version) in [
        ("1.4.0", RelayServiceChange::Deployed, relay_service_version()),
        ("2.0.0-beta.1", RelayServiceChange::Deployed, relay_service_version()),
        ("2.0.0", RelayServiceChange::Deployed, relay_service_version()),
        (relay_service_version(), RelayServiceChange::AlreadyCurrent, relay_service_version()),
        ("99.0.0", RelayServiceChange::NewerDeployed, "99.0.0"),
    ] {
        let fake = FakeCloudflare::with_relay(deployed);
        let status = fake.cloudflare().relay_service(&account()).await.unwrap().unwrap();
        assert_eq!(status.version.as_deref(), Some(deployed));
        assert_eq!(status.has_update, Some(expected == RelayServiceChange::Deployed), "{deployed}");
        assert_eq!(fake.changes(), Vec::<String>::new());

        let deployment = done(fake.deploy(&RelayDeploy::default()).await);

        assert_eq!((deployment.change, deployment.version.as_str()), (expected, version), "{deployed}");
        assert_eq!(Some(deployment.address), status.address);
        assert_eq!(fake.changes().is_empty(), expected != RelayServiceChange::Deployed, "{deployed}");
        assert_eq!(fake.state().subdomain.as_deref(), Some("purrdr-demo1234"), "位址不變");
    }
}

#[tokio::test]
async fn a_version_that_cannot_be_asked_is_not_replaced_behind_the_users_back() {
    let fake = FakeCloudflare::with_relay("99.0.0");
    fake.state().is_slow_to_appear = true;
    let by_itself = RelayDeploy {
        account: Some(account()),
        is_automatic: true,
        ..RelayDeploy::default()
    };
    assert_eq!(fake.deploy(&by_itself).await, Err(CloudflareError::VersionUnknown));
    assert_eq!(fake.changes(), Vec::<String>::new());
    let status = fake.cloudflare().relay_service(&account()).await.unwrap().unwrap();
    assert_eq!((status.version, status.has_update), (None, None));

    let remembered = RelayDeploy {
        known_version: Some("99.0.0".to_owned()),
        ..by_itself
    };
    assert_eq!(done(fake.deploy(&remembered).await).change, RelayServiceChange::NewerDeployed);

    assert_eq!(fake.deploy(&RelayDeploy::default()).await, Err(CloudflareError::VersionUnknown));
    assert_eq!(fake.state().relay.as_ref().unwrap().0, "99.0.0", "使用者自己要更新也不用舊的蓋掉它");
}

#[tokio::test]
async fn a_relay_that_was_no_longer_public_is_published_before_its_version_is_compared() {
    for (deployed, expected) in [("1.4.0", RelayServiceChange::Deployed), ("99.0.0", RelayServiceChange::NewerDeployed)] {
        let fake = FakeCloudflare::with_relay(deployed);
        fake.state().relay.as_mut().unwrap().1 = false;
        assert_eq!(done(fake.deploy(&RelayDeploy::default()).await).change, expected, "{deployed}");
        assert!(fake.state().relay.as_ref().unwrap().1);
    }
}

#[test]
fn betas_of_the_same_version_are_told_apart() {
    use RelayServiceChange::{AlreadyCurrent, Deployed, NewerDeployed};
    for (deployed, bundled, expected) in [
        ("2.1.0-beta.2", "2.1.0-beta.1", NewerDeployed),
        ("2.1.0-beta.2", "2.1.0-beta.10", Deployed),
        ("2.1.0-beta.10", "2.1.0-beta.10", AlreadyCurrent),
        ("2.1.0", "2.1.0-beta.10", NewerDeployed),
        ("2.1.0-beta.10", "2.1.0", Deployed),
        ("not a version", "2.1.0", Deployed),
    ] {
        assert_eq!(compared(deployed, bundled), expected, "{deployed} {bundled}");
    }
}

#[tokio::test]
async fn an_automatic_update_never_brings_back_what_was_removed() {
    let by_itself = RelayDeploy {
        account: Some(account()),
        known_version: Some("1.4.0".to_owned()),
        is_automatic: true,
    };
    let removed = FakeCloudflare::with_relay("1.4.0");
    removed.state().relay = None;
    let without_address = FakeCloudflare::with_relay("1.4.0");
    without_address.state().subdomain = None;
    for fake in [&removed, &without_address] {
        assert_eq!(fake.deploy(&by_itself).await, Err(CloudflareError::NotDeployed));
        assert_eq!(fake.changes(), Vec::<String>::new());
    }

    let status = without_address.cloudflare().relay_service(&account()).await.unwrap().unwrap();
    assert_eq!((status.address, status.version, status.has_update), (None, None, None));
    done(without_address.deploy(&RelayDeploy::default()).await);
    assert!(without_address.state().subdomain.is_some());
}

#[tokio::test]
async fn being_refused_is_only_blamed_on_the_token_when_that_is_why() {
    let complaint = |code: i64| json!({"success": false, "errors": [{"code": code, "message": "No."}]});
    let lacks = CloudflareError::PermissionMissing(CloudflarePermission::WorkersScriptsEdit);
    let refused = |code, message: &str| CloudflareError::Refused {
        status: 403,
        code,
        message: message.to_owned(),
    };
    for (status, body, expected) in [
        (401, complaint(10000), lacks.clone()),
        (403, complaint(10000), lacks),
        (403, complaint(10034), refused(Some(10034), "No.")),
        (403, json!("<html>Attention Required!</html>"), refused(None, "")),
    ] {
        let fake = FakeCloudflare::new();
        fake.state().refuses = Some(("PUT", status, body));
        assert_eq!(fake.deploy(&RelayDeploy::default()).await, Err(expected), "{status}");
    }
    let fake = FakeCloudflare::with_relay("2.0.0");
    fake.state().token = None;
    assert_eq!(fake.cloudflare().delete_relay(&account()).await, Err(CloudflareError::TokenRejected));
}

#[tokio::test]
async fn starting_over_after_being_cut_off_does_not_create_anything_twice() {
    for (method, was_done) in [("PUT", false), ("PUT", true), ("POST", false), ("POST", true)] {
        for has_subdomain in [false, true] {
            let fake = FakeCloudflare::new();
            if has_subdomain {
                fake.state().subdomain = Some("purrdr-demo1234".to_owned());
            }
            fake.state().cut = Some((method, was_done));
            assert_eq!(
                fake.deploy(&RelayDeploy::default()).await,
                Err(CloudflareError::OutcomeUnknown),
                "{method} {was_done}"
            );
            let before = fake.state().subdomain.clone();

            let deployment = done(fake.deploy(&RelayDeploy::default()).await);

            assert_eq!(fake.state().relay, Some((relay_service_version().to_owned(), true)), "{method} {was_done}");
            let subdomain = fake.state().subdomain.clone();
            assert!(before.is_none() || before == subdomain, "沒有另外建立一個");
            assert_eq!(deployment.address, format!("https://{}", relay_host(&subdomain.unwrap())));
        }
    }
}

#[tokio::test]
async fn reading_that_fails_changes_nothing() {
    let fake = FakeCloudflare::new();
    fake.state().cut = Some(("GET", false));
    assert_eq!(fake.deploy(&RelayDeploy::default()).await, Err(CloudflareError::Unreachable));
    assert_eq!(fake.changes(), Vec::<String>::new());
}

#[tokio::test]
async fn a_name_someone_else_has_is_not_the_end() {
    let fake = FakeCloudflare::new();
    fake.state().taken = 2;
    done(fake.deploy(&RelayDeploy::default()).await);
    let asked = fake.state().asked.clone();
    let names: BTreeSet<Vec<u8>> = asked
        .into_iter()
        .filter(|request| request.method == "PUT" && request.path.ends_with("/subdomain"))
        .map(|request| request.body.unwrap().content)
        .collect();
    assert_eq!(names.len(), 3, "每次換一個名稱");

    let fake = FakeCloudflare::new();
    fake.state().taken = 9;
    let refused = fake.deploy(&RelayDeploy::default()).await.unwrap_err();
    assert!(matches!(refused, CloudflareError::Refused { status: 409, .. }), "{refused:?}");
    assert_eq!(fake.changes().len(), 3);
}

#[tokio::test]
async fn what_the_token_lacks_is_told_before_anything_is_created() {
    use CloudflarePermission::{AccountSettingsRead, WorkersScriptsEdit};
    for (forbidden, expected) in [
        ("GET /client/v4/accounts?", AccountSettingsRead),
        ("GET /client/v4/accounts/0123456789abcdef0123456789abcdef/workers", WorkersScriptsEdit),
        ("PUT ", WorkersScriptsEdit),
    ] {
        let fake = FakeCloudflare::new();
        fake.state().forbidden = vec![forbidden];
        assert_eq!(
            fake.deploy(&RelayDeploy::default()).await,
            Err(CloudflareError::PermissionMissing(expected)),
            "{forbidden}"
        );
        let state = fake.state();
        assert_eq!((&state.subdomain, &state.relay), (&None, &None));
    }

    let fake = FakeCloudflare::new();
    fake.state().accounts.clear();
    assert_eq!(fake.deploy(&RelayDeploy::default()).await, Err(CloudflareError::NoAccount));
    fake.state().token = Some("expired");
    assert_eq!(fake.deploy(&RelayDeploy::default()).await, Err(CloudflareError::TokenInactive));
    fake.state().token = None;
    assert_eq!(fake.deploy(&RelayDeploy::default()).await, Err(CloudflareError::TokenRejected));
    assert_eq!(fake.changes(), Vec::<String>::new());
}

#[tokio::test]
async fn with_several_accounts_the_user_chooses_one() {
    let fake = FakeCloudflare::new();
    fake.state().accounts.push(("fedcba9876543210fedcba9876543210", "Work"));
    let Ok(RelayDeployed::ChooseAccount(accounts)) = fake.deploy(&RelayDeploy::default()).await else {
        panic!("要先選帳號");
    };
    let names: Vec<_> = accounts.iter().map(|account| account.name.as_str()).collect();
    assert_eq!(names, ["Demo", "Work"]);
    assert_eq!(fake.changes(), Vec::<String>::new());

    let chosen = RelayDeploy {
        account: Some(accounts[0].id.clone()),
        ..RelayDeploy::default()
    };
    assert_eq!(done(fake.deploy(&chosen).await).account, account());
}

#[tokio::test]
async fn deleting_it_again_is_fine_and_an_unknown_outcome_is_said() {
    let fake = FakeCloudflare::with_relay("2.0.0");
    fake.state().cut = Some(("DELETE", true));
    assert_eq!(fake.cloudflare().delete_relay(&account()).await, Err(CloudflareError::OutcomeUnknown));
    assert_eq!(fake.cloudflare().relay_service(&account()).await, Ok(None));
    assert_eq!(fake.cloudflare().delete_relay(&account()).await, Ok(()));

    let fake = FakeCloudflare::with_relay("2.0.0");
    assert_eq!(fake.cloudflare().delete_relay(&account()).await, Ok(()));
    assert_eq!(fake.state().relay, None);
    fake.state().forbidden = vec!["DELETE"];
    let lacks = CloudflareError::PermissionMissing(CloudflarePermission::WorkersScriptsEdit);
    assert_eq!(fake.cloudflare().delete_relay(&account()).await, Err(lacks));
}

#[tokio::test]
async fn why_cloudflare_refused_is_passed_on_without_the_token() {
    let fake = FakeCloudflare::new();
    let body = json!({"success": false, "errors": [{"code": 10034, "message": format!("Verify your email.\u{1b} {TOKEN}")}]});
    fake.state().refuses = Some(("PUT", 400, body));
    let refused = fake.deploy(&RelayDeploy::default()).await.unwrap_err();
    let CloudflareError::Refused { status, code, message } = &refused else {
        panic!("{refused:?}");
    };
    assert_eq!((*status, *code, message.as_str()), (400, Some(10034), "Verify your email. …"));

    fake.state().refuses = Some(("PUT", 503, json!("<html>")));
    assert_eq!(
        fake.deploy(&RelayDeploy::default()).await,
        Err(CloudflareError::OutcomeUnknown),
        "伺服器出錯時可能做了一半"
    );
}

#[test]
fn a_token_is_cleaned_and_never_shown() {
    let fake = Arc::new(FakeCloudflare::new());
    let cloudflare = Cloudflare::with_web(&format!(" {TOKEN}\n"), fake.clone()).unwrap();
    assert_eq!(format!("{cloudflare:?}"), "Cloudflare { .. }");
    for text in ["", "  ", "two words", "換行\n"] {
        assert_eq!(Cloudflare::with_web(text, fake.clone()).err(), Some(CloudflareError::TokenRejected), "{text}");
    }
    for text in ["", "../user", "a/b", "a?b"] {
        assert_eq!(CloudflareAccountId::parse(text), None, "{text}");
    }
    assert_eq!(CloudflareAccountId::parse(account().as_str()), Some(account()));
}

#[test]
fn the_relay_that_comes_with_it_is_the_one_that_was_synced() {
    let record = include_str!("../../relay-service/VERSION");
    let recorded = |name: &str| record.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).unwrap();
    let sha256 = |content: &[u8]| Sha256::digest(content).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert_eq!(recorded("commit").len(), 40);
    assert_eq!(recorded("relay_version"), relay_service_version());
    assert_eq!(recorded("index_sha256"), sha256(INDEX));
    assert_eq!(recorded("manifest_sha256"), sha256(MANIFEST.as_bytes()));
}
