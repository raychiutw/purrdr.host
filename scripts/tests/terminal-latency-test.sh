#!/bin/sh
# 終端機延遲量測腳本的測試(不起任何程序):scripts/terminal-latency-probe.mjs 的統計、WebSocket framing、ANSI 剝除,
# 與 scripts/terminal-latency.sh 的參數檢查和 --dry-run(確認只動暫存資料夾、不碰正式服務的埠)。
# 用法(repo 根目錄):scripts/tests/terminal-latency-test.sh
set -u

root="$(pwd)"
probe="$root/scripts/terminal-latency-probe.mjs"
script="$root/scripts/terminal-latency.sh"
failures=0

fail() {
  echo "FAIL: $1"
  failures=$((failures + 1))
}

# expect <說明> <預期> <實際>
expect() {
  [ "$2" = "$3" ] || fail "$1:預期 [$2],實際 [$3]"
}

# contains <說明> <子字串> <實際>
contains() {
  case "$3" in *"$2"*) ;; *) fail "$1:應包含 [$2]" ;; esac
}

stats() {
  printf '%s\n' "$@" | node "$probe" stats
}

expect "nearest-rank 百分位數(1..10)" '{"count":10,"p50_ms":5,"p95_ms":10,"min_ms":1,"max_ms":10,"mean_ms":5.5}' "$(stats 10 9 8 7 6 5 4 3 2 1)"
expect "一筆" '{"count":1,"p50_ms":3.25,"p95_ms":3.25,"min_ms":3.25,"max_ms":3.25,"mean_ms":3.25}' "$(stats 3.25)"
expect "沒有樣本" '{"count":0,"p50_ms":null,"p95_ms":null,"min_ms":null,"max_ms":null,"mean_ms":null}' "$(printf '' | node "$probe" stats)"
# 1..100:p50 是第 50 筆、p95 是第 95 筆。
expect "1..100 的 p50／p95" '"p50_ms":50,"p95_ms":95' "$(seq 1 100 | node "$probe" stats | sed 's/.*\("p50_ms":[^,]*,"p95_ms":[^,]*\).*/\1/')"
# 1..12:p95 的名次是 ceil(11.4) = 12(不是四捨五入的 11)。
expect "1..12 的 p50／p95 取上整名次" '"p50_ms":6,"p95_ms":12' "$(seq 1 12 | node "$probe" stats | sed 's/.*\("p50_ms":[^,]*,"p95_ms":[^,]*\).*/\1/')"
# 寫入端慢慢給資料(管線暫時沒資料):stats 不可因 EAGAIN 讀不到(purrdr.host#245)。
expect "分段慢速輸入的 p50／p95" '{"count":3,"p50_ms":2,"p95_ms":3,"min_ms":1,"max_ms":3,"mean_ms":2}' "$( (echo 1; sleep 0.3; echo 2; sleep 0.3; echo 3) | node "$probe" stats 2>&1)"
expect "framing 與 ANSI 自我測試" "selftest ok" "$(node "$probe" selftest)"

expect "不認得的子指令" "2" "$(node "$probe" frobnicate 2>/dev/null; echo $?)"
expect "measure 缺參數" "1" "$(node "$probe" measure --transport tcp 2>/dev/null; echo $?)"

dry="$(sh "$script" --dry-run --binary /nonexistent/purrdr-host-service)"
contains "dry-run 用複製出來的執行檔" "/nonexistent/purrdr-host-service → /tmp/purrdr-test-198." "$dry"
contains "dry-run 的 HOME 在暫存資料夾" "HOME=/tmp/purrdr-test-198." "$dry"
contains "dry-run 用獨立的 state-dir 與埠" "--port 47901 --session purrdr-test-198 --state-dir /tmp/purrdr-test-198." "$dry"
contains "dry-run 有 HTTPS 那組" "HTTPS:TLS 終止 127.0.0.1:47902 → 127.0.0.1:47901" "$dry"
contains "dry-run 有 SSH 那組" "bridge --port 47901" "$dry"
case "$dry" in *47820*) fail "dry-run 不應出現正式服務的埠 47820" ;; esac
case "$dry" in *.purrdr/host-service*) fail "dry-run 不應出現正式服務的資料夾" ;; esac

only_ssh="$(sh "$script" --dry-run --transport ssh)"
case "$only_ssh" in *HTTPS*) fail "--transport ssh 不應量 HTTPS" ;; esac

expect "拒絕正式服務的埠" "2" "$(sh "$script" --dry-run --port 47820 >/dev/null 2>&1; echo $?)"
expect "拒絕會讓 sshd 落在 47820 的埠" "2" "$(sh "$script" --dry-run --port 47818 >/dev/null 2>&1; echo $?)"
expect "拒絕特權埠" "2" "$(sh "$script" --dry-run --port 22 >/dev/null 2>&1; echo $?)"
expect "標記要以 purrdr-test- 開頭" "2" "$(sh "$script" --dry-run --marker herdr >/dev/null 2>&1; echo $?)"
expect "標記不能有特殊字元" "2" "$(sh "$script" --dry-run --marker 'purrdr-test-a b' >/dev/null 2>&1; echo $?)"
expect "不認得的傳輸" "2" "$(sh "$script" --dry-run --transport udp >/dev/null 2>&1; echo $?)"
expect "樣本數要是整數" "2" "$(sh "$script" --dry-run --samples ten >/dev/null 2>&1; echo $?)"

if [ "$failures" -gt 0 ]; then
  echo "$failures 項失敗"
  exit 1
fi
echo "全部通過"
