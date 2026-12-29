//! 讓主機使用一個中繼服務的設定碼(ADR-0032),使用者貼進主機上的 [`RELAY_SETUP_COMMAND`]。

use purrdr_relay_wire::pairing_wire::is_relay_url;
use purrdr_relay_wire::setup_code::{self, KEY_BYTES};

use crate::error::Error;

/// 在主機的終端機執行的指令;它從標準輸入讀設定碼,不要把設定碼放進指令裡。
pub const RELAY_SETUP_COMMAND: &str = "purrdr relay set";

/// 設定碼,含有主機的中繼金鑰:只給使用者貼到主機上,不要存也不要寫進記錄。`Debug` 不印它。
#[derive(Clone, PartialEq, Eq)]
pub struct RelaySetupCode(String);

impl std::fmt::Debug for RelaySetupCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RelaySetupCode").finish_non_exhaustive()
    }
}

impl RelaySetupCode {
    /// 每次都是新的金鑰,只能給一台主機用。`address` 是中繼服務的位址(`https://…`),不合格是 [`Error::InvalidAddress`]。
    pub fn new(address: &str) -> Result<Self, Error> {
        let mut key = [0; KEY_BYTES];
        getrandom::fill(&mut key).map_err(|_| Error::ConnectionFailed)?;
        RelaySetupCode::with_key(address, &key)
    }

    fn with_key(address: &str, key: &[u8; KEY_BYTES]) -> Result<Self, Error> {
        if !is_relay_url(address) {
            return Err(Error::InvalidAddress);
        }
        Ok(RelaySetupCode(setup_code::encode(key, address)))
    }

    /// 設定碼本身。
    pub fn to_secret_string(&self) -> String {
        self.0.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: &str = "https://purrdr-relay.purrdr-demo1234.workers.dev";
    const EXPECTED: &str = "purrdr-relay-v1:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh9odHRwczovL3B1cnJkci1yZWxheS5wdXJyZHItZGVtbzEyMzQud29ya2Vycy5kZXaA8NfB";

    #[test]
    fn a_code_is_written_the_way_hosts_read_it() {
        let code = RelaySetupCode::with_key(ADDRESS, &std::array::from_fn(|index| index as u8)).unwrap();
        assert_eq!(code.to_secret_string(), EXPECTED);
    }

    #[test]
    fn every_code_has_its_own_key_and_does_not_show_in_debug_output() {
        let codes = [(); 2].map(|()| RelaySetupCode::new(ADDRESS).unwrap());
        assert_ne!(codes[0], codes[1]);
        assert_eq!(format!("{:?}", codes[0]), "RelaySetupCode { .. }");
        for address in ["http://relay.example", "https://relay.example/path", "wss://relay.example", ""] {
            assert_eq!(RelaySetupCode::new(address), Err(Error::InvalidAddress), "{address}");
        }
    }
}
