# 驗證碼推導測試向量

`vectors.json` 是純中繼配對的 6 位數驗證碼由雙方各自算出(ADR-0043)的測試向量:承諾、驗證碼的推導,以及三則訊息的明文位元組(Noise 加密之前)。固定輸入,iOS 端用同一份檔案對拍;檔案裡的 `description` 寫的 ADR-0042 是改號前的編號。其他配對訊息見 `fixtures/relay-pairing/`,握手見 `fixtures/relay-handshake/`。

## 流程

`HH` 是這次 Noise 握手**完成後**(第二則訊息之後)的 handshake hash,32 bytes。`nD`、`nH` 是新裝置與主機各自的 32 bytes 密碼學安全亂數,每次配對都要重新產生。

| 順序 | 方向 | 訊息 |
| --- | --- | --- |
| 1 | 新裝置 → 主機 | 種類 11,多帶 `commitment` |
| 2 | 主機 → 新裝置 | 種類 12 `pending`,帶 `host_nonce`,**沒有** `verification_code` |
| 3 | 新裝置 → 主機 | 種類 13,帶 `device_nonce`;只送一次,主機在 30 秒內要收到 |

```
commitment = SHA-256("purrdr-pair-commit-v1" ∥ 0x00 ∥ HH ∥ nD)
mac        = HMAC-SHA256(key = HH, "purrdr-pair-code-v1" ∥ 0x00 ∥ nD ∥ nH)
驗證碼     = mac 前 8 bytes 當大端無號整數,mod 1000000,補零到 6 位
```

三個值在 JSON 裡都是 64 位**小寫** hex;長度或字元不對、或值是 `null`,都是格式錯誤,不可當成沒帶。

## 新裝置必須遵守

- 只顯示自己算出的驗證碼。主機給的 `verification_code` **一律忽略**,不論出現在第 2 步或之後的任何一則狀態。
- 帶了 `commitment` 之後,第 2 步**只接受** `pending` 而且 `host_nonce` 格式正確:
  - `approved`、沒有 `host_nonce` 或格式錯、不認得的狀態:停止、丟棄收到的 `device_token` 與 `app_key`、提示更新主機服務。主機服務太舊就會這樣;**不顯示 `verification_code`**。
  - `denied`、`expired`、`failed`:結束,照原因告訴使用者。
- `approved` 只有在送出揭露、顯示驗證碼之後收到才代表核准,才能用它帶的 `device_token` 與 `app_key`。
- 一次配對只接受一則 `pending`;再收到就停止:`host_nonce` 只能用第一個。
- 送出承諾之後,配對不論怎麼失敗(斷線、逾時、被拒、格式不符)都就此結束並告訴使用者,**不可自動重新配對**;要由使用者的動作重新開始,一次配對只算一次碼。
- 揭露只送一次、不重送:送出後斷線或逾時就結束,回到使用者重新開始。
- 送出揭露之後才顯示驗證碼;收到 `pending` 之前不送揭露。

## 內容

- `derivations`:輸入(`handshake_hash`、`device_nonce`、`host_nonce`)與結果(`commitment`、完整的 `hmac_sha256`、`verification_code`)。`another_handshake` 只差 `handshake_hash` 一個位元;`leading_zeros` 的驗證碼開頭是 0。
- `messages`:三則訊息的 `json` 與 `plaintext`(`[種類 1 byte][JSON]`,小寫 hex);編碼應逐位元組相同。
- `malformed`:解碼會失敗的訊息與結果。

## 重新產生與檢查

由 `host-service/service/tests/relay_pairing_code_vectors.rs` 產生並比對;預期值手寫在測試裡,另以 Python 的 `hashlib`／`hmac` 算出。

```sh
cd host-service
cargo test -p purrdr-host-service --test main relay_pairing_code_vectors::
PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_pairing_code_vectors::
```
