//! 連上一台主機要用的憑證,每種連線方式一種內容。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use purrdr_relay_wire::device_link::LinkAddress;
use purrdr_relay_wire::pairing_wire::is_relay_url;
use serde::{Deserialize, Serialize};

use crate::connector::{Dial, Place};
use crate::handshake::key_from_hex;
use crate::https;
use crate::ssh::{SshPlace, StoredSshPlace};
use crate::ssh_destination::SshDestination;
use crate::traffic::TrafficCounter;

/// 怎麼連到主機。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConnectionMethod {
    Relay,
    /// 直接連同一台電腦上的主機服務,不經網路。
    ThisComputer,
    /// 以這台電腦的 `ssh` 登入主機。
    Ssh,
    /// 直接連主機的 HTTPS 位址。
    Https,
}

/// 經中繼連線要用的:主機在哪裡、是哪一台、長期 app 金鑰。
#[derive(Clone)]
pub(crate) struct RelayAccess {
    pub(crate) relay_url: String,
    pub(crate) room: String,
    pub(crate) host_fingerprint: String,
    pub(crate) app_key: String,
}

impl RelayAccess {
    pub(crate) fn target(&self, traffic: TrafficCounter) -> Dial {
        Dial {
            relay_url: self.relay_url.clone(),
            room: self.room.clone(),
            app_key: self.app_key.clone(),
            traffic,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Access {
    Relay(RelayAccess),
    Direct(Place),
}

/// 加入主機之後連線要用的東西:主機在哪裡與裝置權杖,經中繼時還有長期 app 金鑰。`Debug` 不印內容。
#[derive(Clone)]
pub struct Credentials {
    pub(crate) access: Access,
    pub(crate) device_token: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Credentials").finish_non_exhaustive()
    }
}

/// 憑證存起來的樣子;`version` 不認得就當成沒有。沒有 `kind` 的是中繼,格式與只有中繼時相同。
#[derive(Serialize, Deserialize)]
struct StoredRelay {
    version: u32,
    relay_url: String,
    room: String,
    host_fingerprint: String,
    app_key: String,
    device_token: String,
}

#[derive(Serialize, Deserialize)]
struct StoredDirect {
    version: u32,
    #[serde(flatten)]
    place: StoredPlace,
    device_token: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredPlace {
    ThisComputer,
    Ssh(StoredSshPlace),
    Https {
        address: String,
        /// 43 字元 base64url。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls_fingerprint: Option<String>,
    },
}

const STORED_VERSION: u32 = 1;

impl Credentials {
    pub(crate) fn direct(place: Place, device_token: String) -> Self {
        Credentials {
            access: Access::Direct(place),
            device_token,
        }
    }

    pub fn method(&self) -> ConnectionMethod {
        match &self.access {
            Access::Relay(_) => ConnectionMethod::Relay,
            Access::Direct(Place::ThisComputer) => ConnectionMethod::ThisComputer,
            Access::Direct(Place::Ssh(_)) => ConnectionMethod::Ssh,
            Access::Direct(Place::Https(_)) => ConnectionMethod::Https,
        }
    }

    /// 以 SSH 連線時登入哪裡;其他連線方式沒有。
    pub fn ssh_destination(&self) -> Option<&SshDestination> {
        match &self.access {
            Access::Direct(Place::Ssh(place)) => Some(place.destination()),
            _ => None,
        }
    }

    /// 加入時實際連上的位址(`https://主機[:埠]`),可以顯示;只有 HTTPS 有。
    pub fn address(&self) -> Option<&str> {
        match &self.access {
            Access::Direct(Place::Https(server)) => Some(&server.address),
            _ => None,
        }
    }

    /// 經中繼連線時用的是哪一個中繼服務(`https://…`),可以顯示;其他連線方式沒有,不代表主機沒有設定中繼。
    pub fn relay_address(&self) -> Option<&str> {
        match &self.access {
            Access::Relay(relay) => Some(&relay.relay_url),
            Access::Direct(_) => None,
        }
    }

    /// 存進系統安全儲存區用的內容;含金鑰與權杖,不可存成明文檔案或寫進記錄。
    pub fn to_secret_string(&self) -> String {
        let device_token = self.device_token.clone();
        match &self.access {
            Access::Relay(relay) => serde_json::json!(StoredRelay {
                version: STORED_VERSION,
                relay_url: relay.relay_url.clone(),
                room: relay.room.clone(),
                host_fingerprint: relay.host_fingerprint.clone(),
                app_key: relay.app_key.clone(),
                device_token,
            }),
            Access::Direct(place) => serde_json::json!(StoredDirect {
                version: STORED_VERSION,
                place: match place {
                    Place::ThisComputer => StoredPlace::ThisComputer,
                    Place::Ssh(place) => StoredPlace::Ssh(place.stored()),
                    Place::Https(server) => StoredPlace::Https {
                        address: server.address.clone(),
                        tls_fingerprint: server.tls_fingerprint.map(|fingerprint| URL_SAFE_NO_PAD.encode(fingerprint)),
                    },
                },
                device_token,
            }),
        }
        .to_string()
    }

    /// 兩份憑證是不是連到同一台主機,例如同一台主機又配對了一次。不同連線方式的憑證看不出來,一律是 `false`;
    /// 要用連上之後的 [`Connection::host_id`](crate::Connection::host_id) 比。
    pub fn is_same_host(&self, other: &Credentials) -> bool {
        match (&self.access, &other.access) {
            (Access::Relay(one), Access::Relay(another)) => one.host_fingerprint == another.host_fingerprint,
            (Access::Direct(Place::Ssh(one)), Access::Direct(Place::Ssh(another))) => one.destination() == another.destination(),
            (Access::Direct(Place::Https(one)), Access::Direct(Place::Https(another))) => https::is_same_host(one, another),
            (Access::Direct(one), Access::Direct(another)) => one == another,
            _ => false,
        }
    }

    /// 讀回 [`Self::to_secret_string`] 的內容;格式不對就是沒有,要重新配對。
    pub fn from_secret_string(text: &str) -> Option<Self> {
        let stored: serde_json::Value = serde_json::from_str(text).ok()?;
        if stored.get("version")? != STORED_VERSION {
            return None;
        }
        let credentials = if stored.get("kind").is_some() {
            let stored: StoredDirect = serde_json::from_value(stored).ok()?;
            let place = match stored.place {
                StoredPlace::ThisComputer => Place::ThisComputer,
                StoredPlace::Ssh(place) => Place::Ssh(SshPlace::from_stored(place)?),
                StoredPlace::Https { address, tls_fingerprint } => Place::Https(LinkAddress::new(&address, tls_fingerprint.as_deref())?),
            };
            Credentials::direct(place, stored.device_token)
        } else {
            let stored: StoredRelay = serde_json::from_value(stored).ok()?;
            let keys = [&stored.room, &stored.host_fingerprint, &stored.app_key];
            if !is_relay_url(&stored.relay_url) || keys.iter().any(|key| key_from_hex(key).is_none()) {
                return None;
            }
            Credentials {
                access: Access::Relay(RelayAccess {
                    relay_url: stored.relay_url,
                    room: stored.room,
                    host_fingerprint: stored.host_fingerprint,
                    app_key: stored.app_key,
                }),
                device_token: stored.device_token,
            }
        };
        is_token(&credentials.device_token).then_some(credentials)
    }
}

pub(crate) fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(any(test, feature = "test-support"))]
impl Credentials {
    fn relay(&self) -> &RelayAccess {
        match &self.access {
            Access::Relay(relay) => relay,
            Access::Direct(_) => panic!("不是中繼的憑證"),
        }
    }

    /// 只有中繼的憑證有。
    pub fn dial(&self) -> Dial {
        self.relay().target(TrafficCounter::default())
    }

    /// 只有中繼的憑證有。
    pub fn host_fingerprint(&self) -> &str {
        &self.relay().host_fingerprint
    }

    pub fn device_token(&self) -> &str {
        &self.device_token
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_KEY: &str = "a0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const NEW_APP_KEY: &str = "b0a1a2a3a4a5a6a7a8a9aaabacadaeaf202122232425262728292a2b2c2d2e2f";
    const ROOM: &str = "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd";
    const TOKEN: &str = "device-token-value";

    fn credentials() -> Credentials {
        relay(|_| {})
    }

    fn relay(change: impl FnOnce(&mut RelayAccess)) -> Credentials {
        let mut access = RelayAccess {
            relay_url: "https://relay.example".to_owned(),
            room: ROOM.to_owned(),
            host_fingerprint: ROOM.to_owned(),
            app_key: APP_KEY.to_owned(),
        };
        change(&mut access);
        Credentials {
            access: Access::Relay(access),
            device_token: TOKEN.to_owned(),
        }
    }

    #[test]
    fn credentials_survive_being_stored() {
        let restored = Credentials::from_secret_string(&credentials().to_secret_string()).unwrap();
        let target = restored.dial();
        assert_eq!(
            (target.relay_url.as_str(), target.room.as_str(), target.app_key.as_str()),
            ("https://relay.example", ROOM, APP_KEY)
        );
        assert_eq!(restored.host_fingerprint(), ROOM);
        assert_eq!(restored.method(), ConnectionMethod::Relay);
        assert_eq!(restored.device_token, TOKEN);
        assert_eq!(format!("{restored:?}"), "Credentials { .. }");
    }

    #[test]
    fn credentials_of_another_pairing_with_the_same_host_are_recognized() {
        let mut again = relay(|access| {
            access.app_key = NEW_APP_KEY.to_owned();
            access.relay_url = "https://moved.example".to_owned();
        });
        again.device_token = "another-token".to_owned();
        assert!(credentials().is_same_host(&again));

        let another = relay(|access| access.host_fingerprint = APP_KEY.to_owned());
        assert!(!credentials().is_same_host(&another));
    }

    #[test]
    fn unreadable_stored_credentials_are_refused() {
        let stored = credentials().to_secret_string();
        for (from, to) in [
            ("\"version\":1", "\"version\":2"),
            ("https://", "http://"),
            (ROOM, "630d"),
            (APP_KEY, "zz"),
            (TOKEN, ""),
            ("\"device_token\"", "\"token\""),
        ] {
            let broken = stored.replace(from, to);
            assert_ne!(broken, stored, "{from}");
            assert!(Credentials::from_secret_string(&broken).is_none(), "{from}");
        }
        assert!(Credentials::from_secret_string("").is_none());
    }

    #[test]
    fn relay_credentials_are_stored_the_way_they_were_before_there_were_other_methods() {
        let stored = format!(
            r#"{{"version":1,"relay_url":"https://relay.example","room":"{ROOM}","host_fingerprint":"{ROOM}","app_key":"{APP_KEY}","device_token":"{TOKEN}"}}"#
        );
        let written: serde_json::Value = serde_json::from_str(&credentials().to_secret_string()).unwrap();
        assert_eq!(written, serde_json::from_str::<serde_json::Value>(&stored).unwrap());
        assert_eq!(Credentials::from_secret_string(&stored).unwrap().dial().room, ROOM);
    }

    #[test]
    fn credentials_for_this_computer_survive_being_stored_and_are_not_mistaken_for_another_method() {
        let joined = Credentials::direct(Place::ThisComputer, TOKEN.to_owned());
        let stored = joined.to_secret_string();
        let restored = Credentials::from_secret_string(&stored).unwrap();
        assert_eq!((restored.method(), restored.device_token()), (ConnectionMethod::ThisComputer, TOKEN));
        assert_eq!(format!("{restored:?}"), "Credentials { .. }");
        assert!(joined.is_same_host(&restored));
        assert!(!joined.is_same_host(&credentials()));

        for (from, to) in [("\"version\":1", "\"version\":2"), ("this_computer", "from_the_future"), (TOKEN, "")] {
            let broken = stored.replace(from, to);
            assert_ne!(broken, stored, "{from}");
            assert!(Credentials::from_secret_string(&broken).is_none(), "{from}");
        }
    }

    #[test]
    fn credentials_over_ssh_survive_being_stored_and_never_give_ssh_an_option() {
        let destination = SshDestination::parse("me@studio -p 2222").unwrap();
        let joined = Credentials::direct(Place::Ssh(SshPlace::new(destination.clone())), TOKEN.to_owned());
        let stored = joined.to_secret_string();
        let restored = Credentials::from_secret_string(&stored).unwrap();
        assert_eq!(
            (restored.method(), restored.device_token(), restored.ssh_destination()),
            (ConnectionMethod::Ssh, TOKEN, Some(&destination))
        );
        assert!(joined.is_same_host(&restored));
        assert!(!joined.is_same_host(&Credentials::direct(Place::ThisComputer, TOKEN.to_owned())));

        for (from, to) in [("me@studio", "-oProxyCommand=x"), ("2222", "0"), ("unix", "from_the_future"), (TOKEN, "")] {
            let broken = stored.replace(from, to);
            assert_ne!(broken, stored, "{from}");
            assert!(Credentials::from_secret_string(&broken).is_none(), "{from}");
        }
    }

    fn over_https(address: &str, tls_fingerprint: Option<[u8; 32]>) -> Credentials {
        let server = LinkAddress {
            address: address.to_owned(),
            tls_fingerprint,
        };
        Credentials::direct(Place::Https(server), TOKEN.to_owned())
    }

    #[test]
    fn credentials_for_an_https_address_survive_being_stored_and_never_lose_their_fingerprint() {
        for fingerprint in [Some([0xab; 32]), None] {
            let joined = over_https("https://studio.example:47821", fingerprint);
            let stored = joined.to_secret_string();
            let restored = Credentials::from_secret_string(&stored).unwrap();
            assert_eq!((restored.method(), restored.device_token()), (ConnectionMethod::Https, TOKEN));
            assert!(matches!(&restored.access, Access::Direct(place) if *place == Place::Https(LinkAddress {
                address: "https://studio.example:47821".to_owned(),
                tls_fingerprint: fingerprint,
            })));
            assert_eq!(format!("{restored:?}"), "Credentials { .. }");
        }
        let text = URL_SAFE_NO_PAD.encode([0xab; 32]);
        let stored = over_https("https://studio.example:47821", Some([0xab; 32])).to_secret_string();
        for (from, to) in [("https://", "http://"), (text.as_str(), "q6ur"), (TOKEN, "")] {
            let broken = stored.replace(from, to);
            assert_ne!(broken, stored, "{from}");
            assert!(Credentials::from_secret_string(&broken).is_none(), "{from}");
        }
    }

    #[test]
    fn https_credentials_belong_to_the_same_host_when_its_key_or_its_address_is_the_same() {
        let (key, another_key) = (Some([0xab; 32]), Some([0xcd; 32]));
        let one = over_https("https://studio.example:47821", key);
        assert!(one.is_same_host(&over_https("https://192.168.1.20:47821", key)));
        assert!(!one.is_same_host(&over_https("https://studio.example:47821", another_key)));
        let trusted = over_https("https://studio.example.ts.net", None);
        assert!(trusted.is_same_host(&over_https("https://Studio.example.ts.net:443/", None)));
        assert!(!trusted.is_same_host(&over_https("https://studio.example.ts.net:8443", None)));
        assert!(!one.is_same_host(&credentials()));
    }

    #[test]
    fn only_https_credentials_tell_the_address_they_connect_to() {
        let restored = Credentials::from_secret_string(&over_https("https://studio.example:47821", Some([0xab; 32])).to_secret_string()).unwrap();
        assert_eq!(restored.address(), Some("https://studio.example:47821"));
        assert_eq!(Credentials::direct(Place::ThisComputer, TOKEN.to_owned()).address(), None);
        assert_eq!(credentials().address(), None);
    }
}
