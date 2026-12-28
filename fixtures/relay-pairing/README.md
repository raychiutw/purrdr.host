# 純中繼配對測試向量

`vectors.json` 是純中繼配對(raychiutw/purrdr.host#255、ADR-0030;上層 spec raychiutw/purrdr.ios#1043)的測試向量:配對 QR／連結的格式、兩種新加密訊息(種類 11 配對請求、種類 12 配對狀態)的明文位元組、配對碼猜測的限流時序。iOS 端用同一份檔案對拍。

## QR／連結格式

```
purrdr://pair?address=<HTTPS 位址,百分比編碼>&code=<配對碼>[&relay_key_hash=<hex>&host_fingerprint=<hex>&relay_url=<中繼服務網址,百分比編碼>&pairing_app_key=<hex>]
```

範例(主機已啟用中繼):

```
purrdr://pair?address=https%3A%2F%2Fstudio.example-tailnet.ts.net&code=K7QM-2XPA&relay_key_hash=630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd&host_fingerprint=300c9c9603b92a4b39ed3958bf9240114804db4fd373012c0ca47432d63425ae
```

### 精簡格式(QR 較小,主機 0.26.0-beta.83 起送這個)

帶中繼欄位時連結約 400 位元組,QR 是 44 列 × 89 欄,比常見的終端機視窗還高。精簡格式約 260 位元組(33 列 × 65 欄,糾錯等級 L):

```
purrdr://pair?address=<HTTPS 位址,: 與 / 不編碼>&code=<配對碼>&rk=<base64url>&hf=<base64url>&ru=<中繼服務主機名稱[:埠]>&ak=<base64url>
```

- `rk`、`hf`、`ak` 分別是 `relay_key_hash`、`host_fingerprint`、`pairing_app_key` 的 32 bytes 原始位元組以 base64url(無填充,43 字元)編碼;43 字元的最後一個字元低 2 位必須是 0(不是唯一的編碼就不合規)。
- `ru` 是 `relay_url` 省略 `https://`(中繼服務一律 https)。
- 四個欄位一起出現或一起省略;`address` 與 `code` 的名稱與位置不變,舊 app 照樣只取這兩個。
- app **兩種格式都收**(`links.relay_enabled` 是舊格式、`links.relay_enabled_compact` 是精簡格式);主機只送精簡格式。中繼網址不是 https 或欄位值不合規時主機退回舊格式。

- `relay_key_hash`(選填):中繼配對金鑰(64 位小寫 hex,解碼成 32 bytes)的 SHA-256,小寫 hex,64 字元。與 `relay.status` 回的 `key_hash` 同一個值,也是後台 `relay_pairings.key_hash`;app 用它向後台領中繼憑證、找到主機的房間。
- `host_fingerprint`(選填):主機 Noise 靜態公鑰(32 bytes 原始位元組,不是 hex 字串)的 SHA-256,小寫 hex,64 字元。app 在握手前釘住它。**QR 沒有公鑰,公鑰取自協商第 2 步**(主機的明文回覆 `{"v":1,"suite":…,"kem_ciphertext":…,"host_public_key":"<64 位小寫 hex>"}`,見 `fixtures/relay-handshake/`):app 先驗 SHA-256(`host_public_key` 解成 32 bytes) 等於這個指紋,**在送出 Noise 第一則之前**;不符就中止、不送任何 Noise 訊息,也不可改用別處拿到的公鑰(ADR-0030、ADR-0027)。
- `relay_url`(選填,ADR-0032):中繼服務網址(`https://<網域>[:<埠>]`),百分比編碼;app 以它連 `/v1/app`。`relay_key_hash` 同時是房間 id。
- `pairing_app_key`(選填,ADR-0032):配對用 app 金鑰,64 位小寫 hex(32 bytes)。app 以它進房間,連線只能送配對請求(種類 11)、收配對狀態(種類 12);跟配對碼一起 5 分鐘作廢。
- 四個欄位**一起出現或一起省略**;`relay_key_hash`、`host_fingerprint`、`pairing_app_key` 是 hex 不需要百分比編碼;接在既有的 `address`、`code` 之後。只靠中繼連線(沒有 HTTPS 位址)的主機,`address` 的值是空字串。
- 主機沒有啟用中繼(沒有中繼配對金鑰)時,連結與 QR 與加這幾個欄位之前**逐字相同**(`links.relay_disabled`)。主機若啟用了中繼但讀不出身分金鑰,也退回這個形式。
- 舊 app 只取 `address` 與 `code`,忽略其他欄位,照常以 HTTPS／SSH 配對。新 app 沒看到這幾個欄位時不能走純中繼配對(手動輸入的短碼同理)。
- 主機給電腦的連結另有 `aa`(其他 HTTPS 位址),格式見 ADR-0044;手機的連結不帶,app 忽略它。
### TLS 指紋 `tf`(對外 TLS 監聽,ADR-0036)

- `tf`(選填):主機 TLS 公鑰(憑證裡的 SubjectPublicKeyInfo DER)的 SHA-256,32 bytes 以 base64url(無填充,43 字元)編碼。主機以 `purrdr https set` 開對外 TLS 監聽(自簽憑證)且連結的 `address` 就是該監聽的位址時才帶。
- app 看到 `tf`:連這組位址的 TLS 一律以 SPKI 比對取代系統信任評估,不符就擋下並提示重新配對;沒有 `tf` 照舊用系統 CA。
- 接在所有欄位**最後**(`&tf=<base64url>`),與中繼欄位各自獨立:可單獨出現(`links.tls`)、也可接在精簡格式後(`links.tls_relay_compact`)。值不是 43 字元的 base64url 時主機不帶。
- `inputs.tls_spki_sha256` 是範例的 SHA-256(hex),`tf` 是它的 base64url。

- `inputs` 是範例輸入(金鑰、Noise 公鑰、位址、配對碼),`links` 是算出的連結。

## 加密訊息(種類 11、12)

明文是 `[種類 1 byte][UTF-8 JSON]`,**Noise 加密之前**的位元組(加密與計數器見 `fixtures/relay-handshake/`,傳輸模式種類 0 到 5 見該 README,6 到 10 見 `fixtures/relay-resume/`)。JSON 比照 ADR-0029 種類 6／7 的形式:一律帶 `"v":1` 且排第一個欄位;解碼時忽略不認得的額外欄位;`v` 不是 1 回報 `unsupported_version`。主機輸出的欄位順序以向量為準。

### 種類 11:配對請求(app → 主機)

```json
{"v":1,"pairing_code":"K7QM-2XPA","device_name":"Ray 的 iPhone","device_approval":true}
```

- `pairing_code`:配對碼,大小寫與連字號不拘(同 `POST /v1/pair`)。
- `device_name`:顯示在主機裝置列表的名稱。
- `device_approval`:必填的布林(缺欄位或型別不對解碼失敗,回 `invalid_message`);true 表示 app 認得待核准流程。**目前主機不依它分支**:不論 true 或 false,中繼路徑一律走待核准、永遠不自動核准(ADR-0030);欄位留著是為了格式契約與日後擴充,app 照實送 true 即可。
- 這條連線上,配對請求取代種類 5 的裝置權杖。
- 選填的 `commitment`(ADR-0043):有帶時 `pending` 改帶 `host_nonce`、不帶 `verification_code`,新裝置再送種類 13;見 `fixtures/relay-pairing-code/`。

### 種類 12:配對狀態(主機 → app)

| `status` | 其他欄位 | 意義 |
| --- | --- | --- |
| `pending` | `verification_code`(6 位數,只顯示在新裝置)、`expires_at`(RFC 3339 UTC,到秒)、`approval_id`(raychiutw/purrdr.host#369 起,主機送出時一律帶;解碼時視為選填,舊主機沒有) | 待核准,等已核准的裝置輸入驗證碼。`approval_id` 與核准裝置收到的 `device_approval.opened` 的 `approval.approval_id`、HTTPS `PairApproval.approval_id` 相同,app 用它認出其他連線方式上收到的那筆核准請求是自己發起的(向量 `pending_with_approval_id`;`pending` 是舊主機不帶的形式) |
| `approved` | `device_token`(主機送出時一律帶;解碼時視為選填,沒有就是只知道核准)、`app_key`(選填,ADR-0032:這台裝置的長期 app 金鑰,64 位小寫 hex,主機先把它加進房間清單再送出;app 之後以它連 `/v1/app`) | 已核准,**新裝置權杖隨這則事件交給 app**(權杖明文只在發出時出現一次,app 沒有別的管道拿到);app 以它用種類 5 重新連線。主機送完最後一則狀態後送 close 結束這條連線 |
| `denied` | 無 | 被拒絕 |
| `expired` | 無 | 待核准逾時作廢 |
| `failed` | `reason`;`reason` 為 `rate_limited` 時另帶 `retry_after_ms` | 配對沒有進行 |

`failed` 的 `reason`:

- `invalid_pairing_code`:配對碼不對、過期或已用過。
- `rate_limited`:猜測太頻繁,帶 `retry_after_ms`(還要等幾毫秒)。
- `no_approved_device`:主機上沒有已核准的裝置,純中繼配對被拒,先在主機終端機執行 `purrdr pair --wait`,由那裡核准第一台(ADR-0032、ADR-0043)。
- `no_approver_available`:主機上有已核准的裝置,但都是唯讀(沒人能核准新裝置),純中繼配對在兌換前被拒,不消耗配對碼、不計猜錯;請在主機上產生非唯讀的配對碼、或改用 SSH 配對。(0.24.0 起;舊 app 不認得時當成配對失敗)
- `unsupported_version`:請求的 `v` 主機不認得。
- `invalid_message`:請求格式錯誤(缺欄位、型別不對、不是 JSON)或在配對狀態下送了別的訊息。
- `pairing_unavailable`:主機端暫時無法處理(例如儲存失敗、房間名額已滿)。

`messages.malformed` 列出解碼會失敗的位元組與結果:`wrong_kind`(種類不符)、`unsupported_version`、`malformed`。

## 限流時序

`rate_limit` 描述配對碼猜測的全域限流(不分來源):前 3 次失敗免費;第 4 次失敗起,最近一次失敗之後要等 500 ms,每多一次失敗倍增,上限 5000 ms;距離最近一次失敗滿 60000 ms 沒有再失敗,失敗次數歸零;不永久鎖定。每個案例的 `steps` 依序是 `fail_at_ms`(在該時間點失敗一次)或 `check_at_ms`(在該時間點還要等多久才能再試,`wait_ms`;0 表示可以)。

## 對拍方式(app 端)

0. 握手(配對流程):app 手上只有 QR 的 `host_fingerprint`;握手向量的第 2 步 `host_reply` 帶 `host_public_key`,其 SHA-256 應等於 `inputs.host_fingerprint`,才可拿來當 Noise 的遠端靜態公鑰;`fingerprint_mismatch` 案例要中止、不產生 Noise 第一則(向量在 `fixtures/relay-handshake/vectors.json`)。
1. QR:用 `inputs` 的金鑰、Noise 公鑰算出 `relay_key_hash`、`host_fingerprint`,應等於 `inputs` 的值;解析 `links.relay_enabled` 應取得四個欄位,解析 `links.relay_disabled` 四個欄位都沒有。
2. 訊息:每個 `plaintext`(小寫 hex)解碼應得 `json` 描述的內容;同樣內容編碼應得同樣的位元組(欄位順序以向量為準)。`malformed` 每個案例的解碼結果要與 `result` 一致。
3. 限流:依 `steps` 跑自己的實作,每個 `check_at_ms` 的結果要等於 `wait_ms`。

## 重新產生與檢查

向量檔由 `host-service/service/tests/relay_pairing_vectors.rs` 產生並逐欄比對。案例的預期值是手寫在測試裡的規格,不是從實作算出來的:

```sh
cd host-service
# 檢查(CI 與平常):檔案與實作不一致就失敗
cargo test -p purrdr-host-service --test main relay_pairing_vectors::
# 重新產生(規格或實作有意改動後)
PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_pairing_vectors::
```

主機端的連結輸出(含「未啟用中繼時逐字不變」與舊 app 相容)由 `host-service/service/tests/relay_pairing_invitation.rs` 驗證。格式與限流的實作在 `host-service/service/src/relay/pairing_wire.rs`(只有格式與純計算,連線處理是後續的票)。
