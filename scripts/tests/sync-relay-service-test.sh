#!/bin/sh
# scripts/sync-relay-service.sh --check-latest 的測試:來源是本機暫存的假 purrdr.server,不連網。
# 每個案例都要以 0 結束(只提醒,不擋合併),而且讀不到遠端時不能說成最新。
set -eu
cd "$(dirname "$0")/../.."
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail=0
bad() { echo "FAIL: $1"; fail=1; }

app="$work/app"
version_file="$app/host-service/relay-client/relay-service/VERSION"
mkdir -p "$app/scripts" "$(dirname "$version_file")"
cp scripts/sync-relay-service.sh "$app/scripts/"
old_sha=1111111111111111111111111111111111111111

# server <名稱> <relay/version.json 的內容>:建一個假的 purrdr.server(預設分支 master)。
server() {
  git init -q -b master "$work/$1"
  mkdir -p "$work/$1/relay"
  printf '%s\n' "$2" > "$work/$1/relay/version.json"
  git -C "$work/$1" add -A
  git -C "$work/$1" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -qm x
}
server current '{ "version": "2.0.1" }'
server major '{ "version": "2.10.0" }'
server garbage '{ "version": "2.0" }'
server broken 'not json'
server multiline '{ "version": "2.0.1\n::error::x" }'
git init -q -b master "$work/empty"

# check <名稱> <副本版本> <來源> <warning|notice|none> <輸出要有的字> [輸出不能有的字]
check() {
  name="$1"; level="$4"
  [ "$2" = - ] && rm -f "$version_file" || printf '# 註解\ncommit=%s\nrelay_version=%s\n' "$old_sha" "$2" > "$version_file"
  : > "$work/summary"
  status=0
  out="$(PATH="${fake_path:-$PATH}" PURRDR_SERVER_TIMEOUT="${limit:-30}" PURRDR_SERVER_REPO="$work/$3" GITHUB_ACTIONS=true GITHUB_STEP_SUMMARY="$work/summary" \
    sh "$app/scripts/sync-relay-service.sh" --check-latest 2>&1)" || status=$?
  [ "$status" -eq 0 ] || bad "$name:結束碼 $status"
  case "$level" in
    none) ! echo "$out" | grep -q '^::' || bad "$name:不該提醒:$out" ;;
    *) [ "$(echo "$out" | grep -c "^::$level")" = 1 ] && [ "$(echo "$out" | grep -c '^::')" = 1 ] || bad "$name:要剛好一則 ::$level:$out" ;;
  esac
  for place in "$out" "$(cat "$work/summary")"; do
    case "$place" in *"$5"*) ;; *) bad "$name:輸出與 job summary 都要有「$5」,得到:$place" ;; esac
    [ -z "${6:-}" ] || case "$place" in *"$6"*) bad "$name:不該有「$6」:$place" ;; esac
  done
}

check "最新" 2.0.1 current none "最新"
check "過期" 2.0.0 current warning "過期" "最新"
# 過期時要看得到兩邊的版本、commit 與要執行的指令。
sha="$(git -C "$work/current" rev-parse master)"
for text in 2.0.0 "$old_sha" 2.0.1 "$sha" scripts/sync-relay-service.sh; do
  grep -qF "$text" "$work/summary" || bad "過期:job summary 沒有 $text"
  echo "$out" | grep '^::warning' | grep -qF "$text" || bad "過期:warning 沒有 $text"
done
check "過期(逐段比數字,不比字串)" 2.9.0 major warning "過期" "最新"
check "本機比遠端新" 2.1.0 current notice "比 purrdr.server master 新" "過期"
check "本機比遠端新(逐段比數字)" 2.11.0 major notice "比 purrdr.server master 新" "過期"
check "連不到" 2.0.1 missing warning "無法確認" "最新"
check "遠端沒有 master" 2.0.1 empty warning "無法確認" "最新"
check "遠端版本格式不對" 2.0.1 garbage warning "無法確認" "最新"
check "遠端不是 JSON" 2.0.1 broken warning "無法確認" "最新"
check "遠端版本夾帶換行" 2.0.1 multiline warning "無法確認" "最新"
check "副本版本格式不對" 2.0.x current warning "無法確認" "最新"
check "沒有 VERSION" - current warning "無法確認" "最新"

# 連線卡住:時間到就放棄,不拖住 CI。
mkdir "$work/bin"
# 只有連線(fetch)卡住,其他指令照常。
printf '#!/bin/sh\ncase " $* " in *" fetch "*) exec sleep 60 ;; esac\nexec "%s" "$@"\n' "$(command -v git)" > "$work/bin/git"
chmod +x "$work/bin/git"
started="$(date +%s)"
fake_path="$work/bin:$PATH" limit=1
check "連線卡住" 2.0.1 current warning "無法確認" "最新"
unset fake_path limit
[ $(($(date +%s) - started)) -lt 30 ] || bad "連線卡住:沒有在時限內放棄"

# 在本機執行(不是 GitHub Actions)時是一般文字。
printf 'commit=%s\nrelay_version=2.0.0\n' "$old_sha" > "$version_file"
out="$(env -u GITHUB_ACTIONS -u GITHUB_STEP_SUMMARY PURRDR_SERVER_REPO="$work/current" sh "$app/scripts/sync-relay-service.sh" --check-latest 2>&1)" || bad "本機執行:結束碼不是 0"
case "$out" in ::*) bad "本機執行:不該印 workflow 指令:$out" ;; *過期*) ;; *) bad "本機執行:沒有說過期:$out" ;; esac

# job summary 寫不進去也不能失敗。
GITHUB_STEP_SUMMARY="$work/missing/summary" PURRDR_SERVER_REPO="$work/current" sh "$app/scripts/sync-relay-service.sh" --check-latest > /dev/null 2>&1 || bad "job summary 寫不進去:結束碼不是 0"

[ "$fail" -eq 0 ] || exit 1
echo "sync-relay-service: 全部通過"
