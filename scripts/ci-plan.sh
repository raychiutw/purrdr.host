#!/bin/sh
# 決定這次 CI 要在哪些平台跑測試。在 checkout(fetch-depth: 2)之後執行。
# 環境變數:
#   EVENT     觸發的事件(github.event_name)
#   BASE_REF  PR 要併入的分支
#   VERIFIED  scripts/verified-tree.sh 的結果,只對 push 有效
# 輸出到 $GITHUB_OUTPUT:
#   platforms  要跑的平台(JSON 陣列,依序跑;空的代表不必跑)
#   complete   是不是每個平台都跑
#   every      所有的平台
#
#   push                          → 三個平台;tree 已由 PR 的完整 CI 驗證才不跑。只改文件也一樣:
#                                     前一個 push 可能是紅的,這次的 tree 帶著它的程式碼
#   只改文件,往 master 或整合分支的 PR → 不跑。疊在別的分支上的不算:之後改成往 master 時
#                                     差異會多出那個分支的程式,GitHub 卻不會重跑
#   往整合分支(integration/*)的 PR  → 只跑 Linux;整合分支最後往 master 的 PR 會跑全部
#   其他,包括任何判斷不了的情形       → 三個平台
set -u

all='["ubuntu-24.04","windows-2025","macos-26-intel"]'

finish() { # <平台> <理由>
  echo "要跑的平台:$1($2)"
  if [ "$1" = "$all" ]; then complete=true; else complete=false; fi
  printf 'platforms=%s\ncomplete=%s\nevery=%s\n' "$1" "$complete" "$all" >> "$GITHUB_OUTPUT"
  exit 0
}

# PR 改到的檔案,一行一個;看不出來就失敗。改名要兩邊都列,不然把程式移進 docs/ 會被當成只改文件。
changed_files() {
  # checkout 的是 GitHub 把 PR 併入 base 的試合併 commit,第一個 parent 是 base。
  git rev-parse -q --verify 'HEAD^2' > /dev/null || return 1
  git diff --name-only --no-renames 'HEAD^1' HEAD
}

# 沒有任何測試或建置會讀的檔案。fixtures/ 與 protocol/ 裡的 md 有測試在讀,不算文件;
# host-service/CHANGELOG.md 由版本說明那一步檢查,那一步每次都跑。
only_documents() {
  files="$(changed_files)" && [ -n "$files" ] || return 1
  ! printf '%s\n' "$files" | grep -Evq '^(docs/.*|AGENTS\.md|GLOSSARY\.md|README\.md|host-service/CHANGELOG\.md)$'
}

case "${EVENT:-}" in
  push) [ "${VERIFIED:-}" = true ] && finish '[]' "這個 tree 已由 PR 的完整 CI 驗證" ;;
  pull_request)
    case "${BASE_REF:-}" in
      master | integration/*) only_documents && finish '[]' "只改文件" ;;
    esac
    case "${BASE_REF:-}" in
      integration/*) finish '["ubuntu-24.04"]' "往整合分支的 PR" ;;
    esac
    ;;
esac
finish "$all" "完整驗證"
