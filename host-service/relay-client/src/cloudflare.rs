//! 使用者自己的 Cloudflare 帳號:送請求、確認權杖、分出失敗的原因。權杖只會放在送給 [`API`] 的請求裡。

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::time::timeout;

use crate::connector::BoxFuture;
use crate::https::Https;

pub(crate) const API: &str = "api.cloudflare.com";
/// 建立權杖的網頁,需要的權限已經勾好:`Workers Scripts: Edit` 與 `Account Settings: Read`。
pub const CLOUDFLARE_TOKEN_PAGE: &str = "https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys=%5B%7B%22key%22%3A%22workers_scripts%22%2C%22type%22%3A%22edit%22%7D%2C%7B%22key%22%3A%22account_settings%22%2C%22type%22%3A%22read%22%7D%5D&name=Purrdr";

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
/// 帳號裡的 Worker 很多時清單會很長。
pub(crate) const ANSWER_LIMIT: usize = 8 << 20;
/// 帳號還沒驗證 email 的錯誤碼。
const EMAIL_NOT_VERIFIED: i64 = 10034;

/// 給 Cloudflare 或中繼服務的一個請求。`Debug` 不印權杖與本文。
#[derive(Clone, PartialEq, Eq)]
pub struct WebRequest {
    pub method: &'static str,
    pub host: String,
    pub path: String,
    pub token: Option<String>,
    pub body: Option<WebBody>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct WebBody {
    pub content_type: String,
    pub content: Vec<u8>,
}

impl std::fmt::Debug for WebRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "WebRequest({} {}{})", self.method, self.host, self.path)
    }
}

/// 收到的回應,不論狀態碼。`Debug` 不印本文。
#[derive(Clone, PartialEq, Eq)]
pub struct WebAnswer {
    pub status: u16,
    pub body: Vec<u8>,
}

impl std::fmt::Debug for WebAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "WebAnswer({})", self.status)
    }
}

/// 沒有收到回應。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebFailure {
    /// 確定沒有送出。
    NotSent,
    /// 可能送到了。
    NoAnswer,
}

/// 對外的 HTTPS,只信任套件內建的公開 CA 清單;電腦上自行加入的 CA 不算。
pub trait Web: Send + Sync {
    fn send(&self, request: WebRequest) -> BoxFuture<'_, Result<WebAnswer, WebFailure>>;
}

/// 建立權杖時要給的權限,名稱和 Cloudflare 網頁上的相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloudflarePermission {
    /// `Workers Scripts: Edit`。
    WorkersScriptsEdit,
    /// `Account Settings: Read`。
    AccountSettingsRead,
}

/// Cloudflare 的操作沒有完成的原因;都不含權杖。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloudflareError {
    /// Cloudflare 不認得這個權杖。
    TokenRejected,
    /// 權杖過期或被停用。
    TokenInactive,
    /// 權杖少了這項權限,或沒有給到這個帳號。
    PermissionMissing(CloudflarePermission),
    /// 權杖看不到任何帳號:多半是少了 [`CloudflarePermission::AccountSettingsRead`],或建立時沒有選帳號。
    NoAccount,
    /// 帳號裡沒有中繼服務,或它已經沒有位址;自動更新不重新建立。
    NotDeployed,
    /// 不知道已經部署的是哪一版,所以沒有蓋掉它。剛公開的位址要幾分鐘才生效,可以晚點再試;一直問不到時,使用者可以刪除之後重新部署。
    VersionUnknown,
    /// 連不上 Cloudflare,什麼都沒改。
    Unreachable,
    /// 要求送出了,不知道有沒有做成。重做一次是安全的:會先看實際狀態。
    OutcomeUnknown,
    /// Cloudflare 拒絕,例如帳號還沒驗證 email。`message` 是它的說明,用英文。
    Refused { status: u16, code: Option<i64>, message: String },
    /// 看不懂 Cloudflare 的回應。
    InvalidAnswer,
}

impl std::fmt::Display for CloudflareError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CloudflareError::TokenRejected => formatter.write_str("Cloudflare did not accept the API token"),
            CloudflareError::TokenInactive => formatter.write_str("the Cloudflare API token has expired or was disabled"),
            CloudflareError::PermissionMissing(CloudflarePermission::WorkersScriptsEdit) => {
                formatter.write_str("the Cloudflare API token needs the permission Workers Scripts: Edit")
            }
            CloudflareError::PermissionMissing(CloudflarePermission::AccountSettingsRead) => {
                formatter.write_str("the Cloudflare API token needs the permission Account Settings: Read")
            }
            CloudflareError::NoAccount => {
                formatter.write_str("the Cloudflare API token cannot see any account; it needs the permission Account Settings: Read and at least one account")
            }
            CloudflareError::NotDeployed => formatter.write_str("there is no relay service to update"),
            CloudflareError::VersionUnknown => {
                formatter.write_str("the version of the deployed relay service is unknown, so it was not replaced; wait a few minutes and try again")
            }
            CloudflareError::Unreachable => formatter.write_str("could not reach Cloudflare"),
            CloudflareError::OutcomeUnknown => formatter.write_str("Cloudflare did not confirm the change; it is safe to try again"),
            CloudflareError::Refused { status, message, .. } => write!(formatter, "Cloudflare refused ({status}): {message}"),
            CloudflareError::InvalidAnswer => formatter.write_str("could not understand the answer from Cloudflare"),
        }
    }
}

impl std::error::Error for CloudflareError {}

/// 帳號的識別碼,只能由 [`Cloudflare::accounts`] 或存過的文字得到。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CloudflareAccountId(String);

impl CloudflareAccountId {
    /// 之前以 [`CloudflareAccountId::as_str`] 存下的;不是識別碼的樣子時是空的。
    pub fn parse(text: &str) -> Option<Self> {
        let is_id = (1..=64).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphanumeric());
        is_id.then(|| CloudflareAccountId(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CloudflareAccount {
    pub id: CloudflareAccountId,
    pub name: String,
}

/// 確認過可以用的權杖。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CloudflareToken {
    /// Cloudflare 給這個權杖的識別碼,不是權杖本身。
    pub id: String,
    /// UTC 的 RFC 3339;沒有設到期日時是空的。
    pub expires_at: Option<String>,
}

/// 以使用者的 API 權杖操作他自己的 Cloudflare 帳號。不存權杖;`Debug` 不印它。
#[derive(Clone)]
pub struct Cloudflare {
    web: Arc<dyn Web>,
    token: String,
}

impl std::fmt::Debug for Cloudflare {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Cloudflare").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: Option<bool>,
    #[serde(default)]
    errors: Option<Vec<Complaint>>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct Complaint {
    code: Option<i64>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct VerifiedToken {
    id: String,
    status: String,
    expires_on: Option<String>,
}

#[derive(Deserialize)]
struct ListedAccount {
    id: String,
    name: String,
}

impl Cloudflare {
    /// `token` 前後的空白會去掉;不可能是權杖的文字是 [`CloudflareError::TokenRejected`]。
    pub fn new(token: &str) -> Result<Self, CloudflareError> {
        Cloudflare::over(token, Arc::new(Https::default()))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_web(token: &str, web: Arc<dyn Web>) -> Result<Self, CloudflareError> {
        Cloudflare::over(token, web)
    }

    fn over(token: &str, web: Arc<dyn Web>) -> Result<Self, CloudflareError> {
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(CloudflareError::TokenRejected);
        }
        Ok(Cloudflare { web, token: token.to_owned() })
    }

    /// 權杖還能不能用、什麼時候到期。看不出有哪些權限;少了哪一項由實際的操作說。
    pub async fn check_token(&self) -> Result<CloudflareToken, CloudflareError> {
        let answer = self.call("GET", "/user/tokens/verify", None).await.map_err(|_| CloudflareError::Unreachable)?;
        let verified: Option<VerifiedToken> = match self.result(&answer) {
            Err(
                CloudflareError::Refused { status: 401, .. }
                | CloudflareError::Refused {
                    status: 400 | 403,
                    code: Some(_),
                    ..
                },
            ) => {
                return Err(CloudflareError::TokenRejected);
            }
            verified => verified?,
        };
        let verified = verified.ok_or(CloudflareError::InvalidAnswer)?;
        if verified.status != "active" {
            return Err(CloudflareError::TokenInactive);
        }
        Ok(CloudflareToken {
            id: verified.id,
            expires_at: verified.expires_on,
        })
    }

    /// 權杖看得到的帳號;一個都沒有是 [`CloudflareError::NoAccount`]。
    pub async fn accounts(&self) -> Result<Vec<CloudflareAccount>, CloudflareError> {
        let listed: Vec<ListedAccount> = self.read("/accounts?per_page=50", CloudflarePermission::AccountSettingsRead).await?;
        if listed.is_empty() {
            return Err(CloudflareError::NoAccount);
        }
        let accounts = listed.into_iter().map(|account| {
            Some(CloudflareAccount {
                id: CloudflareAccountId::parse(&account.id)?,
                name: account.name,
            })
        });
        accounts.collect::<Option<_>>().ok_or(CloudflareError::InvalidAnswer)
    }

    pub(crate) async fn read<T: DeserializeOwned>(&self, path: &str, needs: CloudflarePermission) -> Result<T, CloudflareError> {
        self.read_optional(path, needs).await?.ok_or(CloudflareError::InvalidAnswer)
    }

    pub(crate) async fn read_optional<T: DeserializeOwned>(&self, path: &str, needs: CloudflarePermission) -> Result<Option<T>, CloudflareError> {
        let answer = self.call("GET", path, None).await.map_err(|_| CloudflareError::Unreachable)?;
        match self.result(&answer) {
            Err(error) => Err(self.explained(error, needs).await),
            result => result,
        }
    }

    /// 會改變帳號的請求。
    pub(crate) async fn change(&self, method: &'static str, path: &str, body: Option<WebBody>) -> Result<(), CloudflareError> {
        let answer = self.call(method, path, body).await.map_err(|failure| match failure {
            WebFailure::NotSent => CloudflareError::Unreachable,
            WebFailure::NoAnswer => CloudflareError::OutcomeUnknown,
        })?;
        match self.result::<IgnoredAny>(&answer) {
            Err(CloudflareError::Refused { status: 500.., .. }) => Err(CloudflareError::OutcomeUnknown),
            Err(error) => Err(self.explained(error, CloudflarePermission::WorkersScriptsEdit).await),
            Ok(_) => Ok(()),
        }
    }

    /// 被拒是不是因為權限。沒有 Cloudflare 錯誤碼的 403 是它前面的防火牆擋的;401 再問一次權杖本身,才知道是權杖還是權限。
    async fn explained(&self, error: CloudflareError, needs: CloudflarePermission) -> CloudflareError {
        match error {
            CloudflareError::Refused {
                status: 403, code: Some(code), ..
            } if code != EMAIL_NOT_VERIFIED => CloudflareError::PermissionMissing(needs),
            CloudflareError::Refused { status: 401, .. } => match self.check_token().await {
                Ok(_) => CloudflareError::PermissionMissing(needs),
                Err(error) => error,
            },
            error => error,
        }
    }

    async fn call(&self, method: &'static str, path: &str, body: Option<WebBody>) -> Result<WebAnswer, WebFailure> {
        self.send(WebRequest {
            method,
            host: API.to_owned(),
            path: format!("/client/v4{path}"),
            token: Some(self.token.clone()),
            body,
        })
        .await
    }

    pub(crate) async fn send(&self, request: WebRequest) -> Result<WebAnswer, WebFailure> {
        timeout(ANSWER_TIMEOUT, self.web.send(request)).await.unwrap_or(Err(WebFailure::NoAnswer))
    }

    fn result<T: DeserializeOwned>(&self, answer: &WebAnswer) -> Result<Option<T>, CloudflareError> {
        let envelope = serde_json::from_slice::<Envelope<T>>(&answer.body);
        if (200..300).contains(&answer.status) {
            let envelope = envelope.map_err(|_| CloudflareError::InvalidAnswer)?;
            if envelope.success != Some(false) {
                return Ok(envelope.result);
            }
            return Err(self.refused(answer, envelope.errors));
        }
        let complaints = serde_json::from_slice::<Envelope<IgnoredAny>>(&answer.body);
        Err(self.refused(answer, complaints.ok().and_then(|envelope| envelope.errors)))
    }

    fn refused(&self, answer: &WebAnswer, complaints: Option<Vec<Complaint>>) -> CloudflareError {
        let first = complaints.and_then(|complaints| complaints.into_iter().next());
        let (code, message) = first.map_or((None, None), |first| (first.code, first.message));
        let message = message.unwrap_or_default().replace(&self.token, "…");
        CloudflareError::Refused {
            status: answer.status,
            code,
            message: message.chars().filter(|character| !character.is_control()).collect(),
        }
    }
}
