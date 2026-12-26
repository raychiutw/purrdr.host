# HTTPS 配對的驗證碼推導測試向量

`vectors.json` 是 HTTPS 配對(`POST /v1/pair`)的 6 位數驗證碼由雙方各自算出(ADR-0043)的測試向量:位址的標準形式、綁定值、承諾與驗證碼。固定輸入,iOS 端用同一份檔案對拍;檔案裡的 `description` 寫的 ADR-0042 是改號前的編號。純中繼配對見 `fixtures/relay-pairing-code/`,兩邊的標籤不同、不能互換。

## 流程

`nD`、`nH` 是 app 與主機各自的 32 bytes 密碼學安全亂數,每次配對都要重新產生。

| 順序 | 請求 | 內容 |
| --- | --- | --- |
| 1 | `POST /v1/pair` | 多帶 `commitment`,`device_approval` 必須是 `true` |
| 2 | 1 的回應 | `approval.status` 是 `pending`,帶 `host_nonce`,**沒有** `verification_code` |
| 3 | `POST /v1/pair/reveal` | `Authorization: Bearer <剛拿到的裝置權杖>`,本文 `{"device_nonce": nD}`;主機在 30 秒內要收到 |
| 4 | 3 的回應 | `PairApproval`,之後照舊輪詢 `GET /v1/pair/status` |

```
binding    = SHA-256("purrdr-pair-https-v1" ∥ 0x00 ∥ 位址的標準形式 ∥ 0x00 ∥ 釘選)
釘選       = 0x01 ∥ TLS 公鑰(SPKI)的 SHA-256(32 bytes);沒有釘選、走公共 CA 時是 0x00 一個 byte
commitment = SHA-256("purrdr-pair-https-commit-v1" ∥ 0x00 ∥ binding ∥ nD)
mac        = HMAC-SHA256(key = binding, "purrdr-pair-https-code-v1" ∥ 0x00 ∥ nD ∥ nH)
驗證碼     = mac 前 8 bytes 當大端無號整數,mod 1000000,補零到 6 位
```

`commitment`、`host_nonce`、`device_nonce` 在 JSON 裡是 64 位**小寫** hex;長度或字元不對、或值是 `null`,都是格式錯誤,不可當成沒帶。`tls_fingerprint` 是 base64url(無填充),與連結的 `tf` 相同。

### 釘選用哪一種

- 連線釘選了 TLS 公鑰:`0x01` 加指紋。包括連結帶 `tf`,以及手動輸入位址、由使用者確認並釘住主機出示的指紋。
- 連線以系統信任的憑證驗證、沒有釘選:`0x00`。
- `tf`(或 `tls_fingerprint`)先解碼成**剛好 32 bytes** 再用。有這個欄位卻解不出來、長度不對或是空的就停止配對,**不可當成沒有釘選**。

## 位址的標準形式

輸入是 app **真正拿來連線的那個 URL 字串**(國際化網域已經轉成 `xn--`),只取到主機與埠,不含 `/v1/pair` 等路徑。`addresses` 的每個案例直接交給標準形式的函式,**不先經過 URL 解析器**:解析器會改寫或接受這裡不收的寫法。實作若從解析後的 URL 取主機,注意 `url.host()` 這類 API 回的 IPv6 **沒有方括號**,要自己補回再算。

`https://<主機>:<埠>`,全部是小寫 ASCII,**埠一律寫出**(沒寫就是 443)。

1. 開頭必須是 `https://`(大小寫不拘);去掉**一個**結尾的 `/`。剩下的部分若有路徑、查詢、片段、帳號、空白或其他字元,就不能綁定。
2. 埠只收 ASCII 數字,數值 1–65535;前導 0 去掉。空的埠(`host:`)、`+443` 不收。
3. 網域轉小寫;標籤是英數與 `-`、1–63 字、不以 `-` 開頭或結尾,總長不超過 253。底線、空標籤、結尾的 `.` 不收。
4. 國際化網域由 app **先**轉成 `xn--` 形式,標準形式只收 ASCII。
5. IPv4 只收 4 段十進位、沒有前導 0。最後一個標籤是純數字或 `0x` 開頭的十六進位、卻不是這種 IPv4 的(`127.1`、`2130706433`)不收。
6. IPv6 放在 `[]` 裡,寫成 8 組、每組 4 位小寫 hex,**不壓縮**(`::ffff:203.0.113.5` 也展開);不收介面代號(`%en0`)。各系統的壓縮寫法不同,所以不用。

算不出標準形式就停止配對。

## app 必須遵守

- 位址與指紋用**自己實際連線**的那一組(連結的 `address` 與 `tf`,或使用者輸入並確認過的),不可用主機在回應裡說的。
- `/v1/pair`、`/v1/pair/reveal`、`/v1/pair/status` 都**不可跟隨轉址**:轉址後連到的不是算進承諾的位址。
- 只顯示自己算出的驗證碼。主機給的 `verification_code` **一律忽略**:第 2 步的回應、揭露的回應、每一次狀態輪詢都是。帶了 `commitment` 的配對,主機的任何回應都不會帶它;即使收到也不拿來顯示,也不必比對。
- 一次配對只用第一個 `host_nonce`。
- 揭露成功(下表的 200 `pending`)之後才顯示驗證碼。
- 送出承諾之後,配對不論怎麼失敗都就此結束並告訴使用者,**不可自動重新配對**;要由使用者的動作重新開始。

### 第 2 步:`POST /v1/pair` 的回應

帶了 `commitment` 之後,**只有** 200、`approval.status` 是 `pending`、而且 `host_nonce` 格式正確才往下走。

| 回應 | app 要做的事 |
| --- | --- |
| 200 `pending`,`host_nonce` 正確 | 記下 `device_token`(還不能用),立刻送揭露 |
| 200,其他任何內容:`approved`、沒有 `approval`、沒有 `host_nonce` 或格式錯、不認得的狀態 | 停止、丟棄 `device_token`、提示更新主機服務。不顯示 `verification_code` |
| 其他狀態碼 | 結束,照錯誤內容告訴使用者 |
| 逾時、斷線 | 結束。**不可重送 `/v1/pair`**:配對碼可能已經用掉 |

主機收到承諾後不會在這一步回 `approved`。

### 第 4 步:`POST /v1/pair/reveal` 的回應

| 回應 | app 要做的事 |
| --- | --- |
| 200 `pending` | 顯示**自己算的**驗證碼,開始輪詢 `GET /v1/pair/status` |
| 200 `denied`、`expired` | 結束(已作廢或被拒絕) |
| 200 `approved` | 停止並丟棄 `device_token`。app 還沒顯示過驗證碼,不當成配對成功 |
| 200,不認得的內容 | 停止並丟棄 `device_token` |
| 400 | 結束。主機已作廢這筆配對:亂數與承諾不符、格式錯、逾時,或連線的位址不是主機的 |
| 401 | 結束(權杖不認得或已撤銷) |
| 429、500–599、逾時、斷線 | 以**同一個** `device_nonce` 重送揭露(見下) |
| 其他狀態碼(含轉址) | 結束 |

重送的規則:

- 只重送 `/v1/pair/reveal`,`device_nonce` 與權杖都不變;同時只有一個請求在進行。主機已經收過同一個亂數時回同樣的結果;換一個亂數會讓配對作廢。
- 每個請求的逾時是 10 秒。失敗後等 1 秒再送;429 照 `Retry-After` 的秒數等(主機目前給 5 秒),沒有這個標頭就等 5 秒。
- 總期限從收到第 2 步的回應起算 **25 秒**:到了就不再送新的揭露。第 30 秒還沒有結果就結束。主機從兌換配對碼起算 30 秒內沒收到正確的揭露就作廢,app 收到回應的時間比較晚,所以留 5 秒。
- 期限到了一律結束,告訴使用者重新配對,不自動再來一次。

### 顯示驗證碼之後:`GET /v1/pair/status`

只有這時的 `approved` 才代表核准,可以開始用 `device_token`。`pending` 繼續輪詢;`denied`、`expired`、401 結束並丟棄 `device_token`;429 與連線失敗等一下再查,直到 `expires_at`。

`approved` 是連線的那台主機回報的,代表它核准了這台裝置。

### 離開或失敗時:`POST /v1/revoke`

拿到 `device_token` 之後、還沒看到 `approved` 就結束(使用者取消、停止、期限到)時,以它呼叫一次 `POST /v1/revoke`(`Authorization: Bearer <裝置權杖>`,沒有本文),主機才會立刻關閉核准的人看到的請求。不論回什麼都丟棄 `device_token`,不必告訴使用者,也不影響使用者重新配對;同樣不可跟隨轉址。

| 回應 | 意思 |
| --- | --- |
| 204 | 作廢了。剛好在這之前被核准的也會撤銷 |
| 401 `device_token_revoked` | 已經作廢、被拒絕或過期,不必再做 |
| 401 `device_token_invalid` | 主機不認得這把權杖,不必再做 |
| 401 `device_pending_approval` | 較舊的主機服務不支援;那一筆 10 分鐘後自己作廢,不必重試 |
| 500–599、逾時、斷線 | 可以再試一次;還是失敗就算了,那一筆期限到了會作廢 |

## 內容

- `derivations`:輸入(`address`、`tls_fingerprint`、兩個亂數)與結果。`another_fingerprint` 只差指紋一個 byte;`leading_zeros` 的驗證碼開頭是 0。
- `addresses`:每個位址與它的標準形式;`null` 是不能綁定的位址。

## 重新產生與檢查

由 `host-service/service/tests/https_pairing_code_vectors.rs` 產生並比對;預期值手寫在測試裡,另以 Python 的 `hashlib`／`hmac` 算出。

```sh
cd host-service
cargo test -p purrdr-host-service --test main https_pairing_code_vectors::
PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main https_pairing_code_vectors::
```
