# Orca 1.4.319 的連線資料

- `handshake.json`:以 Orca 1.4.319 原始碼的 `PairedE2EEV2ClientSession` 與 `DesktopMobileE2EEV2Session` 產生的加密連線(E2EE v2、`aes-256-gcm`)向量。金鑰與亂數是固定的測試值(每個 byte 相同),不是任何人的憑證。
- `status.json`:對隔離的 Orca 1.4.319(macOS、`orca serve`)以手機範圍的配對裝置呼叫 `status.get` 錄下的 `result`;識別碼、電腦名稱與指紋已換成假值,機型已移除。
