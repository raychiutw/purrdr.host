#!/bin/sh
# 終端機延遲量測(raychiutw/purrdr.host#198):在這台機器起一份**暫時的**主機服務與隔離的 herdr session,
# 對 shell Pane 送 N 次按鍵，量「輸入」到「回顯的 pane.terminal.frame」的 p50／p95,HTTPS 與 SSH 各一組。
# 量測方式、限制與基準數字見 docs/terminal-latency.md。
#
# 用法(repo 根目錄):
#   scripts/terminal-latency.sh [--binary <主機服務執行檔>] [--transport all|https|ssh] [--samples <N>] [--warmup <N>]
#                               [--interval-ms <N>] [--port <埠>] [--marker <標記>] [--output <檔>] [--keep] [--dry-run]
#
#   --binary      要量的主機服務執行檔(會**複製**到暫存資料夾再執行);預設
#                 ${CARGO_TARGET_DIR:-host-service/target}/release/purrdr-host-service。
#   --transport   all(預設)、https 或 ssh。
#   --samples     每組計入統計的按鍵數(預設 100);--warmup 先送幾次不計(預設 5)。
#   --interval-ms 每次按鍵之間的間隔(預設 100,模擬打字)。
#   --port        暫時主機服務的埠(預設 47901);TLS 終止用 <埠>+1,sshd 用 <埠>+2。不能是正式服務的 47820。
#   --marker      暫存資料夾、herdr session 的名稱標記(預設 purrdr-test-198);清理時以它掃指令列。
#   --output      把每組結果(一行一個 JSON)另存到這個檔案。
#   --keep        結束時保留暫存資料夾(除錯用;程序一樣會結束)。
#   --dry-run     只印出會做的步驟，不執行任何東西。
#
# 隔離(AGENTS.md「在真主機上跑暫時的主機服務」):執行檔是複製出來的、--state-dir 與 HOME／XDG_CONFIG_HOME
# 都指到暫存資料夾，herdr 是暫存家目錄底下的獨立 session;SSH 那組用暫存的 sshd(只聽 127.0.0.1、暫時金鑰)。
# 不碰正式服務(埠 47820、~/.purrdr/host-service/)與使用者的 herdr session,結束時只清自己啟動、指令列含標記的程序。
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
probe="$root/scripts/terminal-latency-probe.mjs"

binary="${CARGO_TARGET_DIR:-$root/host-service/target}/release/purrdr-host-service"
transport="all"
samples=100
warmup=5
interval=100
port=47901
marker="purrdr-test-198"
output=""
keep=0
dry_run=0

usage() {
  sed -n '5,8p' "$0" | sed 's/^# //' >&2
  exit 2
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary) binary="${2:?}"; shift 2 ;;
    --transport) transport="${2:?}"; shift 2 ;;
    --samples) samples="${2:?}"; shift 2 ;;
    --warmup) warmup="${2:?}"; shift 2 ;;
    --interval-ms) interval="${2:?}"; shift 2 ;;
    --port) port="${2:?}"; shift 2 ;;
    --marker) marker="${2:?}"; shift 2 ;;
    --output) output="${2:?}"; shift 2 ;;
    --keep) keep=1; shift ;;
    --dry-run) dry_run=1; shift ;;
    -h | --help) usage ;;
    *) echo "不認得的參數:$1" >&2; usage ;;
  esac
done

case "$transport" in all | https | ssh) ;; *) echo "--transport 要是 all、https 或 ssh:$transport" >&2; exit 2 ;; esac
for value in "$samples" "$warmup" "$interval" "$port"; do
  case "$value" in '' | *[!0-9]*) echo "數字參數要是非負整數:$value" >&2; exit 2 ;; esac
done
case "$marker" in purrdr-test-*) ;; *) echo "--marker 要以 purrdr-test- 開頭(清理時靠它認出自己的程序):$marker" >&2; exit 2 ;; esac
case "$marker" in *[!A-Za-z0-9_-]*) echo "--marker 只能有英數、底線與連字號:$marker" >&2; exit 2 ;; esac
tls_port=$((port + 1))
sshd_port=$((port + 2))
for value in "$port" "$tls_port" "$sshd_port"; do
  if [ "$value" -eq 47820 ] || [ "$value" -lt 1024 ] || [ "$value" -gt 65535 ]; then
    echo "埠 $value 不能用(不碰正式服務的 47820,也不用特權埠)" >&2
    exit 2
  fi
done

if [ "$dry_run" -eq 1 ]; then
  tmp="/tmp/$marker.XXXXXX"
else
  tmp="$(mktemp -d "/tmp/$marker.XXXXXX")"
  tmp="$(cd "$tmp" && pwd -P)"
fi
home="$tmp/home"
state="$tmp/state"
copy="$tmp/bin/purrdr-host-service"
token_file="$tmp/token"

# 暫時程序都用這組環境:家目錄與 herdr 設定位置指到暫存資料夾。
isolated() {
  HOME="$home" USERPROFILE="$home" XDG_CONFIG_HOME="$home/.config" SHELL=/bin/zsh PURRDR_AUTO_UPDATE=0 "$@"
}
herdr_isolated() {
  isolated herdr --session "$marker" "$@"
}

step() {
  echo "== $*" >&2
}

if [ "$dry_run" -eq 1 ]; then
  cat <<EOF
暫存資料夾:$tmp(HOME=$home,XDG_CONFIG_HOME=$home/.config)
複製執行檔:$binary → $copy
herdr:HOME=$home herdr --session $marker server;workspace create 取得 shell Pane
主機服務:HOME=$home $copy --port $port --session $marker --state-dir $state
裝置權杖:$copy ssh-pair --state-dir $state(寫到 $token_file)
EOF
  if [ "$transport" != ssh ]; then
    echo "HTTPS:TLS 終止 127.0.0.1:$tls_port → 127.0.0.1:$port(暫時自簽憑證),node $probe measure --transport tls --port $tls_port"
  fi
  if [ "$transport" != https ]; then
    echo "SSH:暫時 sshd 127.0.0.1:$sshd_port(暫時金鑰),node $probe measure --transport ssh -- ssh … $copy bridge --port $port"
  fi
  echo "樣本:每組 $samples 次(先送 $warmup 次不計),間隔 $interval ms"
  echo "清理:停 herdr session ${marker}、結束指令列含 $tmp 的程序、刪除 $tmp"
  exit 0
fi

for command in node herdr openssl ssh ssh-keygen; do
  command -v "$command" >/dev/null 2>&1 || { echo "找不到 $command" >&2; exit 1; }
done
sshd_path="$(command -v sshd 2>/dev/null || echo /usr/sbin/sshd)"
if [ "$transport" != https ] && [ ! -x "$sshd_path" ]; then
  echo "找不到 sshd(SSH 那組需要):$sshd_path" >&2
  exit 1
fi
[ -x "$binary" ] || { echo "找不到主機服務執行檔:$binary(先 cargo build --release -p purrdr-host-service 或用 --binary)" >&2; exit 1; }
for value in "$port" "$tls_port" "$sshd_port"; do
  if nc -z 127.0.0.1 "$value" >/dev/null 2>&1; then
    echo "埠 $value 已有程序在用，換 --port" >&2
    exit 1
  fi
done

service_pid=""
proxy_pid=""
cleanup() {
  status=$?
  set +e
  step "清理"
  [ -n "$proxy_pid" ] && kill "$proxy_pid" 2>/dev/null
  [ -f "$tmp/sshd/sshd.pid" ] && kill "$(cat "$tmp/sshd/sshd.pid")" 2>/dev/null
  [ -n "$service_pid" ] && kill "$service_pid" 2>/dev/null
  herdr_isolated server stop >/dev/null 2>&1
  sleep 1
  # 指令列含暫存資料夾路徑或 session 標記的，都是這支腳本啟動的。
  pkill -f "$tmp" 2>/dev/null
  pkill -f -- "--session $marker" 2>/dev/null
  sleep 0.5
  pkill -9 -f "$tmp" 2>/dev/null
  pkill -9 -f -- "--session $marker" 2>/dev/null
  if [ "$keep" -eq 1 ]; then
    echo "保留暫存資料夾:$tmp" >&2
  else
    rm -rf "$tmp"
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

wait_until() { # wait_until <秒> <指令…>
  limit=$(($1 * 10)); shift
  while ! "$@" >/dev/null 2>&1; do
    limit=$((limit - 1))
    [ "$limit" -gt 0 ] || return 1
    sleep 0.1
  done
}
json_field() { # json_field <JS 運算式,x 為解析後的物件>:從 stdin 的 JSON 取值
  node -e "let s='';process.stdin.on('data',d=>s+=d).on('end',()=>{const x=JSON.parse(s);process.stdout.write(String($1))})"
}

step "暫存資料夾 $tmp"
mkdir -p "$home/.config" "$state" "$tmp/bin"
chmod 700 "$tmp"
# zsh 沒有 .zshrc 會跳出新使用者精靈;給一個只有固定提示字元的設定。
printf "PROMPT='%%# '\nunsetopt PROMPT_SP\n" >"$home/.zshrc"
cp "$binary" "$copy"
chmod 755 "$copy"
version="$("$copy" --version)"

step "隔離的 herdr session $marker"
(cd "$tmp" && isolated herdr --session "$marker" server >"$tmp/herdr.log" 2>&1 &)
wait_until 10 herdr_isolated workspace list || { echo "herdr server 沒起來" >&2; cat "$tmp/herdr.log" >&2; exit 1; }
pane="$(herdr_isolated workspace create --cwd "$tmp" --label "$marker" | json_field 'x.result.root_pane.pane_id')"
sleep 1

step "暫時主機服務 $version(埠 $port)"
(cd "$tmp" && exec env HOME="$home" USERPROFILE="$home" XDG_CONFIG_HOME="$home/.config" SHELL=/bin/zsh PURRDR_AUTO_UPDATE=0 \
  "$copy" --port "$port" --session "$marker" --state-dir "$state" >"$tmp/service.log" 2>&1) &
service_pid=$!
wait_until 15 nc -z 127.0.0.1 "$port" || { echo "主機服務沒起來" >&2; cat "$tmp/service.log" >&2; exit 1; }
printf '{"device_name":"%s"}' "$marker" | isolated "$copy" ssh-pair --state-dir "$state" | json_field 'x.device_token' >"$token_file"
chmod 600 "$token_file"

results="$tmp/results.jsonl"
: >"$results"
measure() { # measure <label> <transport> <參數…>
  label="$1"; transport_name="$2"; shift 2
  step "量測 $label"
  node "$probe" measure --label "$label" --transport "$transport_name" --token-file "$token_file" --pane "$pane" \
    --samples "$samples" --warmup "$warmup" --interval-ms "$interval" "$@" | tee "$tmp/$label.out" | sed '$d'
  tail -n 1 "$tmp/$label.out" >>"$results"
}

if [ "$transport" != ssh ]; then
  # HTTPS:本機以暫時自簽憑證做 TLS 終止再轉給主機服務(模擬 Tailscale Serve 的 TLS 那一段，不含 tailnet 網路)。
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 -subj /CN=localhost \
    -keyout "$tmp/tls.key" -out "$tmp/tls.crt" >/dev/null 2>&1
  (exec node "$probe" tls-proxy --listen-port "$tls_port" --target-port "$port" --cert "$tmp/tls.crt" --key "$tmp/tls.key" \
    </dev/null 2>"$tmp/tls-proxy.log") &
  proxy_pid=$!
  wait_until 10 nc -z 127.0.0.1 "$tls_port" || { echo "TLS 終止沒起來" >&2; cat "$tmp/tls-proxy.log" >&2; exit 1; }
  measure https tls --port "$tls_port" --ca "$tmp/tls.crt" --servername localhost
fi

if [ "$transport" != https ]; then
  # SSH:暫時的 sshd(只聽 127.0.0.1、暫時的主機金鑰與用戶端金鑰),遠端指令是複製出來的執行檔的 bridge。
  mkdir -p "$tmp/sshd"
  ssh-keygen -q -t ed25519 -N '' -f "$tmp/sshd/host_key"
  ssh-keygen -q -t ed25519 -N '' -f "$tmp/sshd/client_key"
  cp "$tmp/sshd/client_key.pub" "$tmp/sshd/authorized_keys"
  chmod 600 "$tmp/sshd/authorized_keys"
  cat >"$tmp/sshd/sshd_config" <<EOF
Port $sshd_port
ListenAddress 127.0.0.1
HostKey $tmp/sshd/host_key
AuthorizedKeysFile $tmp/sshd/authorized_keys
PidFile $tmp/sshd/sshd.pid
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes
UsePAM no
StrictModes no
EOF
  "$sshd_path" -f "$tmp/sshd/sshd_config" -E "$tmp/sshd/sshd.log"
  wait_until 10 nc -z 127.0.0.1 "$sshd_port" || { echo "sshd 沒起來" >&2; cat "$tmp/sshd/sshd.log" >&2; exit 1; }
  measure ssh ssh -- ssh -F /dev/null -T -i "$tmp/sshd/client_key" -o IdentitiesOnly=yes -o BatchMode=yes \
    -o StrictHostKeyChecking=no -o UserKnownHostsFile="$tmp/sshd/known_hosts" -o LogLevel=ERROR -p "$sshd_port" 127.0.0.1 \
    "$copy" bridge --port "$port"
fi

step "結果(主機服務 $version,$(herdr --version 2>/dev/null))"
cat "$results"
if [ -n "$output" ]; then
  cp "$results" "$output"
fi
