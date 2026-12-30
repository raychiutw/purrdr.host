//! 連線配對與裝置權杖(GLOSSARY)的保存處：`devices.json`,只存配對碼與權杖的 SHA-256。
//!
//! 主機服務與管理指令(另一個行程)共用這個檔案，每次讀寫都先鎖 `devices.lock`。

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use purrdr_relay_wire::https_pairing::AddressBinding;
use purrdr_relay_wire::pairing_code::{Commitment, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::audit_log::AuditLog;
use crate::connection_transport::ConnectionTransport;
use crate::text_format::hex;

/// 配對碼的有效時間。
pub const PAIRING_CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// 新裝置等核准的有效時間(#205):超過就作廢，權杖立即失效。
pub const APPROVAL_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// 經 HTTPS 配對時,主機回了亂數之後等新裝置揭露的上限(ADR-0043)。
const HTTPS_REVEAL_LIFETIME: Duration = Duration::from_secs(30);

/// 已作廢／被拒絕的裝置紀錄保留多久(之後清掉)。這段期間用它的權杖查狀態仍回拒絕／作廢。
const ENDED_APPROVAL_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// 驗證碼位數。
const VERIFICATION_CODE_DIGITS: usize = 6;

/// 同一筆待核准的驗證碼累計猜錯這麼多次，這筆待核准就作廢(防暴力猜 6 位數)。
pub const MAX_FAILED_APPROVAL_CODE_ATTEMPTS: u32 = 5;

/// 連續猜錯這麼多次後，所有尚未使用的配對碼作廢。
pub const MAX_FAILED_PAIRING_ATTEMPTS: u32 = 5;

/// 終端機配對畫面(`purrdr pair --wait`)的心跳逾時:超過沒更新就當行程已不在,它發的碼與待核准作廢。
pub const TERMINAL_SESSION_LIVENESS: Duration = Duration::from_secs(10);

/// 配對碼字元：去掉容易看錯的 0、1、I、O。
const PAIRING_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PAIRING_CODE_LENGTH: usize = 8;
const DEVICE_TOKEN_PREFIX: &str = "purrdr_dt_";

/// 裝置權杖的核准狀態(#205)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    /// 等已核准的裝置核准;權杖只能查詢自己的核准狀態。
    Pending,
    /// 已核准(舊版留下的裝置沒有這個欄位，一律視為已核准)。
    #[default]
    Approved,
    /// 被拒絕;權杖立即失效。
    Denied,
    /// 超過 [`APPROVAL_LIFETIME`] 沒人核准;權杖立即失效。
    Expired,
}

/// 已配對的裝置(不含權杖)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub device_id: String,
    pub name: String,
    pub read_only: bool,
    pub paired_at: SystemTime,
    pub last_connected_at: Option<SystemTime>,
    pub revoked_at: Option<SystemTime>,
    /// 核准狀態;待核准超過期限時已讀成 `Expired`(依呼叫端給的時間，不依檔案裡的值)。
    pub approval: Approval,
    /// 待核准時的驗證碼(核准／拒絕／作廢後清掉)。
    pub verification_code: Option<String>,
    /// 待核准的作廢時間。
    pub approval_expires_at: Option<SystemTime>,
    pub authorized_transport: Option<ConnectionTransport>,
}

impl Device {
    pub fn approval_id(&self) -> &str {
        &self.device_id
    }
}

/// 配對指令產生的配對碼;明文只在這裡出現一次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingCode {
    /// 顯示用格式 `XXXX-XXXX`。
    pub code: String,
    pub read_only: bool,
    pub expires_at: SystemTime,
}

/// 新配對碼的選項(`purrdr pair` 用)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewPairingCode {
    pub read_only: bool,
    /// 執行中的終端機配對畫面代號:這支碼可在沒有已核准裝置時經中繼配對,畫面結束時作廢。
    pub terminal_session: Option<String>,
    /// 配對用 app 金鑰的雜湊(ADR-0032):跟配對碼一起作廢,只放進房間清單。
    pub pairing_app_key_sha256: Option<String>,
    /// 連結上不在公布清單裡的 HTTPS 位址(`--address`,ADR-0043):揭露時除了當時公布的位址,也接受它。公布的不記,移除後才不會再被接受。
    pub unpublished_address: Option<AddressBinding>,
}

/// 新裝置經 HTTPS 帶的承諾,與主機回給它的亂數(ADR-0043)。
#[derive(Debug, Clone)]
pub struct HttpsCommitment {
    pub commitment: Commitment,
    pub host_nonce: Nonce,
}

/// 新裝置經 HTTPS 揭露亂數的結果。
#[derive(Debug)]
pub enum HttpsReveal {
    /// 承諾相符,從此可以核准;重送同一個亂數也是。要不要通知核准的人看 [`DeviceStore::claim_announcement`]。
    Accepted(Device),
    /// 這筆已經結束(核准、拒絕、作廢),照實回它的狀態。
    Ended(Device),
    /// 這支裝置沒有承諾過亂數。
    NotCommitted,
    /// 逾時、格式錯或與承諾不符:已作廢。
    Refused {
        device: Device,
        reason: &'static str,
        /// 作廢前已經列給核准的人看過。
        announced: bool,
    },
}

/// app 金鑰在房間清單裡的用途(ADR-0032)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKeyScope {
    /// 已核准裝置的長期金鑰。
    Device,
    /// 配對用,只能送配對請求。
    Pairing,
}

impl AppKeyScope {
    pub fn as_str(self) -> &'static str {
        match self {
            AppKeyScope::Device => "device",
            AppKeyScope::Pairing => "pairing",
        }
    }
}

/// 房間 app 金鑰清單的一筆:金鑰雜湊(64 位小寫 hex)與用途。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppKeyEntry {
    pub hash: String,
    pub scope: AppKeyScope,
}

/// 配對成功發出的裝置權杖;明文只在這裡出現一次。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedDevice {
    pub device: Device,
    pub device_token: String,
}

/// 兌換配對碼的流程。
#[derive(Clone, Copy)]
enum Flow<'a> {
    /// 直接核准、權限照配對碼(只給測試準備資料用,沒有網路入口走這條)。
    Direct,
    /// 認得待核准的 app:一律先待核准,沒有人能核准就拒絕(`NoApprovedDevice`／`NoApproverAvailable`)。
    Approval {
        /// 新裝置帶的承諾(ADR-0043):揭露之前不能核准。
        committed: Option<&'a HttpsCommitment>,
    },
    /// 經中繼(ADR-0030):沒有已核准裝置拒絕(`NoApprovedDevice`)、沒有能核准的裝置(都唯讀)拒絕(`NoApproverAvailable`),都在兌換之前判斷,不消耗配對碼、不計猜錯;其餘同 `Approval`。
    Relay {
        /// 新裝置承諾了亂數(ADR-0043):揭露之前不能核准。
        awaiting_reveal: bool,
    },
}

/// 配對失敗的原因。
#[derive(Debug)]
pub enum PairingFailure {
    /// 不存在、已用過，或連續猜錯後已作廢。
    Invalid,
    Expired,
    /// 主機上沒有已核准且未撤銷的裝置,也沒有開著的終端機配對畫面:網路上的配對永遠不自動核准(ADR-0030、ADR-0043)。配對碼沒有消耗。
    NoApprovedDevice,
    /// 有已核准裝置,但都是唯讀(沒有能核准新裝置的人);與 `NoApprovedDevice` 分開,使用者處置不同(ADR-0030、#312)。
    NoApproverAvailable,
    Storage(io::Error),
}

/// 權杖不被接受的原因。
#[derive(Debug)]
pub enum TokenRejection {
    /// 沒帶、格式不對或不認得。
    Invalid,
    Revoked(Box<Device>),
    /// 還在等核准:這把權杖只能查詢自己的核准狀態。
    PendingApproval(Box<Device>),
    Storage(io::Error),
}

/// 核准的人對一筆待核准裝置的決定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// 帶使用者在核准裝置上輸入的、新裝置畫面顯示的驗證碼(核准裝置本身不會收到驗證碼)。
    Approve {
        verification_code: String,
    },
    Deny,
}

/// 核准／拒絕失敗的原因。
#[derive(Debug)]
pub enum AnswerFailure {
    /// 不認得、已核准／拒絕／作廢(刻意不區分)。
    Closed,
    /// 核准時的驗證碼不符;仍在等。
    CodeMismatch,
    /// 驗證碼錯太多次([`MAX_FAILED_APPROVAL_CODE_ATTEMPTS`]),這筆待核准已作廢(視同被拒絕)。
    AttemptsExceeded,
    Storage(io::Error),
}

/// 撤銷失敗的原因。
#[derive(Debug)]
pub enum RevokeFailure {
    UnknownDevice,
    Storage(io::Error),
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(default)]
    devices: Vec<StoredDevice>,
    #[serde(default)]
    pairing_codes: Vec<StoredPairingCode>,
    #[serde(default)]
    failed_pairing_attempts: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    terminal_sessions: Vec<StoredTerminalSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredTerminalSession {
    id: String,
    alive_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredDevice {
    device_id: String,
    name: String,
    token_sha256: String,
    read_only: bool,
    paired_at: u64,
    #[serde(default)]
    last_connected_at: Option<u64>,
    #[serde(default)]
    revoked_at: Option<u64>,
    #[serde(default)]
    approval: Approval,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verification_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_expires_at: Option<u64>,
    /// 經 HTTPS 配對時新裝置的承諾(ADR-0043);驗證碼由雙方各自算,不告訴這支裝置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    https_commitment: Option<StoredHttpsCommitment>,
    /// 待核准期間驗證碼累計猜錯的次數([`MAX_FAILED_APPROVAL_CODE_ATTEMPTS`] 次就作廢)。
    #[serde(default, skip_serializing_if = "is_zero")]
    failed_code_attempts: u32,
    /// 這支裝置的推播裝置 id(它送 push.install 時記下);待核准通知用它找推播配對。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push_device_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    accepts_agent_sources: bool,
    /// 待核准裝置結束(拒絕、作廢)的時間，清理紀錄用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval_ended_at: Option<u64>,
    /// 待核准裝置的配對碼出自某個終端機配對畫面:那個畫面也能核准它,結束時一併作廢。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_session: Option<String>,
    /// app 金鑰的雜湊(SHA-256,64 位小寫 hex,ADR-0032);明文只在核發當下回給裝置,主機不存。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_key_sha256: Option<String>,
    /// 經中繼配對、憑證還沒送到裝置:配對中斷就沒有人握著它。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    undelivered: bool,
    /// 舊版存的明文 app 金鑰:讀到時轉成雜湊,不再寫回。
    #[serde(default, skip_serializing)]
    app_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorized_transport: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPairingCode {
    code_sha256: String,
    read_only: bool,
    expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pairing_app_key_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address_binding: Option<AddressBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredHttpsCommitment {
    commitment: Commitment,
    host_nonce: Nonce,
    /// 揭露的期限。
    reveal_by: u64,
    /// 發碼時連結上的位址;揭露後是相符的那一個。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<AddressBinding>,
    /// 揭露之後已經有人負責通知核准的人。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    announced: bool,
}

impl StoredDevice {
    /// 待核准,而且驗證碼已經存在:新裝置還沒揭露亂數的(ADR-0043)不能核准,也不列給核准的人看。
    fn can_be_approved(&self) -> bool {
        self.approval == Approval::Pending && self.revoked_at.is_none() && self.verification_code.is_some()
    }

    /// 經 HTTPS 承諾過亂數,過了期限還沒揭露。
    fn reveal_overdue(&self, now_seconds: u64) -> bool {
        self.approval == Approval::Pending
            && self.revoked_at.is_none()
            && self.verification_code.is_none()
            && self.https_commitment.as_ref().is_some_and(|committed| committed.reveal_by <= now_seconds)
    }

    /// 作廢(視同拒絕):權杖立即失效。
    fn withdraw(&mut self, now_seconds: u64) {
        self.approval = Approval::Denied;
        self.revoked_at = Some(now_seconds);
        self.approval_ended_at = Some(now_seconds);
        self.verification_code = None;
    }

    /// 經 HTTPS 揭露了、還沒通知核准的人。
    fn awaits_announcement(&self) -> bool {
        self.can_be_approved() && self.https_commitment.as_ref().is_some_and(|committed| !committed.announced)
    }

    fn is_approved(&self) -> bool {
        self.approval == Approval::Approved && self.revoked_at.is_none()
    }

    fn can_withdraw(&self) -> bool {
        self.undelivered && self.revoked_at.is_none() && matches!(self.approval, Approval::Pending | Approval::Approved)
    }

    fn device(&self) -> Device {
        self.device_at(None)
    }

    /// 帶 `now` 時，待核准且已過期限的讀成 `Expired`。
    fn device_at(&self, now: Option<SystemTime>) -> Device {
        let expires_at = self.approval_expires_at.map(from_unix_seconds);
        let expired = self.approval == Approval::Pending && now.is_some_and(|now| expires_at.is_some_and(|expires_at| expires_at <= now));
        Device {
            approval: if expired { Approval::Expired } else { self.approval },
            verification_code: if self.approval == Approval::Pending && !expired && self.https_commitment.is_none() {
                self.verification_code.clone()
            } else {
                None
            },
            approval_expires_at: expires_at,
            device_id: self.device_id.clone(),
            name: self.name.clone(),
            read_only: self.read_only,
            paired_at: from_unix_seconds(self.paired_at),
            last_connected_at: self.last_connected_at.map(from_unix_seconds),
            revoked_at: self.revoked_at.map(from_unix_seconds),
            authorized_transport: self.authorized_transport.as_deref().and_then(ConnectionTransport::parse),
        }
    }
}

/// 主機服務資料夾裡的裝置與配對碼。
#[derive(Debug, Clone)]
pub struct DeviceStore {
    directory: PathBuf,
    /// 裝置 ID → 進行中的 HTTPS 配對。
    https_pairings: Arc<Mutex<HashMap<String, HttpsPairing>>>,
}

#[derive(Debug, Clone)]
struct HttpsPairing {
    token_sha256: String,
    committed: StoredHttpsCommitment,
}

impl DeviceStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        DeviceStore {
            directory: directory.into(),
            https_pairings: Arc::default(),
        }
    }

    /// 產生一次性配對碼，`now` 起 [`PAIRING_CODE_LIFETIME`] 內有效。
    pub fn create_pairing_code(&self, read_only: bool, now: SystemTime) -> io::Result<PairingCode> {
        self.create_pairing_code_with(
            &NewPairingCode {
                read_only,
                ..NewPairingCode::default()
            },
            now,
        )
    }

    /// 同 [`Self::create_pairing_code`],另可帶終端機配對畫面代號與配對用 app 金鑰雜湊。
    pub fn create_pairing_code_with(&self, options: &NewPairingCode, now: SystemTime) -> io::Result<PairingCode> {
        let mut random = [0u8; PAIRING_CODE_LENGTH];
        fill_random(&mut random)?;
        let characters: String = random.iter().map(|byte| PAIRING_CODE_ALPHABET[usize::from(byte % 32)] as char).collect();
        let expires_at = now + PAIRING_CODE_LIFETIME;
        self.update(|state| {
            let now_seconds = unix_seconds(now);
            state.pairing_codes.retain(|pending| pending.expires_at > now_seconds);
            state.pairing_codes.push(StoredPairingCode {
                code_sha256: sha256_hex(&characters),
                read_only: options.read_only,
                expires_at: unix_seconds(expires_at),
                terminal_session: options.terminal_session.clone(),
                pairing_app_key_sha256: options.pairing_app_key_sha256.clone(),
                address_binding: options.unpublished_address.clone(),
            });
        })?;
        Ok(PairingCode {
            code: format!("{}-{}", &characters[..4], &characters[4..]),
            read_only: options.read_only,
            expires_at,
        })
    }

    /// 以配對碼換裝置權杖。配對碼用過即作廢。權杖立刻可用:只給測試準備資料用,網路上的配對都不走這條。
    pub fn redeem_pairing_code(&self, code: &str, device_name: &str, now: SystemTime) -> Result<IssuedDevice, PairingFailure> {
        self.redeem(code, device_name, now, Flow::Direct, None)
    }

    /// 只比對配對碼,不發權杖、不消耗;猜錯與過期的處理同兌換。給不認得待核准流程的舊 app(ADR-0043):知道配對碼的人才看得到要更新 app。
    pub fn check_pairing_code(&self, code: &str, now: SystemTime) -> Result<(), PairingFailure> {
        let candidate = pairing_code_sha256(code);
        self.update(|state| {
            let index = matching_code(state, &candidate).ok_or_else(|| wrong_code(state))?;
            if state.pairing_codes[index].expires_at <= unix_seconds(now) {
                state.pairing_codes.remove(index);
                return Err(PairingFailure::Expired);
            }
            Ok(())
        })
        .map_err(PairingFailure::Storage)?
    }

    /// 能核准這支配對碼的新裝置的人:正在執行的終端機配對畫面(它發的碼)或已核准、非唯讀的裝置。
    fn approver_for(state: &StoredState, code: Option<usize>, now_seconds: u64) -> Result<(), PairingFailure> {
        // 正在執行的終端機配對畫面發的碼,等同能在主機上核准:沒有已核准裝置、或只有唯讀裝置時也能配對(ADR-0032)。
        let terminal_approver = code
            .and_then(|index| state.pairing_codes[index].terminal_session.as_deref())
            .is_some_and(|session| session_alive(state, session, now_seconds));
        let mut approved = state.devices.iter().filter(|stored| stored.is_approved()).peekable();
        if terminal_approver {
            Ok(())
        } else if approved.peek().is_none() {
            Err(PairingFailure::NoApprovedDevice)
        } else if approved.all(|stored| stored.read_only) {
            Err(PairingFailure::NoApproverAvailable)
        } else {
            Ok(())
        }
    }

    fn redeem(
        &self,
        code: &str,
        device_name: &str,
        now: SystemTime,
        flow: Flow<'_>,
        transport: Option<ConnectionTransport>,
    ) -> Result<IssuedDevice, PairingFailure> {
        let candidate = pairing_code_sha256(code);
        let (device_id, device_token) = new_device_credentials().map_err(PairingFailure::Storage)?;
        let verification_code = new_verification_code().map_err(PairingFailure::Storage)?;
        let now_seconds = unix_seconds(now);

        self.update(|state| {
            let matched = matching_code(state, &candidate);
            // 中繼先看有沒有人能核准:與下面同在檔案鎖內,先於比對配對碼,不消耗碼、不計猜錯。
            if matches!(flow, Flow::Relay { .. }) {
                Self::approver_for(state, matched, now_seconds)?;
            }
            let Some(index) = matched else {
                // 中繼上猜錯不計入全域清碼(ADR-0030):只由中繼專屬的限流擋猜碼,同會員的人不能經中繼讓 QR 上的碼作廢。
                if matches!(flow, Flow::Relay { .. }) {
                    return Err(PairingFailure::Invalid);
                }
                return Err(wrong_code(state));
            };
            // HTTP 先比對配對碼:猜錯照舊計數,只有拿著有效配對碼的人才知道主機上沒有人能核准。
            if state.pairing_codes[index].expires_at > now_seconds && matches!(flow, Flow::Approval { .. }) {
                Self::approver_for(state, Some(index), now_seconds)?;
            }
            let pending = state.pairing_codes.remove(index);
            if pending.expires_at <= now_seconds {
                return Err(PairingFailure::Expired);
            }
            state.failed_pairing_attempts = 0;
            let mut issued = add_device(state, device_id, device_token, device_name, pending.read_only, now_seconds, transport);
            let terminal_session = pending.terminal_session.clone().filter(|session| session_alive(state, session, now_seconds));
            if matches!(flow, Flow::Approval { .. } | Flow::Relay { .. }) {
                let stored = state.devices.last_mut().expect("剛加入");
                stored.approval = Approval::Pending;
                let awaiting_reveal = matches!(flow, Flow::Relay { awaiting_reveal: true } | Flow::Approval { committed: Some(_) });
                stored.verification_code = (!awaiting_reveal).then_some(verification_code);
                if let Flow::Approval { committed: Some(committed) } = flow {
                    stored.https_commitment = Some(StoredHttpsCommitment {
                        commitment: committed.commitment.clone(),
                        host_nonce: committed.host_nonce.clone(),
                        reveal_by: now_seconds + HTTPS_REVEAL_LIFETIME.as_secs(),
                        binding: pending.address_binding.clone(),
                        announced: false,
                    });
                }
                stored.approval_expires_at = Some(now_seconds + APPROVAL_LIFETIME.as_secs());
                stored.terminal_session = terminal_session;
                stored.undelivered = matches!(flow, Flow::Relay { .. });
                issued.device = stored.device();
            }
            Ok(issued)
        })
        .map_err(PairingFailure::Storage)?
    }

    /// 以配對碼換裝置權杖(#205 待核准流程):權杖一律先是待核准，有 10 分鐘([`APPROVAL_LIFETIME`])等已核准的裝置或主機終端機核准;
    /// 沒有人能核准就拒絕、不消耗配對碼(ADR-0043)。有沒有人能核准，與新增裝置在同一把檔案鎖內判斷。
    pub fn redeem_pairing_code_for_approval(
        &self,
        code: &str,
        device_name: &str,
        now: SystemTime,
        transport: Option<ConnectionTransport>,
    ) -> Result<IssuedDevice, PairingFailure> {
        self.redeem(code, device_name, now, Flow::Approval { committed: None }, transport)
    }

    /// 同 [`Self::redeem_pairing_code_for_approval`],但新裝置承諾了亂數(ADR-0043):[`Self::reveal_over_https`] 相符之前不能核准。
    pub fn redeem_pairing_code_with_commitment(
        &self,
        code: &str,
        device_name: &str,
        committed: &HttpsCommitment,
        now: SystemTime,
        transport: Option<ConnectionTransport>,
    ) -> Result<IssuedDevice, PairingFailure> {
        self.redeem(code, device_name, now, Flow::Approval { committed: Some(committed) }, transport)
    }

    /// 新裝置揭露亂數(`None` 是格式錯):承諾要與 `published`(主機現在公布的位址)或發碼時指定的未公布位址之一相符,相符才算出驗證碼、可以核准;其他一律作廢。
    pub fn reveal_over_https(
        &self,
        device_token: &str,
        device_nonce: Option<&Nonce>,
        published: &[AddressBinding],
        now: SystemTime,
    ) -> Result<HttpsReveal, TokenRejection> {
        let device = self.approval_status(device_token, now)?;
        self.update(|state| {
            let now_seconds = unix_seconds(now);
            let stored = state
                .devices
                .iter_mut()
                .find(|stored| stored.device_id == device.device_id)
                .ok_or(TokenRejection::Invalid)?;
            let current = stored.device_at(Some(now));
            if current.approval != Approval::Pending || current.revoked_at.is_some() {
                return Ok(HttpsReveal::Ended(current));
            }
            let Some(committed) = &mut stored.https_commitment else {
                return Ok(HttpsReveal::NotCommitted);
            };
            let first = stored.verification_code.is_none();
            let outcome = match device_nonce {
                _ if first && committed.reveal_by <= now_seconds => Err("pairing_reveal_timed_out"),
                None => Err("pairing_reveal_invalid_message"),
                Some(nonce) => committed
                    .binding
                    .iter()
                    .chain(published.iter().filter(|_| first))
                    .find(|binding| binding.commitment(nonce).equals(&committed.commitment))
                    .cloned()
                    .map(|binding| (binding, nonce))
                    .ok_or("pairing_reveal_mismatch"),
            };
            match outcome {
                Ok((binding, nonce)) => {
                    if first {
                        stored.verification_code = Some(binding.verification_code(nonce, &committed.host_nonce));
                        committed.binding = Some(binding);
                    }
                    Ok(HttpsReveal::Accepted(stored.device()))
                }
                Err(reason) => {
                    stored.withdraw(now_seconds);
                    Ok(HttpsReveal::Refused {
                        device: stored.device(),
                        reason,
                        announced: !first,
                    })
                }
            }
        })
        .map_err(TokenRejection::Storage)?
    }

    /// 這把權杖屬於進行中的 HTTPS 配對(承諾過亂數、還沒有結果);不讀裝置檔。
    pub fn is_pairing_over_https(&self, device_token: &str) -> bool {
        let candidate = sha256_hex(device_token);
        let pairings = self.https_pairings.lock().unwrap_or_else(PoisonError::into_inner);
        pairings.values().any(|pairing| constant_time_equal(&pairing.token_sha256, &candidate))
    }

    /// 承諾只留給待核准的裝置:有結果的清掉;進行中的若被較舊的行程重寫裝置檔時丟掉,補回來。
    fn settle_commitments(&self, state: &mut StoredState) {
        let mut pairings = self.https_pairings.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ongoing = HashMap::new();
        for stored in &mut state.devices {
            if stored.approval != Approval::Pending || stored.revoked_at.is_some() {
                stored.https_commitment = None;
                continue;
            }
            if stored.https_commitment.is_none() {
                stored.https_commitment = pairings.get(&stored.device_id).map(|pairing| pairing.committed.clone());
            }
            if let Some(committed) = &stored.https_commitment {
                let pairing = HttpsPairing {
                    token_sha256: stored.token_sha256.clone(),
                    committed: committed.clone(),
                };
                ongoing.insert(stored.device_id.clone(), pairing);
            }
        }
        *pairings = ongoing;
    }

    /// 認領「通知核准的人」這件事:經 HTTPS 揭露的每一筆只有一次回 `true`,重送揭露與主機服務重新啟動都不會重複。
    pub fn claim_announcement(&self, device_id: &str) -> io::Result<bool> {
        let waiting = |stored: &StoredDevice| stored.device_id == device_id && stored.awaits_announcement();
        if !self.read()?.devices.iter().any(waiting) {
            return Ok(false);
        }
        self.update(|state| {
            let stored = state.devices.iter_mut().find(|stored| waiting(stored));
            let Some(committed) = stored.and_then(|stored| stored.https_commitment.as_mut()) else {
                return false;
            };
            committed.announced = true;
            true
        })
    }

    /// 作廢過了期限還沒揭露的 HTTPS 配對;回傳這次作廢的。沒有要作廢的不寫檔。
    pub fn cancel_unrevealed(&self, now: SystemTime) -> io::Result<Vec<Device>> {
        let now_seconds = unix_seconds(now);
        if !self.read()?.devices.iter().any(|stored| stored.reveal_overdue(now_seconds)) {
            return Ok(Vec::new());
        }
        self.update(|state| {
            let overdue = state.devices.iter_mut().filter(|stored| stored.reveal_overdue(now_seconds));
            overdue
                .map(|stored| {
                    stored.withdraw(now_seconds);
                    stored.device()
                })
                .collect()
        })
    }

    /// 經純中繼配對的兌換(ADR-0030):同 `redeem_pairing_code_for_approval`,但主機上沒有已核准裝置時回 `NoApprovedDevice`,不自動核准、不消耗配對碼。
    pub fn redeem_pairing_code_for_relay(&self, code: &str, device_name: &str, now: SystemTime) -> Result<IssuedDevice, PairingFailure> {
        self.redeem(code, device_name, now, Flow::Relay { awaiting_reveal: false }, Some(ConnectionTransport::Relay))
    }

    /// 同 [`Self::redeem_pairing_code_for_relay`],但新裝置承諾了亂數(ADR-0043):[`Self::record_verification_code`] 之前不能核准。
    pub fn redeem_pairing_code_awaiting_reveal(&self, code: &str, device_name: &str, now: SystemTime) -> Result<IssuedDevice, PairingFailure> {
        self.redeem(code, device_name, now, Flow::Relay { awaiting_reveal: true }, Some(ConnectionTransport::Relay))
    }

    /// 新裝置揭露了亂數:寫入算出的驗證碼,從此可以核准。只對待核准而且還沒有驗證碼、沒過期也沒作廢的有效;其他回 `None`。
    pub fn record_verification_code(&self, device_id: &str, verification_code: String, now: SystemTime) -> io::Result<Option<Device>> {
        self.update(|state| {
            let now_seconds = unix_seconds(now);
            let stored = state.devices.iter_mut().find(|stored| {
                stored.device_id == device_id
                    && stored.verification_code.is_none()
                    && stored.approval == Approval::Pending
                    && stored.revoked_at.is_none()
                    && stored.approval_expires_at.is_some_and(|expires_at| expires_at > now_seconds)
            })?;
            stored.verification_code = Some(verification_code);
            Some(stored.device())
        })
    }

    /// 核准或拒絕待核准的裝置。核准要驗證碼相符(定時比對;累計猜錯 [`MAX_FAILED_APPROVAL_CODE_ATTEMPTS`] 次就作廢);拒絕立即讓權杖失效。已有結果、作廢或不認得一律 `Closed`。
    pub fn answer_approval(&self, device_id: &str, decision: &ApprovalDecision, now: SystemTime) -> Result<Device, AnswerFailure> {
        self.update(|state| {
            let now_seconds = unix_seconds(now);
            let stored = state
                .devices
                .iter_mut()
                .find(|stored| stored.device_id == device_id && stored.can_be_approved())
                .ok_or(AnswerFailure::Closed)?;
            if stored.approval_expires_at.is_none_or(|expires_at| expires_at <= now_seconds) {
                return Err(AnswerFailure::Closed);
            }
            match decision {
                ApprovalDecision::Approve { verification_code } => {
                    let matches = stored
                        .verification_code
                        .as_deref()
                        .is_some_and(|expected| constant_time_equal(expected, verification_code.trim()));
                    if !matches {
                        stored.failed_code_attempts += 1;
                        if stored.failed_code_attempts < MAX_FAILED_APPROVAL_CODE_ATTEMPTS {
                            return Err(AnswerFailure::CodeMismatch);
                        }
                        // 猜太多次:這筆作廢，視同被拒絕(防暴力猜 6 位數;新裝置要重新配對)。
                        stored.approval = Approval::Denied;
                        stored.revoked_at = Some(now_seconds);
                        stored.approval_ended_at = Some(now_seconds);
                        stored.verification_code = None;
                        return Err(AnswerFailure::AttemptsExceeded);
                    }
                    stored.approval = Approval::Approved;
                }
                ApprovalDecision::Deny => {
                    stored.approval = Approval::Denied;
                    stored.revoked_at = Some(now_seconds);
                    stored.approval_ended_at = Some(now_seconds);
                }
            }
            stored.verification_code = None;
            stored.terminal_session = None;
            Ok(stored.device())
        })
        .map_err(AnswerFailure::Storage)?
    }

    /// 待核准且還沒作廢的裝置，依配對先後;還在等揭露的不算。
    pub fn pending_approvals(&self, now: SystemTime) -> io::Result<Vec<Device>> {
        Ok(self
            .read()?
            .devices
            .iter()
            .filter(|stored| stored.can_be_approved())
            .map(|stored| stored.device_at(Some(now)))
            .filter(|device| device.approval == Approval::Pending)
            .collect())
    }

    /// 還沒有結果、已經通知過核准的人的待核准裝置。
    pub fn announced_approvals(&self) -> io::Result<Vec<Device>> {
        let state = self.read()?;
        let announced = state.devices.iter().filter(|stored| stored.can_be_approved() && !stored.awaits_announcement());
        Ok(announced.map(StoredDevice::device).collect())
    }

    /// 把過期的待核准裝置標成作廢(權杖立即失效);回傳這次才作廢的。順便清掉結束超過 24 小時的拒絕／作廢紀錄。
    ///
    /// 沒有東西要作廢或清掉時不取排他鎖、不寫檔(定時掃描與每次輪詢都會呼叫，不能每次都重寫並 fsync 裝置檔)。
    pub fn expire_pending(&self, now: SystemTime) -> io::Result<Vec<Device>> {
        let now_seconds = unix_seconds(now);
        let retention = ENDED_APPROVAL_RETENTION.as_secs();
        let has_work = self.read()?.devices.iter().any(|stored| {
            let pending_expired = stored.approval == Approval::Pending && stored.approval_expires_at.is_some_and(|expires_at| expires_at <= now_seconds);
            let record_stale = stored
                .approval_ended_at
                .is_some_and(|ended_at| ended_at.saturating_add(retention) <= now_seconds);
            pending_expired || record_stale
        });
        if !has_work {
            return Ok(Vec::new());
        }
        self.update(|state| {
            let mut expired = Vec::new();
            for stored in &mut state.devices {
                let Some(expires_at) = stored.approval_expires_at else { continue };
                if stored.approval == Approval::Pending && expires_at <= now_seconds {
                    stored.approval = Approval::Expired;
                    stored.revoked_at = Some(expires_at);
                    // 保留期從作廢這一刻算:以期限算的話，睡過頭才掃到時會同一次就清掉，等結果的一方查不到而當成拒絕。
                    stored.approval_ended_at = Some(now_seconds);
                    stored.verification_code = None;
                    expired.push(stored.device());
                }
            }
            state
                .devices
                .retain(|stored| stored.approval_ended_at.is_none_or(|ended_at| ended_at.saturating_add(retention) > now_seconds));
            expired
        })
    }

    /// 能核准別支裝置的裝置:已核准、非唯讀、未撤銷。
    pub fn approvers(&self) -> io::Result<Vec<Device>> {
        Ok(self
            .read()?
            .devices
            .iter()
            .filter(|stored| stored.approval == Approval::Approved && !stored.read_only && stored.revoked_at.is_none())
            .map(StoredDevice::device)
            .collect())
    }

    /// 權杖所屬裝置的核准狀態(待核准、被拒絕、作廢都查得到，過期以 `now` 判斷);已撤銷的(含被撤銷的已核准裝置)與不認得的回拒絕。
    /// 這是待核准權杖唯一能用的查詢。
    pub fn approval_status(&self, device_token: &str, now: SystemTime) -> Result<Device, TokenRejection> {
        let candidate = sha256_hex(device_token);
        let state = self.read().map_err(TokenRejection::Storage)?;
        let stored = state.devices.iter().fold(None, |matched, stored| {
            if constant_time_equal(&stored.token_sha256, &candidate) {
                Some(stored)
            } else {
                matched
            }
        });
        match stored {
            None => Err(TokenRejection::Invalid),
            Some(stored) if stored.revoked_at.is_some() && stored.approval == Approval::Approved => Err(TokenRejection::Revoked(Box::new(stored.device()))),
            Some(stored) => Ok(stored.device_at(Some(now))),
        }
    }

    /// 記下裝置的推播裝置 id(`push.install`)或清掉(`push.remove`)。
    pub fn set_push_device(&self, device_id: &str, push_device_id: Option<&str>) -> io::Result<()> {
        self.update(|state| {
            if let Some(stored) = state.devices.iter_mut().find(|stored| stored.device_id == device_id) {
                stored.push_device_id = push_device_id.map(str::to_owned);
            }
        })
    }

    /// 這支裝置的推播裝置 id。
    pub fn push_device(&self, device_id: &str) -> io::Result<Option<String>> {
        Ok(self
            .read()?
            .devices
            .iter()
            .find(|stored| stored.device_id == device_id)
            .and_then(|stored| stored.push_device_id.clone()))
    }

    pub fn set_accepts_agent_sources(&self, device_id: &str, accepts: bool) -> io::Result<()> {
        let is_known = |stored: &StoredDevice| stored.device_id == device_id && stored.accepts_agent_sources == accepts;
        if self.read()?.devices.iter().any(is_known) {
            return Ok(());
        }
        self.update(|state| {
            if let Some(stored) = state.devices.iter_mut().find(|stored| stored.device_id == device_id) {
                stored.accepts_agent_sources = accepts;
            }
        })
    }

    pub fn push_devices_accepting_agent_sources(&self) -> io::Result<HashSet<String>> {
        let state = self.read()?;
        let mut latest: HashMap<&str, &StoredDevice> = HashMap::new();
        for stored in &state.devices {
            let is_usable = stored.approval == Approval::Approved && stored.revoked_at.is_none();
            let Some(push_device_id) = stored.push_device_id.as_deref().filter(|_| is_usable) else {
                continue;
            };
            let known = latest.entry(push_device_id).or_insert(stored);
            if stored.last_connected_at >= known.last_connected_at {
                *known = stored;
            }
        }
        let accepting = latest.into_iter().filter(|(_, stored)| stored.accepts_agent_sources);
        Ok(accepting.map(|(push_device_id, _)| push_device_id.to_owned()).collect())
    }

    /// 不經配對碼直接發裝置權杖(SSH 登入已證明是主機使用者，purrdr.ios#ADR-0018)。
    pub fn issue_device(&self, device_name: &str, read_only: bool, now: SystemTime) -> io::Result<IssuedDevice> {
        let (device_id, device_token) = new_device_credentials()?;
        let transport = Some(ConnectionTransport::Ssh);
        self.update(|state| add_device(state, device_id, device_token, device_name, read_only, unix_seconds(now), transport))
    }

    /// 找出權杖所屬的裝置。
    pub fn authenticate(&self, device_token: &str) -> Result<Device, TokenRejection> {
        self.authenticate_at(device_token, SystemTime::now())
    }

    /// 同 `authenticate`,時間由呼叫端給(測試待核准的期限)。
    pub fn authenticate_at(&self, device_token: &str, now: SystemTime) -> Result<Device, TokenRejection> {
        let candidate = sha256_hex(device_token);
        let state = self.read().map_err(TokenRejection::Storage)?;
        let mut matched = None;
        for stored in &state.devices {
            if constant_time_equal(&stored.token_sha256, &candidate) {
                matched = Some(stored);
            }
        }
        let Some(stored) = matched else {
            return Err(TokenRejection::Invalid);
        };
        let device = stored.device_at(Some(now));
        if stored.revoked_at.is_some() {
            return Err(TokenRejection::Revoked(Box::new(device)));
        }
        match device.approval {
            // 待核准:什麼都不能做(只能查狀態);被拒絕、作廢:立即失效。
            Approval::Pending => Err(TokenRejection::PendingApproval(Box::new(device))),
            Approval::Denied | Approval::Expired => Err(TokenRejection::Revoked(Box::new(device))),
            Approval::Approved => Ok(device),
        }
    }

    /// 記下裝置的最後連線時間。
    pub fn record_connection(&self, device_id: &str, now: SystemTime) -> io::Result<()> {
        self.update(|state| {
            if let Some(stored) = state.devices.iter_mut().find(|stored| stored.device_id == device_id) {
                stored.last_connected_at = Some(unix_seconds(now));
                stored.undelivered = false;
            }
        })
    }

    pub fn recover_authorized_transports(&self, audit: &AuditLog) -> io::Result<()> {
        let state = self.read()?;
        let mut unknown = state
            .devices
            .iter()
            .filter(|stored| stored.authorized_transport.is_none() && stored.revoked_at.is_none())
            .peekable();
        if unknown.peek().is_none() {
            return Ok(());
        }
        let traces = audit.pairing_traces();
        let proven: HashMap<&str, ConnectionTransport> = unknown
            .filter_map(|stored| {
                let transport = traces.get(&stored.device_id)?.proven_transport(stored.app_key_sha256.is_some())?;
                Some((stored.device_id.as_str(), transport))
            })
            .collect();
        if proven.is_empty() {
            return Ok(());
        }
        self.update(|state| {
            for stored in state.devices.iter_mut().filter(|stored| stored.authorized_transport.is_none()) {
                stored.authorized_transport = proven.get(stored.device_id.as_str()).map(|transport| transport.as_str().to_owned());
            }
        })
    }

    pub fn rename(&self, device_id: &str, name: &str) -> io::Result<()> {
        let needs_change = |stored: &StoredDevice| stored.device_id == device_id && stored.is_approved() && stored.name != name;
        if !self.read()?.devices.iter().any(needs_change) {
            return Ok(());
        }
        self.update(|state| {
            if let Some(stored) = state.devices.iter_mut().find(|stored| needs_change(stored)) {
                stored.name = name.to_owned();
            }
        })
    }

    /// 經中繼配對的裝置拿到憑證了;之後配對連線斷掉不影響它。
    pub fn credentials_delivered(&self, device_id: &str) -> io::Result<()> {
        self.update(|state| {
            if let Some(stored) = state.devices.iter_mut().find(|stored| stored.device_id == device_id) {
                stored.undelivered = false;
            }
        })
    }

    /// 還沒拿到憑證的裝置。
    pub fn undelivered(&self) -> io::Result<Vec<Device>> {
        let state = self.read()?;
        Ok(state.devices.iter().filter(|stored| stored.can_withdraw()).map(StoredDevice::device).collect())
    }

    /// 撤銷裝置;已撤銷的裝置保留紀錄，以便回報「已撤銷」而不是「不認得」。撤銷還在待核准的裝置視同拒絕(狀態改 `Denied`，不再回 pending)。
    pub fn revoke(&self, device_id: &str, now: SystemTime) -> Result<Device, RevokeFailure> {
        self.revoke_reporting(device_id, now).map(|(device, _)| device)
    }

    /// 同 [`Self::revoke`],另回報這次是否把一筆待核准的請求作廢(呼叫端要通知其他核准裝置)。
    pub fn revoke_reporting(&self, device_id: &str, now: SystemTime) -> Result<(Device, bool), RevokeFailure> {
        self.update(|state| {
            let stored = state
                .devices
                .iter_mut()
                .find(|stored| stored.device_id == device_id)
                .ok_or(RevokeFailure::UnknownDevice)?;
            let now_seconds = unix_seconds(now);
            let cancelled_pending = stored.approval == Approval::Pending && stored.revoked_at.is_none();
            if cancelled_pending {
                stored.approval = Approval::Denied;
                stored.approval_ended_at = Some(now_seconds);
                stored.verification_code = None;
            }
            stored.revoked_at.get_or_insert(now_seconds);
            Ok((stored.device(), cancelled_pending))
        })
        .map_err(RevokeFailure::Storage)?
    }

    /// 待核准的裝置以自己的權杖作廢自己(視同拒絕,權杖立即失效),還沒揭露的也可以。不是待核准(已核准、已結束、過期、不認得)的一律不動,回 `None`。
    /// 回傳的另一個值是有沒有告訴過核准的人(還沒揭露的沒有)。
    pub fn cancel_own_pending(&self, device_token: &str, now: SystemTime) -> io::Result<Option<(Device, bool)>> {
        let is_pending = |device: &Device| device.approval == Approval::Pending && device.revoked_at.is_none();
        let device = match self.approval_status(device_token, now) {
            Ok(device) if is_pending(&device) => device,
            Err(TokenRejection::Storage(error)) => return Err(error),
            _ => return Ok(None),
        };
        self.update(|state| {
            let stored = state
                .devices
                .iter_mut()
                .find(|stored| stored.device_id == device.device_id && is_pending(&stored.device_at(Some(now))))?;
            let announced = stored.verification_code.is_some();
            stored.withdraw(unix_seconds(now));
            Some((stored.device(), announced))
        })
    }

    /// 收回還沒拿到憑證的裝置(視同拒絕,權杖立即失效),待核准或剛被核准都一樣;憑證送到了、已結束或不認得的一律不動,回 `None`。
    /// 回傳的是收回前的樣子,以及是否已經告訴過核准的人(還在等揭露的沒有)。
    pub fn withdraw_undelivered(&self, device_id: &str, now: SystemTime) -> io::Result<Option<(Device, bool)>> {
        self.update(|state| {
            let stored = state.devices.iter_mut().find(|stored| stored.device_id == device_id && stored.can_withdraw())?;
            let announced = stored.approval == Approval::Approved || stored.verification_code.is_some();
            let withdrawn = stored.device();
            stored.withdraw(unix_seconds(now));
            Some((withdrawn, announced))
        })
    }

    /// 更新終端機配對畫面的心跳(秒為單位,同一秒內不重寫檔案)。
    pub fn touch_terminal_session(&self, session: &str, now: SystemTime) -> io::Result<()> {
        let now_seconds = unix_seconds(now);
        let fresh = self
            .read()?
            .terminal_sessions
            .iter()
            .any(|known| known.id == session && known.alive_at == now_seconds);
        if fresh {
            return Ok(());
        }
        self.update(|state| match state.terminal_sessions.iter_mut().find(|known| known.id == session) {
            Some(known) => known.alive_at = now_seconds,
            None => state.terminal_sessions.push(StoredTerminalSession {
                id: session.to_owned(),
                alive_at: now_seconds,
            }),
        })
    }

    /// 這個終端機配對畫面發的碼所兌換出來、還在等核准的裝置。
    pub fn terminal_pending(&self, session: &str, now: SystemTime) -> io::Result<Vec<Device>> {
        Ok(self
            .read()?
            .devices
            .iter()
            .filter(|stored| stored.terminal_session.as_deref() == Some(session) && stored.can_be_approved())
            .map(|stored| stored.device_at(Some(now)))
            .filter(|device| device.approval == Approval::Pending)
            .collect())
    }

    /// 終端機配對畫面結束:它發的碼與配對用 app 金鑰作廢,還在等核准的裝置視同拒絕(權杖立即失效);回傳被作廢的裝置。
    pub fn end_terminal_session(&self, session: &str, now: SystemTime) -> io::Result<Vec<Device>> {
        self.update(|state| end_terminal_sessions(state, &[session.to_owned()], unix_seconds(now)))
    }

    /// 心跳逾時的終端機配對畫面(行程當掉或被殺掉)一併作廢;回傳被作廢的待核准裝置。
    pub fn expire_dead_terminal_sessions(&self, now: SystemTime) -> io::Result<Vec<Device>> {
        let now_seconds = unix_seconds(now);
        let state = self.read()?;
        let has_dead = state.terminal_sessions.iter().any(|known| !is_alive(known, now_seconds));
        if !has_dead {
            return Ok(Vec::new());
        }
        self.update(|state| {
            let dead: Vec<String> = state
                .terminal_sessions
                .iter()
                .filter(|known| !is_alive(known, now_seconds))
                .map(|known| known.id.clone())
                .collect();
            end_terminal_sessions(state, &dead, now_seconds)
        })
    }

    /// 房間的 app 金鑰清單(ADR-0032):已核准且未撤銷、有金鑰的裝置,加上尚未過期的配對用 app 金鑰。
    pub fn app_keys(&self, now: SystemTime) -> io::Result<Vec<AppKeyEntry>> {
        let now_seconds = unix_seconds(now);
        let state = self.read()?;
        let devices = state
            .devices
            .iter()
            .filter(|stored| stored.approval == Approval::Approved && stored.revoked_at.is_none())
            .filter_map(|stored| stored.app_key_sha256.clone())
            .map(|hash| AppKeyEntry {
                hash,
                scope: AppKeyScope::Device,
            });
        let pairing = state
            .pairing_codes
            .iter()
            .filter(|code| code.expires_at > now_seconds)
            .filter(|code| {
                code.terminal_session
                    .as_deref()
                    .is_none_or(|session| session_alive(&state, session, now_seconds))
            })
            .filter_map(|code| code.pairing_app_key_sha256.clone())
            .map(|hash| AppKeyEntry {
                hash,
                scope: AppKeyScope::Pairing,
            });
        Ok(devices.chain(pairing).collect())
    }

    /// 替已核准且未撤銷的裝置核發新的 app 金鑰,取代舊的;只存雜湊,明文只回這一次。不認得或不能用回 `None`。
    pub fn rotate_app_key(&self, device_id: &str) -> io::Result<Option<String>> {
        let app_key = new_app_key()?;
        let Some(app_key_sha256) = app_key_sha256(&app_key) else {
            return Err(io::Error::other("cannot hash the app key"));
        };
        self.update(|state| {
            let stored = state
                .devices
                .iter_mut()
                .find(|stored| stored.device_id == device_id && stored.approval == Approval::Approved && stored.revoked_at.is_none())?;
            stored.app_key_sha256 = Some(app_key_sha256);
            Some(app_key)
        })
    }

    /// 所有裝置(含已撤銷),依配對先後。
    pub fn devices(&self) -> io::Result<Vec<Device>> {
        Ok(self.read()?.devices.iter().map(StoredDevice::device).collect())
    }

    /// 主機服務的狀態資料夾。
    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn state_path(&self) -> PathBuf {
        self.directory.join("devices.json")
    }

    fn lock(&self, exclusive: bool) -> io::Result<File> {
        create_private_directory(&self.directory)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.directory.join("devices.lock"))?;
        if exclusive {
            lock.lock()?
        } else {
            lock.lock_shared()?
        }
        Ok(lock)
    }

    fn read(&self) -> io::Result<StoredState> {
        let _lock = self.lock(false)?;
        self.load()
    }

    fn update<T>(&self, change: impl FnOnce(&mut StoredState) -> T) -> io::Result<T> {
        let _lock = self.lock(true)?;
        let mut state = self.load()?;
        let outcome = change(&mut state);
        self.settle_commitments(&mut state);
        let temporary = self.directory.join("devices.json.tmp");
        write_private_file(&temporary, &serde_json::to_vec_pretty(&state).expect("狀態可序列化"))?;
        std::fs::rename(&temporary, self.state_path())?;
        Ok(outcome)
    }

    fn load(&self) -> io::Result<StoredState> {
        match std::fs::read(self.state_path()) {
            Ok(bytes) => {
                let mut state: StoredState = serde_json::from_slice(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                for stored in &mut state.devices {
                    if let Some(legacy_key) = stored.app_key.take()
                        && stored.app_key_sha256.is_none()
                    {
                        stored.app_key_sha256 = app_key_sha256(&legacy_key);
                    }
                }
                self.settle_commitments(&mut state);
                Ok(state)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(StoredState::default()),
            Err(error) => Err(error),
        }
    }
}

/// 6 位數驗證碼(CSPRNG;取模的偏差約 1/4 億，不影響用途)。
fn new_verification_code() -> io::Result<String> {
    let mut bytes = [0u8; 8];
    fill_random(&mut bytes)?;
    let value = u64::from_le_bytes(bytes) % 10u64.pow(VERIFICATION_CODE_DIGITS as u32);
    Ok(format!("{value:0width$}", width = VERIFICATION_CODE_DIGITS))
}

/// 新的裝置 ID 與裝置權杖明文。
fn new_device_credentials() -> io::Result<(String, String)> {
    let mut device_token_bytes = [0u8; 32];
    let mut device_id_bytes = [0u8; 8];
    fill_random(&mut device_token_bytes)?;
    fill_random(&mut device_id_bytes)?;
    Ok((hex(&device_id_bytes), format!("{DEVICE_TOKEN_PREFIX}{}", hex(&device_token_bytes))))
}

/// 使用者輸入的配對碼(大小寫與連字號不拘)的雜湊。
fn pairing_code_sha256(code: &str) -> String {
    let normalized: String = code
        .chars()
        .filter(|character| !matches!(character, '-' | ' '))
        .map(|character| character.to_ascii_uppercase())
        .collect();
    sha256_hex(&normalized)
}

fn matching_code(state: &StoredState, candidate: &str) -> Option<usize> {
    state
        .pairing_codes
        .iter()
        .position(|pending| constant_time_equal(&pending.code_sha256, candidate))
}

/// 記一次猜錯;累計太多次就清掉所有配對碼。
fn wrong_code(state: &mut StoredState) -> PairingFailure {
    state.failed_pairing_attempts += 1;
    if state.failed_pairing_attempts >= MAX_FAILED_PAIRING_ATTEMPTS {
        state.pairing_codes.clear();
        state.failed_pairing_attempts = 0;
    }
    PairingFailure::Invalid
}

/// 存入裝置(只存權杖雜湊),回傳含明文權杖的結果。
fn add_device(
    state: &mut StoredState,
    device_id: String,
    device_token: String,
    device_name: &str,
    read_only: bool,
    now_seconds: u64,
    transport: Option<ConnectionTransport>,
) -> IssuedDevice {
    let stored = StoredDevice {
        device_id,
        name: device_name.to_owned(),
        token_sha256: sha256_hex(&device_token),
        read_only,
        paired_at: now_seconds,
        last_connected_at: None,
        revoked_at: None,
        approval: Approval::Approved,
        verification_code: None,
        approval_expires_at: None,
        https_commitment: None,
        failed_code_attempts: 0,
        push_device_id: None,
        accepts_agent_sources: false,
        approval_ended_at: None,
        terminal_session: None,
        app_key_sha256: None,
        undelivered: false,
        app_key: None,
        authorized_transport: transport.map(|transport| transport.as_str().to_owned()),
    };
    let device = stored.device();
    state.devices.push(stored);
    IssuedDevice { device, device_token }
}

fn is_alive(session: &StoredTerminalSession, now_seconds: u64) -> bool {
    session.alive_at.saturating_add(TERMINAL_SESSION_LIVENESS.as_secs()) > now_seconds
}

fn session_alive(state: &StoredState, session: &str, now_seconds: u64) -> bool {
    state.terminal_sessions.iter().any(|known| known.id == session && is_alive(known, now_seconds))
}

/// 作廢這些終端機配對畫面:碼、心跳紀錄移除,待核准裝置視同拒絕。
fn end_terminal_sessions(state: &mut StoredState, sessions: &[String], now_seconds: u64) -> Vec<Device> {
    state
        .pairing_codes
        .retain(|code| code.terminal_session.as_ref().is_none_or(|session| !sessions.contains(session)));
    state.terminal_sessions.retain(|known| !sessions.contains(&known.id));
    let mut cancelled = Vec::new();
    for stored in &mut state.devices {
        let owned = stored.terminal_session.as_ref().is_some_and(|session| sessions.contains(session));
        if owned && stored.approval == Approval::Pending && stored.revoked_at.is_none() {
            stored.withdraw(now_seconds);
            stored.terminal_session = None;
            cancelled.push(stored.device());
        }
    }
    cancelled
}

/// 終端機配對畫面的代號:8 bytes CSPRNG,16 位小寫 hex。
pub fn new_terminal_session_id() -> io::Result<String> {
    let mut bytes = [0u8; 8];
    fill_random(&mut bytes)?;
    Ok(hex(&bytes))
}

/// 新的 app 金鑰:32 bytes CSPRNG,64 位小寫 hex(ADR-0032)。
pub fn new_app_key() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fill_random(&mut bytes)?;
    Ok(hex(&bytes))
}

fn fill_random(buffer: &mut [u8]) -> io::Result<()> {
    getrandom::fill(buffer).map_err(|error| io::Error::other(error.to_string()))
}

/// app 金鑰(64 位小寫 hex = 32 bytes)的雜湊:那 32 bytes 的 SHA-256,小寫 hex,與中繼服務房間認金鑰的算法一致;格式不合回 `None`。
pub fn app_key_sha256(key: &str) -> Option<String> {
    let valid = key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !valid {
        return None;
    }
    let bytes: Vec<u8> = (0..32)
        .map(|index| u8::from_str_radix(&key[index * 2..index * 2 + 2], 16))
        .collect::<Result<_, _>>()
        .ok()?;
    Some(hex(&Sha256::digest(&bytes)))
}

fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// 雜湊比對不因比對到第幾個位元組而有時間差。
fn constant_time_equal(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

fn is_false(value: &bool) -> bool {
    !value
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

fn from_unix_seconds(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

#[cfg(unix)]
pub(crate) fn create_private_directory(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)
}

#[cfg(not(unix))]
pub(crate) fn create_private_directory(directory: &Path) -> io::Result<()> {
    std::fs::create_dir_all(directory)
}

#[cfg(unix)]
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
