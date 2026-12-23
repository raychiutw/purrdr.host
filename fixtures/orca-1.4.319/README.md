# Orca 1.4.319 的連線資料

- `handshake.json`:以 Orca 1.4.319 原始碼的 `PairedE2EEV2ClientSession` 與 `DesktopMobileE2EEV2Session` 產生的加密連線(E2EE v2、`aes-256-gcm`)向量。金鑰與亂數是固定的測試值(每個 byte 相同),不是任何人的憑證。`orca_to_client_terminal` 是同一條連線上接著送的一則終端機 frame(以 `encodeTerminalStreamFrame` 與 `sealBinary` 產生)與它後面的文字訊息。
- `status.json`:對隔離的 Orca 1.4.319(macOS、`orca serve`)以手機範圍的配對裝置呼叫 `status.get` 錄下的 `result`;識別碼、電腦名稱與指紋已換成假值,機型已移除。
- `chat.claude.jsonl`、`chat.codex.jsonl`:對隔離的 Orca 1.4.319 以手機範圍的配對裝置呼叫 `agentSession.subscribe`,錄下 Claude Code 與 Codex 各一段 chat 的事件(一行一個)。包含一般回覆、逐字更新、工具呼叫、提問、核准(同意與拒絕)與中斷。識別碼、時間、路徑、電腦名稱與對話內容已換成假值,只帶用量的空事件已移除。

`agent.list`、`agentSession.subscribeStatus` 與 `terminal.*` 沒有錄音,假的 Orca(`tests/support/fake_orca.rs`)依 Orca 1.4.319 原始碼的形狀回答。
