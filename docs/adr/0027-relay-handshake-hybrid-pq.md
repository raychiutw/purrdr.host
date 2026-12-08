# ADR-0027:中繼通道的端對端握手——外層 ML-KEM-768 加 stock snow NKpsk0

日期:2026-12-06
狀態:已決定(raychiutw/purrdr.host#219;使用者決定採混合式後量子;中繼服務見 purrdr.server 的 ADR-0018、ADR-0019)。

## 背景

中繼模式下 app 與主機的資料經中繼服務轉送。中繼服務只該看到密文,所以每條 app 連線要在 app 與主機之間做端對端握手。威脅有兩項:(1) 中繼服務(或能讀它流量的人)竄改協商欄位、把雙方降到較弱的組合;(2) 現在錄下密文、日後以量子電腦解開(harvest now, decrypt later)。

## 決策

- **混合式**:每次握手 app 產生臨時 ML-KEM-768(FIPS 203,`ml-kem` crate)金鑰,主機對它封裝得到 32 bytes 的 shared secret,當作 stock snow `Noise_NKpsk0_25519_ChaChaPoly_SHA256` 的 **PSK(位置 0)**;Noise 的靜態金鑰是主機身分金鑰(app 配對時已釘住)。要破這條通道得同時破 X25519 與 ML-KEM-768。
- **不 fork snow、不自寫 Noise、不用 snow 的 `hfs` feature**。
- **協商格式**(明文 JSON,中繼服務看得到):
  1. app → 主機:`{"v":1,"suites":["<suite id>",…],"kem_public_key":"<base64>"}`。
  2. 主機 → app:`{"v":1,"suite":"<選定>","kem_ciphertext":"<base64>","host_public_key":"<64 位小寫 hex>"}`(`host_public_key` 是主機 32 bytes 的 Noise 靜態公鑰,與 QR 的指紋同樣是 hex;新 app 純靠 QR 的指紋配對時沒有公鑰,Noise 第一則又需要它,所以由這裡取得,先驗 SHA-256(公鑰) 等於 QR 指紋再送 Noise 第一則,不符中止,見 ADR-0030;prologue 編碼不變;只增不改,舊 app 忽略此欄位);失敗回 `{"v":1,"error":{"code","message"}}`,suite 不認得時多帶 `supported`。
  3. app → 主機 Noise 第一則(`-> psk, e, es`);主機 → app 第二則(`<- e, ee`);進入傳輸模式。傳輸模式第一個加密訊息是裝置權杖(種類 5)。
- **目前唯一的 suite**:`mlkem768-nkpsk0-x25519-chachapoly-sha256-v1` ↔ Noise 名稱 `Noise_NKpsk0_25519_ChaChaPoly_SHA256`。
- **Prologue 編碼**(兩端必須算出一模一樣的位元組;數字 u32 大端,變長欄位前接 u32 大端長度):

  ```
  "purrdr-relay-prologue-v1\0"
  ∥ version
  ∥ suites 個數 ∥ (長度 ∥ suite)×N     // app 送出的整份列表,順序與重複原樣
  ∥ 長度 ∥ 選定的 suite
  ∥ 長度 ∥ kem 公鑰(1184 bytes)
  ∥ 長度 ∥ kem 密文(1088 bytes)
  ```

  app 端用**自己送出**的 suites 列表(不是中繼服務轉給主機的那份)。測試 `the_prologue_binds_every_field_without_ambiguity` 保證每個欄位都被綁、串接沒有歧義。
- **握手之外的明文錯誤**:連線沒有被服務時(握手層之前或之外),主機回一則明文 `{"v":1,"error":{"code","message"}}`(與握手錯誤同一個格式),每條連線只回一次:`relay_device_limit`(已有 3 個 app,第 4 個被拒)、`relay_overloaded`(這條連線的待處理資料塞滿,主機處理不及而丟掉它)。app 收到任何一種都該**關掉 WebSocket 連線**:中繼服務才會送 `down`、釋放名額,`relay_overloaded` 之後要重連重新握手。
- **降級規則**:支援後量子 suite 的 app 不得接受非後量子的握手。目前只有一個 suite(就是後量子),所以「沒有共同 suite」就是明確錯誤(`relay_unsupported_suite`,附主機支援的列表,讓 app 告訴使用者更新),**不退回**。不認得的版本回 `relay_unsupported_version`。日後加入非後量子 suite 時,app 必須把它排在後量子之後,且只在「使用者明確同意」時才送出;因為 suites 整份被綁進 prologue,中繼服務刪掉後量子 suite 只會讓握手失敗,不會讓主機選到較弱的。
- **第一則明文的檢查**:app 的第一則(明文協商)上限 8192 bytes;`suites` 最多列 16 個(`MAXIMUM_OFFERED_SUITES`),每個 id 最多 96 bytes(`MAXIMUM_SUITE_BYTES`),防止被塞大量資料。超過、不是 `{"v","suites","kem_public_key"}` 的形狀、公鑰長度不對,一律回明文錯誤碼 `relay_invalid_hello`(與其他握手錯誤同一個格式),結束這條連線。錯誤碼全部:`relay_invalid_hello`、`relay_unsupported_version`、`relay_unsupported_suite`、`relay_handshake_failed`(後面的失敗呈現)。
- **失敗的呈現**:ML-KEM 是隱式拒絕——密文或公鑰被改,解封裝不報錯、只得到不同的 secret,失敗出現在 Noise 層。主機一律回同一個通用碼 `relay_handshake_failed`,不洩漏是哪一步失敗。
- **每條 app 連線獨立**:各自的 KEM 金鑰、PSK、Noise 狀態;一條失敗不影響其他條。每條握手有 30 秒期限。握手失敗時主機先把錯誤回覆送完再結束該連線(測試 `an_unknown_version_gets_an_explicit_error_and_no_session` 等會抓到回覆被吃掉的情況)。
- **成本**:+1 個 RTT(明文協商一來一往之後才是 Noise 的兩則),測試 `the_handshake_costs_exactly_two_round_trips_before_the_first_encrypted_message` 固定這個數字。

## 為什麼不用 snow 的 hfs(後量子 Noise)

snow 的 `hfs` 是 Noise HFS 擴充(`NKhfs`、Kyber1024 等):是 snow 的選用功能、演算法是 Kyber 而非定稿的 ML-KEM(FIPS 203),握手模式名稱不在標準 Noise 清單裡,iOS 端沒有對應的現成實作。把 KEM 放在 Noise 外面當 PSK 用的是 stock snow 與標準 `NKpsk0`,iOS 端只要 X25519/ChaChaPoly/SHA-256 的 Noise 加 ML-KEM-768(iOS 端的函式庫選擇由 app 端決定,以測試向量驗證)就能各自實作、以測試向量對拍。

## 為什麼不用 X-Wing

X-Wing 是把 X25519 與 ML-KEM-768 合成單一 KEM 的設計,但它需要整套實作兩端都新增、沒有 Noise 握手(身分驗證、前向保密的雙向確認)可借用,等於要自己設計握手。這裡主機身分已經由 Noise NK 的靜態金鑰釘住,只缺後量子的 PSK 來源,外層 ML-KEM 加 `NKpsk0` 是最小的組合,而且 PSK 只由 ML-KEM 提供也不會削弱 X25519 那一半。

## 取捨

- 多一個 RTT:每條 app 連線建立時多約一次中繼往返;連線建立後無影響。
- app 要做 ML-KEM-768 金鑰產生與解封裝(一次約毫秒級)。
- 明文協商欄位(版本、suites、KEM 公鑰與密文)中繼服務看得到,但全部被綁進 prologue,改動等於讓握手失敗。中繼服務仍能讓連線失敗(拒絕服務),這是中繼模式本來就有的能力。
- `ml-kem` 0.3.4(Apache-2.0 OR MIT),用 `hazmat` feature 的 `encapsulate_deterministic`,32 bytes 的 `m` 由 `getrandom` 產生,為了測試向量能固定亂數。正式版每次握手都是新的 `m`。

## 日後新增 suite 的規則

1. 新增 suite id 與 Noise 協定名稱的對應,不改既有 id 的意義;id 帶 `-vN`,參數不同就是新 id。
2. 主機的 `SUPPORTED_SUITES` 依偏好排序,後量子在前;選擇規則是「主機偏好順序中第一個 app 也列出的」。
3. 任何新 suite 都必須進 prologue 的綁定範圍(整份列表本來就綁,不需改編碼);改 prologue 編碼本身要升 `v` 並同時支援舊版。
4. 非後量子的 suite 只能在 app 使用者明確同意時才提供,且不可讓中繼服務的刪改造成「後量子 suite 被靜默跳過」;要加就要先補對應的測試(降級被擋、列表竄改被擋)與測試向量。
5. 新增或改 suite 要同步更新 `fixtures/relay-handshake/vectors.json`(見該目錄的 README)並通知 iOS 端對拍。

## 驗證

測試在 `host-service/service/tests/relay_handshake.rs` 與 `relay_vectors.rs`,app 端參考實作是 `tests/support/relay_app.rs`(獨立照規格寫)。已做的 mutation:兩端的 prologue 同時漏掉 suites 內容(保留個數)時,列表竄改、prologue 欄位綁定與向量測試轉紅;漏掉 KEM 密文時,prologue 與向量測試轉紅;沒有共同 suite 時不報錯而改選後量子,降級與錯誤回覆測試轉紅。

## 已知的缺口

- 握手失敗的連線在中繼服務通知離開前仍佔 3 個名額之一;purrdr.server 的 `relay/src/room.ts` 在 app 的 WebSocket 關閉或出錯時會對主機送 `app down`,所以 app 在握手失敗後要主動關閉它的 WebSocket。
- 前向保密與後量子的「PSK 只由 ML-KEM 提供」假設 `ml-kem` 實作正確;尚未有獨立稽核。
