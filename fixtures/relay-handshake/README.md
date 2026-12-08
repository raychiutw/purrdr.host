# 中繼握手測試向量

`vectors.json` 是中繼端對端握手(raychiutw/purrdr.host#219、ADR-0027)的測試向量:固定所有亂數後,握手每一步的位元組。iOS 端用同一份檔案對拍。

## 內容

- `inputs`:主機靜態私鑰與公鑰、`host_fingerprint`(公鑰的 SHA-256 小寫 hex,即 QR 的 `host_fingerprint`)、app 的 ML-KEM-768 種子(FIPS 203 的 `d ∥ z`,64 bytes)與公鑰、主機封裝用的 `m`(32 bytes)、雙方 Noise 臨時私鑰、裝置權杖。
- `cases`:
  - `success`、`success_with_extra_suites`:握手成功,含 `kem_shared_secret`、`prologue`、Noise 第一則與第二則、`handshake_hash`,以及傳輸模式的第一個密文(app 的 Auth 訊息、主機的文字訊息)。
  - `fingerprint_mismatch`:app 手上的 QR 指紋不是這台主機的(`qr_host_fingerprint`)。`outcome` 為 `app_aborted_before_noise_message_1`(`app_abort_reason` 為 `host_fingerprint_mismatch`):app 在第 2 步驗不過就中止,**不產生也不送 Noise 第一則**,所以案例沒有 `noise_message_1`,主機看不到任何 Noise 訊息。
  - `relay_added_a_suite`、`relay_reordered_suites`:中繼服務動了主機看到的 suites 列表(主機仍選得到同一個 suite)。`outcome` 為 `handshake_failed`:app 的 Noise 第一則主機解不開。這兩例的主機端 prologue 與 app 端不同,是 prologue 綁定整份 suites 的證據。
- 所有位元組欄位是小寫 hex;`hello_*`、`host_reply` 是明文 JSON 原文。
- 傳輸模式的明文是 `[種類 1 byte][內容]`(0 文字分段、1 文字結尾、2 ping、3 pong、4 close、5 auth),再以 Noise 傳輸模式加密;計數器從 0 起算,Auth 為 app 的第 0 則。

## 對拍方式(app 端)

1. 用 `app_kem_seed_d_z` 產生 ML-KEM-768 金鑰,公鑰應等於 `app_kem_public_key`。
2. 以 `hello_sent_by_app` 為第一則明文;主機的明文回覆 `host_reply` 是 `{"v":1,"suite":…,"kem_ciphertext":…,"host_public_key":"<64 位小寫 hex>"}`(欄位順序固定,`host_public_key` 是主機 32 bytes Noise 靜態公鑰,恆定帶上)。**app 配對時只有 QR 的指紋,Noise 遠端靜態公鑰取自 `host_reply.host_public_key`**:先驗 SHA-256(該 32 bytes) 等於 QR 的 `host_fingerprint`(向量的 `inputs.host_fingerprint`),不符就中止、不送 Noise 第一則(`fingerprint_mismatch`);沒有這個欄位也不能開始握手。prologue 編碼不受影響。解封裝 `host_reply.kem_ciphertext` 應得 `kem_shared_secret`。
3. 依 ADR-0027 的編碼算 prologue,應等於 `prologue`(失敗案例是 `app_prologue`)。
4. 用 `Noise_NKpsk0_25519_ChaChaPoly_SHA256`(PSK 在位置 0、遠端靜態公鑰是驗過指紋的 `host_reply.host_public_key`,等於 `host_static_public`、臨時私鑰固定為 `app_noise_ephemeral_secret`)產生第一則,應等於 `noise_message_1`;讀 `noise_message_2` 後 handshake hash 應等於 `handshake_hash`。

## 重新產生與檢查

向量檔由 `host-service/service/tests/relay_vectors.rs` 產生並逐欄比對:

```sh
cd host-service
# 檢查(CI 與平常):檔案與實作不一致就失敗
cargo test -p purrdr-host-service --test main relay_vectors::
# 重新產生(規格或實作有意改動後)
PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_vectors::
```

app 端的參考實作是 `host-service/service/tests/support/relay_app.rs`(照規格獨立寫,不共用主機的程式碼)。
