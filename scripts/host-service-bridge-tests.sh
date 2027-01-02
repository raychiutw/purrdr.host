#!/bin/sh
# 把走得到主機橋接的協定測試,改經 `purrdr-host-service bridge` 的 stdio 再跑一次(raychiutw/purrdr.host#119)。
# 用法:scripts/host-service-bridge-tests.sh(先跑過 `cargo test --workspace --locked`,這裡就不必再編譯)
#
# 只有 support::TestClient 會改走橋接,其他測試重跑一次的結果和直連完全相同,所以不跑。
# 新測試漏在這份清單外時,直連那一輪就會失敗(host-service/service/tests/support/bridge_round.rs)。
#
# - 一定要用 --workspace:只選 -p 時 serde_json 少了 codegen 開的 preserve_order,主機服務整個重編(raychiutw/purrdr.host#269)。
# - --skip 只給 main:harness = false 的測試會把它當成要跑的測試名稱。
set -eu

cd "$(dirname "$0")/../host-service"
export PURRDR_TEST_TRANSPORT=bridge

cargo test --workspace --locked --test main -- --skip relay_client
cargo test --workspace --locked --test transcript_large --test pane_terminal --test push_plugin --test agent_integration --test direct_push --test codex_usage --test claude_plan_usage --test terminal_replay --test relay_client_usage
