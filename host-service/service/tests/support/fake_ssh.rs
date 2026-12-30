//! 假的 `ssh`:照選項核對主機金鑰,然後在本機以 shell 執行要求的遠端指令;不連任何地方。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use purrdr_relay_client::{SshSettings, TailscaleSignIn, TailscaleSignIns};
use tempfile::TempDir;

pub const FINGERPRINT: &str = "SHA256:t10N2SG18Zfy+Gs64GmYImqgvput+6RGeimy1XPmwIU";
const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIp/vG2s3eo061GPoanCYj1EsvY9O3WNZlIMUyg2/jLZ";
pub const ANOTHER_FINGERPRINT: &str = "SHA256:MBY+XLIpgJCOoGHkbt/a6bbGtc57tI1YYj8w8mlUJ+A";
const ANOTHER_HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPCB9XIwA1iKBkOS7LuPoxqFXEti+BhbW6BWo6YMjUOz";

const SCRIPT: &str = r#"
printf '%s %s\n' "$$" "$*" >> "$D/runs"
port=22
refuse() { printf '%s\n' "$1" >> "$log"; exit 255; }
unverified() { refuse 'Host key verification failed.'; }
while [ "$1" != -- ]; do
  case $1 in
    -E) log=$2; shift ;;
    -G) describes=yes ;;
    -p) port=$2; shift ;;
    -o) case $2 in
          StrictHostKeyChecking=*) checking=${2#*=} ;;
          UserKnownHostsFile=*) known=${2#*=} ;;
          PreferredAuthentications=*) methods=${2#*=} ;;
          LogLevel=*) level=${2#*=} ;;
        esac; shift ;;
  esac
  shift
done
[ "$LC_ALL" = C ] || refuse 'not in English'
host=${2##*@}
[ -f "$D/config" ] && . "$D/config"
if [ "$describes" = yes ]; then
  [ -f "$D/bad_config" ] && refuse "$(cat "$D/bad_config")"
  printf 'host %s\nuser me\nhostname %s\nport %s\n' "${2##*@}" "$host" "$port"
  [ -n "$key_alias" ] && printf 'hostkeyalias %s\n' "$key_alias"
  exit 0
fi
name=$host
[ "$port" = 22 ] || name="[$host]:$port"
name=${key_alias:-$name}
if [ -f "$D/stuck" ]; then sleep 600 & printf '%s jump\n' "$!" >> "$D/runs"; sleep 600; fi
[ -f "$D/unreachable" ] && refuse "$(cat "$D/unreachable")"
server=$(cat "$D/host_key")
[ "$level" = DEBUG1 ] && echo "debug1: Server host key: ssh-ed25519 $(cat "$D/fingerprint")" >> "$log"
recorded=$(awk -v name="$name" '$1 == name { print $2, $3 }' "${known:-$D/user_known_hosts}")
if [ -z "$recorded" ]; then
  case $checking in
    accept-new) echo "$name $server" >> "$known" ;;
    yes) echo 'No ED25519 host key is known for studio and you have requested strict checking.' >> "$log"; unverified ;;
    *) [ -f "$D/other_kind_recorded" ] && echo 'WARNING: RSA key found for host studio' >> "$log"; unverified ;;
  esac
elif [ "$recorded" != "$server" ]; then
  echo '@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @' >> "$log"
  unverified
fi
[ -f "$D/banner" ] && cat "$D/banner" >&2
if [ -f "$D/sign_in" ] && [ ! -f "$D/signed_in" ]; then
  case $3 in
    *"$(cat "$D/sign_in_only_for" 2>/dev/null)"*)
      cat "$D/sign_in" >&2
      while [ ! -f "$D/signed_in" ]; do sleep 0.05; done
      [ -f "$D/silent" ] || echo '# Authentication checked with Tailscale SSH.' >&2 ;;
  esac
fi
[ -f "$D/turned_away" ] && { cat "$D/turned_away" >&2; refuse 'me@studio: Permission denied ().'; }
[ "$methods" = none ] && refuse 'me@studio: Permission denied (publickey).'
[ -f "$D/refused" ] && refuse "$(cat "$D/refused")"
echo "$3" >> "$D/logins"
cat "$D/greeting"
[ -f "$D/environment" ] && . "$D/environment"
if [ -f "$D/cut" ]; then
  case $3 in
    *install.sh*)
      rm "$D/cut"
      (cd "$D/home" && HOME=$D/home PATH=$D/bin:$PATH sh -c "$3") > /dev/null 2>&1 &
      sleep 0.5
      echo 'client_loop: send disconnect: Broken pipe' >> "$log"
      exit 255 ;;
  esac
fi
cd "$D/home" && HOME=$D/home PATH=$D/bin:$PATH exec sh -c "$3"
"#;

const POWERSHELL: &str = r#"
[ "$1 $2 $3 $4" = '-NoLogo -NoProfile -NonInteractive -EncodedCommand' ] || exit 64
script=$(printf %s "$5" | base64 -d | tr -d '\000')
printf '%s\n' "$script" >> "$D/powershell"
program=$HOME/.purrdr/host-service/bin/purrdr-host-service
[ -f "$program" ] || exit 127
case $script in
  *"& \$h '--version'"*) exec "$program" --version ;;
  *"& \$h 'bridge'"*) exec "$program" bridge ;;
  *"& \$h 'ssh-pair'"*) exec "$program" ssh-pair ;;
esac
exit 64
"#;

/// Tailscale 的登入頁。
const SIGN_IN_PAGE: &str = "https://login.tailscale.com/a/l1a2b3c4d5";

pub struct FakeSsh {
    directory: TempDir,
}

impl FakeSsh {
    /// 登入得了的主機,使用者的 `known_hosts` 已經有它;主機服務的資料在 `state`。
    pub fn to_host_at(state: &Path) -> FakeSsh {
        let ssh = FakeSsh {
            directory: tempfile::tempdir().unwrap(),
        };
        for directory in ["home/.purrdr/host-service/bin", "bin"] {
            fs::create_dir_all(ssh.path(directory)).unwrap();
        }
        ssh.script("ssh", SCRIPT);
        let program = env!("CARGO_BIN_EXE_purrdr-host-service");
        ssh.script(
            "home/.purrdr/host-service/bin/purrdr-host-service",
            &format!("exec '{program}' \"$@\" --state-dir '{}'\n", state.display()),
        );
        ssh.write("host_key", HOST_KEY);
        ssh.write("fingerprint", FINGERPRINT);
        ssh.write("user_known_hosts", &format!("studio {HOST_KEY}\n[studio]:2222 {HOST_KEY}\n"));
        ssh.write("greeting", "");
        ssh
    }

    pub fn settings(&self) -> SshSettings {
        SshSettings::new(self.known_hosts()).with_program(self.path("ssh"))
    }

    /// Purrdr 自己的檔案。
    pub fn known_hosts(&self) -> PathBuf {
        self.path("purrdr/known_hosts")
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    pub fn write(&self, name: &str, content: &str) {
        fs::write(self.path(name), content).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    pub fn remove(&self, name: &str) {
        fs::remove_file(self.path(name)).unwrap();
    }

    /// 由另一個程序寫檔:自己寫的話,同時跑的測試啟動程式時會帶著還開著的檔案,Linux 就不讓它執行(ETXTBSY)。
    pub fn script(&self, name: &str, content: &str) {
        let content = format!("#!/bin/sh\nD='{}'\n{content}", self.directory.path().display());
        let mut writing = Command::new("sh");
        writing
            .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(self.path(name))
            .arg(content);
        assert!(writing.status().unwrap().success());
    }

    /// 使用者沒連過這台主機。
    pub fn is_new_to_the_user(&self) {
        self.write("user_known_hosts", "");
    }

    /// 使用者的 `ssh` 設定:看得到、改得了 `$host`、`$port` 與 `$key_alias` 的 shell 指令。
    pub fn is_configured(&self, config: &str) {
        self.write("config", config);
    }

    /// 主機換了金鑰。
    pub fn changes_host_key(&self) {
        self.write("host_key", ANOTHER_HOST_KEY);
        self.write("fingerprint", ANOTHER_FINGERPRINT);
    }

    /// Windows 主機;`uname` 是登入 shell 執行 `uname` 的結果。
    pub fn is_windows(&self, uname: &str) {
        self.script("bin/uname", uname);
        self.script("bin/powershell.exe", POWERSHELL);
    }

    /// Tailscale SSH 要使用者先在瀏覽器登入。
    pub fn wants_a_tailscale_sign_in(&self) {
        let banner = format!("# Tailscale SSH requires an additional check.\n# To authenticate, visit: {SIGN_IN_PAGE}\n");
        self.write("sign_in", &banner);
    }

    /// 只有遠端指令有 `command` 的那幾次要登入。
    pub fn wants_a_tailscale_sign_in_only_for(&self, command: &str) {
        self.write("sign_in_only_for", command);
        self.wants_a_tailscale_sign_in();
    }

    /// 使用者看到登入頁,在瀏覽器登入完;之後也不必再登入。
    pub async fn sign_in(&self, sign_ins: &mut TailscaleSignIns) -> TailscaleSignIn {
        let asked = sign_ins.next().await.unwrap();
        assert_eq!(asked.url(), SIGN_IN_PAGE);
        self.write("signed_in", "");
        asked.over().await;
        asked
    }

    /// 網路斷了:停掉最後執行、還開著的那一個 `ssh`,連同它執行的遠端指令;外層的 shell 不一定換成遠端指令,只停它不會斷線。
    pub fn is_cut_off(&self) {
        let last = self.processes().pop().unwrap();
        let group = format!("-{last}");
        assert!(Command::new("kill").args(["-s", "KILL", "--", &group]).status().unwrap().success());
    }

    /// 登入成功的次數。
    pub fn logins(&self) -> usize {
        self.read("logins").lines().count()
    }

    /// 執行過的程序。
    pub fn processes(&self) -> Vec<String> {
        let runs = self.read("runs");
        runs.lines().filter_map(|run| run.split(' ').next()).map(str::to_owned).collect()
    }
}
