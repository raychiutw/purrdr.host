//! 把中繼服務部署到使用者自己的 Cloudflare 帳號,更新與刪除它(ADR-0046)。
//! 步驟、命名與上傳的內容和手機 App 相同,所以兩邊部署的是同一個服務。每次都先看帳號裡實際有什麼再決定做什麼。

use std::sync::LazyLock;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::time::timeout;

use crate::capability::{Version, version};
use crate::cloudflare::{Cloudflare, CloudflareAccount, CloudflareAccountId, CloudflareError, CloudflarePermission, WebBody, WebRequest};

const SCRIPT: &str = "purrdr-relay";
const INDEX: &[u8] = include_bytes!("../relay-service/index.js");
const MANIFEST: &str = include_str!("../relay-service/manifest.json");

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// 新的 workers.dev 名稱被別人用走時換幾次。
const NAME_ATTEMPTS: usize = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: String,
    main_module: String,
    initial_metadata: Value,
    update_metadata: Value,
}

static BUNDLED: LazyLock<Manifest> = LazyLock::new(|| serde_json::from_str(MANIFEST).expect("sync-relay-service.sh 產生的 manifest.json"));

/// 這個套件會部署的中繼服務版本。
pub fn relay_service_version() -> &'static str {
    &BUNDLED.version
}

/// 正在做哪一步,給畫面顯示進度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelayDeployStep {
    CheckingToken,
    FindingAccount,
    /// 找出或建立帳號的 `workers.dev` 子網域,並看現在部署的是哪一版。
    PreparingAddress,
    Uploading,
    Publishing,
}

/// 怎麼部署;平常用 `RelayDeploy::default()`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayDeploy {
    /// 沒有指定而權杖看得到好幾個帳號時,先回 [`RelayDeployed::ChooseAccount`]。
    pub account: Option<CloudflareAccountId>,
    /// 上次部署到這個帳號的版本;問不到實際的版本時才用它。只在也指定了 `account` 時使用,否則不知道是哪個帳號的。
    pub known_version: Option<String>,
    /// 不是使用者要求的,例如背景的自動更新:沒有東西可以更新時不建立新的,回 [`CloudflareError::NotDeployed`];
    /// 問不到部署的是哪一版時也不重新公開它。
    pub is_automatic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelayDeployed {
    Done(RelayDeployment),
    /// 還沒做任何事;請使用者選一個,再以 [`RelayDeploy::account`] 重來。
    ChooseAccount(Vec<CloudflareAccount>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RelayDeployment {
    pub account: CloudflareAccountId,
    /// 中繼服務的位址(`https://…workers.dev`),交給 [`RelaySetupCode::new`](crate::RelaySetupCode::new)。
    pub address: String,
    /// 現在部署的版本。
    pub version: String,
    pub change: RelayServiceChange,
    /// Cloudflare 給這個權杖的識別碼,不是權杖本身。
    pub token_id: String,
    /// 權杖的到期時間,UTC 的 RFC 3339;沒有設時是空的。
    pub token_expires_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelayServiceChange {
    /// 上傳了這個套件帶的版本。
    Deployed,
    /// 本來就是這一版,沒有上傳。
    AlreadyCurrent,
    /// 部署的比這個套件帶的新,沒有動它;要更新的是這個程式。
    NewerDeployed,
}

/// 帳號裡現在的中繼服務。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RelayServiceStatus {
    /// 帳號的 `workers.dev` 子網域被刪掉時是空的:沒有人連得上,但服務還在,可以重新部署或刪除。
    pub address: Option<String>,
    /// 問不到時是空的,例如剛部署還沒生效。
    pub version: Option<String>,
    /// 用這個套件部署會換上更新的版本;版本不明時是空的。
    pub has_update: Option<bool>,
}

#[derive(Deserialize)]
struct Subdomain {
    subdomain: Option<String>,
}

#[derive(Deserialize)]
struct Script {
    id: String,
}

#[derive(Deserialize)]
struct Running {
    version: String,
}

/// `beta.2` 這種標記的一段;數字比文字舊(SemVer)。
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Label {
    Number(u64),
    Text(String),
}

/// 可以比較新舊的版本;看不懂時是空的。
fn age(text: &str) -> Option<(Version, Vec<Label>)> {
    let labels = text.split_once('-').map_or("", |(_, labels)| labels);
    let label = |label: &str| label.parse().map_or_else(|_| Label::Text(label.to_owned()), Label::Number);
    Some((version(text)?, labels.split('.').map(label).collect()))
}

/// 這個套件帶的版本和已經部署的比。看不懂的版本當成舊的。
fn compared(deployed: &str, bundled: &str) -> RelayServiceChange {
    match (age(deployed), age(bundled)) {
        _ if deployed == bundled => RelayServiceChange::AlreadyCurrent,
        (Some(deployed), Some(bundled)) if deployed > bundled => RelayServiceChange::NewerDeployed,
        _ => RelayServiceChange::Deployed,
    }
}

fn relay_host(subdomain: &str) -> String {
    format!("{SCRIPT}.{subdomain}.workers.dev")
}

fn json(content: String) -> Option<WebBody> {
    Some(WebBody {
        content_type: "application/json".to_owned(),
        content: content.into_bytes(),
    })
}

impl Cloudflare {
    /// 部署中繼服務,已經有的就更新;只會往新的版本更新,不知道部署的是哪一版時不蓋掉它,回 [`CloudflareError::VersionUnknown`]。中斷或結果不明之後可以直接重來:先看實際狀態,不會多建立一個。上次停在公開之前的,重來時會先公開,新的位址要幾分鐘才連得上,所以可能先回 [`CloudflareError::VersionUnknown`],過幾分鐘再重來就好。
    pub async fn deploy_relay(&self, how: &RelayDeploy, mut progress: impl FnMut(RelayDeployStep)) -> Result<RelayDeployed, CloudflareError> {
        progress(RelayDeployStep::CheckingToken);
        let token = self.check_token().await?;

        progress(RelayDeployStep::FindingAccount);
        let account = match &how.account {
            Some(account) => account.clone(),
            None => {
                let mut accounts = self.accounts().await?;
                if accounts.len() > 1 {
                    return Ok(RelayDeployed::ChooseAccount(accounts));
                }
                accounts.remove(0).id
            }
        };

        progress(RelayDeployStep::PreparingAddress);
        let is_deployed = self.has_relay(&account).await?;
        let subdomain = self.subdomain(&account).await?;
        if how.is_automatic && !(is_deployed && subdomain.is_some()) {
            return Err(CloudflareError::NotDeployed);
        }
        let host = relay_host(&match subdomain {
            Some(subdomain) => subdomain,
            None => self.create_subdomain(&account).await?,
        });
        let running = if is_deployed { self.running_version(&host).await } else { None };
        let mut is_published = running.is_some();
        let mut known = running.or_else(|| how.known_version.clone().filter(|_| is_deployed && how.account.is_some()));
        if is_deployed && known.is_none() {
            if how.is_automatic {
                return Err(CloudflareError::VersionUnknown);
            }
            progress(RelayDeployStep::Publishing);
            self.publish(&account).await?;
            is_published = true;
            known = Some(self.running_version(&host).await.ok_or(CloudflareError::VersionUnknown)?);
        }
        let change = known.as_deref().map_or(RelayServiceChange::Deployed, |known| compared(known, &BUNDLED.version));

        if change == RelayServiceChange::Deployed {
            progress(RelayDeployStep::Uploading);
            self.upload(&account, !is_deployed).await?;
        }
        if change == RelayServiceChange::Deployed || !is_published {
            progress(RelayDeployStep::Publishing);
            self.publish(&account).await?;
        }
        Ok(RelayDeployed::Done(RelayDeployment {
            account,
            address: format!("https://{host}"),
            version: known
                .filter(|_| change == RelayServiceChange::NewerDeployed)
                .unwrap_or_else(|| BUNDLED.version.clone()),
            change,
            token_id: token.id,
            token_expires_at: token.expires_at,
        }))
    }

    /// 帳號裡現在的中繼服務,不論是誰部署的;沒有時是空的。什麼都不改。
    pub async fn relay_service(&self, account: &CloudflareAccountId) -> Result<Option<RelayServiceStatus>, CloudflareError> {
        if !self.has_relay(account).await? {
            return Ok(None);
        }
        let host = self.subdomain(account).await?.map(|subdomain| relay_host(&subdomain));
        let version = match &host {
            Some(host) => self.running_version(host).await,
            None => None,
        };
        Ok(Some(RelayServiceStatus {
            address: host.map(|host| format!("https://{host}")),
            has_update: version
                .as_deref()
                .map(|version| compared(version, &BUNDLED.version) == RelayServiceChange::Deployed),
            version,
        }))
    }

    /// 從 Cloudflare 刪除中繼服務;本來就沒有也算成功。所有用它的主機與裝置都會連不上,所以要先問過使用者。
    pub async fn delete_relay(&self, account: &CloudflareAccountId) -> Result<(), CloudflareError> {
        match self.change("DELETE", &format!("{}?force=true", script_path(account)), None).await {
            Err(CloudflareError::Refused { status: 404, .. }) => Ok(()),
            result => result,
        }
    }

    async fn has_relay(&self, account: &CloudflareAccountId) -> Result<bool, CloudflareError> {
        let path = format!("/accounts/{}/workers/scripts", account.as_str());
        let scripts: Vec<Script> = self.read(&path, CloudflarePermission::WorkersScriptsEdit).await?;
        Ok(scripts.iter().any(|script| script.id == SCRIPT))
    }

    /// 帳號的 `workers.dev` 子網域;新帳號還沒有。
    async fn subdomain(&self, account: &CloudflareAccountId) -> Result<Option<String>, CloudflareError> {
        let found: Option<Subdomain> = match self.read_optional(&subdomain_path(account), CloudflarePermission::WorkersScriptsEdit).await {
            Err(CloudflareError::Refused { status: 404, .. }) => return Ok(None),
            found => found?,
        };
        let Some(name) = found.and_then(|found| found.subdomain).filter(|name| !name.is_empty()) else {
            return Ok(None);
        };
        let is_label = name.len() <= 63 && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        is_label.then_some(Some(name)).ok_or(CloudflareError::InvalidAnswer)
    }

    async fn create_subdomain(&self, account: &CloudflareAccountId) -> Result<String, CloudflareError> {
        let mut refused = CloudflareError::InvalidAnswer;
        for _ in 0..NAME_ATTEMPTS {
            let name = new_subdomain()?;
            match self.change("PUT", &subdomain_path(account), json(format!(r#"{{"subdomain":"{name}"}}"#))).await {
                Ok(()) => return Ok(name),
                Err(CloudflareError::Refused { status, code, message }) if status != 429 => {
                    refused = CloudflareError::Refused { status, code, message };
                }
                Err(error) => return Err(error),
            }
            if let Some(name) = self.subdomain(account).await? {
                return Ok(name);
            }
        }
        Err(refused)
    }

    /// 正在執行的中繼服務說的版本;不帶權杖,因為它不是 Cloudflare。
    async fn running_version(&self, host: &str) -> Option<String> {
        let request = WebRequest {
            method: "GET",
            host: host.to_owned(),
            path: "/version".to_owned(),
            token: None,
            body: None,
        };
        let answer = timeout(VERSION_TIMEOUT, self.send(request)).await.ok()?.ok()?;
        let running: Running = serde_json::from_slice(&answer.body).ok().filter(|_| answer.status == 200)?;
        let is_version = (1..=64).contains(&running.version.len()) && running.version.bytes().all(|byte| byte.is_ascii_graphic());
        is_version.then_some(running.version)
    }

    async fn publish(&self, account: &CloudflareAccountId) -> Result<(), CloudflareError> {
        let public = json(r#"{"enabled":true,"previews_enabled":false}"#.to_owned());
        self.change("POST", &format!("{}/subdomain", script_path(account)), public).await
    }

    async fn upload(&self, account: &CloudflareAccountId, is_first: bool) -> Result<(), CloudflareError> {
        let metadata = if is_first { &BUNDLED.initial_metadata } else { &BUNDLED.update_metadata };
        let (boundary, module) = (format!("purrdr-{}", random_name(24)?), &BUNDLED.main_module);
        let mut content =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\nContent-Type: application/json\r\n\r\n{metadata}\r\n").into_bytes();
        content.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{module}\"; filename=\"{module}\"\r\nContent-Type: application/javascript+module\r\n\r\n"
            )
            .as_bytes(),
        );
        content.extend_from_slice(INDEX);
        content.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let body = WebBody {
            content_type: format!("multipart/form-data; boundary={boundary}"),
            content,
        };
        self.change("PUT", &script_path(account), Some(body)).await
    }
}

fn script_path(account: &CloudflareAccountId) -> String {
    format!("/accounts/{}/workers/scripts/{SCRIPT}", account.as_str())
}

fn subdomain_path(account: &CloudflareAccountId) -> String {
    format!("/accounts/{}/workers/subdomain", account.as_str())
}

/// 和手機 App 一樣是 `purrdr-` 加 8 個小寫英數。
fn new_subdomain() -> Result<String, CloudflareError> {
    Ok(format!("purrdr-{}", random_name(8)?))
}

fn random_name(length: usize) -> Result<String, CloudflareError> {
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = vec![0; length];
    getrandom::fill(&mut bytes).map_err(|_| CloudflareError::Unreachable)?;
    Ok(bytes.into_iter().map(|byte| char::from(ALPHABET[usize::from(byte % 32)])).collect())
}

#[cfg(test)]
mod tests;
