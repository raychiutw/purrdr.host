//! Tailscale 設定失敗的原因(錯誤種類名稱沿用安裝原本的 Tailscale 錯誤)。

/// `purrdr tailscale set|off` 失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleError {
    Missing,
    NotRunning(String),
    MagicDnsDisabled,
    HttpsCertificatesDisabled,
    /// `tailscale serve --https=<埠>` 失敗。
    ServeFailed {
        https_port: u16,
    },
    /// 使用者看過 Certificate Transparency 的說明後取消。
    Declined,
    /// 沒辦法詢問、也沒有 `--yes`:需要同意(`notice` 是要同意的說明)，什麼都沒改。
    ConsentRequired {
        notice: String,
    },
    /// 這個 HTTPS 埠已經轉到別的服務;`available` 是可以改用的埠。
    ServePortTaken {
        https_port: u16,
        handlers: String,
        available: Option<u16>,
    },
    /// 這個 HTTPS 埠的 `tailscale serve` 設定已不是 Purrdr 設的。
    ServeChanged {
        https_port: u16,
        handlers: String,
    },
    /// tailscale 回報的其他錯誤。
    Failed(String),
    /// 讀寫設定或紀錄檔失敗。
    Io(String),
    /// 命令列參數不合法。
    InvalidArguments(String),
}

impl std::fmt::Display for TailscaleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TailscaleError::Missing => write!(formatter, "Tailscale is not installed (the `tailscale` command was not found)"),
            TailscaleError::NotRunning(state) => write!(formatter, "Tailscale is not connected (state: {state})"),
            TailscaleError::MagicDnsDisabled => write!(formatter, "MagicDNS is off for this tailnet"),
            TailscaleError::HttpsCertificatesDisabled => write!(formatter, "HTTPS Certificates are off for this tailnet"),
            TailscaleError::ServeFailed { https_port } => write!(formatter, "`tailscale serve --bg --https={https_port}` failed"),
            TailscaleError::Declined => write!(formatter, "cancelled"),
            TailscaleError::ConsentRequired { .. } => write!(formatter, "needs your consent"),
            TailscaleError::ServePortTaken { https_port, handlers, .. } => write!(formatter, "tailscale serve already uses HTTPS {https_port} ({handlers})"),
            TailscaleError::ServeChanged { https_port, handlers } => write!(formatter, "tailscale serve HTTPS {https_port} now serves {handlers}"),
            TailscaleError::Failed(message) | TailscaleError::Io(message) | TailscaleError::InvalidArguments(message) => write!(formatter, "{message}"),
        }
    }
}

impl TailscaleError {
    /// 給使用者的說明：發生什麼、為什麼，最後一段 `Next:` 是下一步(`rerun` 是重跑的完整指令)。
    pub fn explain(&self, rerun: &str) -> String {
        const DNS_SETTINGS: &str = "https://login.tailscale.com/admin/dns";
        let then_rerun = format!("then run it again:\n  {rerun}");
        match self {
            TailscaleError::Missing => format!(
                "Tailscale is not installed (the `tailscale` command was not found). \
                 The HTTPS address is set up through `tailscale serve`, so it needs Tailscale.\n\
                 Next: install Tailscale from https://tailscale.com/download, sign in, {then_rerun}"
            ),
            TailscaleError::NotRunning(state) => format!(
                "Tailscale is not connected (state: {state}). The HTTPS address only works while this machine is on your tailnet.\n\
                 Next: run `tailscale up` and sign in, {then_rerun}"
            ),
            TailscaleError::MagicDnsDisabled => format!(
                "MagicDNS is off for this tailnet. The HTTPS address is this machine's MagicDNS name, so it needs MagicDNS.\n\
                 Next: turn on MagicDNS at {DNS_SETTINGS}, {then_rerun}"
            ),
            TailscaleError::HttpsCertificatesDisabled => format!(
                "HTTPS Certificates are off for this tailnet. `tailscale serve` needs them to get an HTTPS certificate for this machine.\n\
                 Next: click \"Enable HTTPS\" under HTTPS Certificates at {DNS_SETTINGS}, {then_rerun}"
            ),
            TailscaleError::ServeFailed { https_port } => format!(
                "`tailscale serve --bg --https={https_port}` failed (see its output above).\n\
                 On Linux, allow your account to change serve settings first: sudo tailscale set --operator=$USER\n\
                 Next: fix the problem above, {then_rerun}"
            ),
            TailscaleError::Declined => "Cancelled; nothing was changed.".to_owned(),
            TailscaleError::ConsentRequired { notice } => format!(
                "{notice}\n\nThis needs your consent and cannot ask (no terminal, CI, or --json), so nothing was changed.\n\
                 Next: to agree, run it again with --yes:\n  {rerun}"
            ),
            TailscaleError::ServePortTaken {
                https_port,
                handlers,
                available,
            } => {
                let without_taken_port = rerun.strip_suffix(&format!(" --https-port {https_port}")).unwrap_or(rerun);
                let next = match available {
                    Some(available) => format!("Next: use HTTPS {available} instead:\n  {without_taken_port} --https-port {available}"),
                    None => format!(
                        "Next: pick a free HTTPS port (`tailscale serve status` lists the ones in use) and run:\n  {without_taken_port} --https-port <port>"
                    ),
                };
                format!(
                    "tailscale serve already uses HTTPS {https_port} for another service:\n  {handlers}\n\
                     Purrdr does not change existing tailscale serve settings.\n\
                     {next}\n\
                     Or, if you no longer need that service, remove it with `tailscale serve --https={https_port} off` and run:\n  {rerun}"
                )
            }
            TailscaleError::ServeChanged { https_port, handlers } => {
                format!("tailscale serve HTTPS {https_port} now serves {handlers}, left unchanged")
            }
            TailscaleError::Failed(message) => format!(
                "Tailscale returned an error: {message}\n\
                 Next: check Tailscale with `tailscale status`, {then_rerun}"
            ),
            TailscaleError::Io(message) => format!("{message}\nNext: fix the problem above, {then_rerun}"),
            TailscaleError::InvalidArguments(message) => message.clone(),
        }
    }

    /// 機器可讀的錯誤種類(`--json` 的 `error.kind`)。
    pub fn kind(&self) -> &'static str {
        match self {
            TailscaleError::Missing => "tailscale_missing",
            TailscaleError::NotRunning(_) => "tailscale_not_running",
            TailscaleError::MagicDnsDisabled => "magic_dns_disabled",
            TailscaleError::HttpsCertificatesDisabled => "https_certificates_disabled",
            TailscaleError::ServeFailed { .. } => "serve_failed",
            TailscaleError::Declined => "declined",
            TailscaleError::ConsentRequired { .. } => "consent_required",
            TailscaleError::ServePortTaken { .. } => "https_port_taken",
            TailscaleError::ServeChanged { .. } => "serve_changed",
            TailscaleError::Failed(_) => "tailscale_error",
            TailscaleError::Io(_) => "io_error",
            TailscaleError::InvalidArguments(_) => "invalid_arguments",
        }
    }
}
