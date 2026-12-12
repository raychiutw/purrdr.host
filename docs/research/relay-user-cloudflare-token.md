# 中繼服務改用使用者自己的 Cloudflare(API token)研究

調查日期:2026-12-12。只引用 Cloudflare 官方文件、API 參考與三個 repo 的程式碼／ADR。`purrdr.server` 的檔案以 `origin/master`(`3ec1c6b`)為準(本機 `master` 落後，中繼相關檔案還不在本機 checkout 裡);`purrdr.host` 以 `49b8cd6` 為準。查不到的寫「未查證」。

## 結論摘要

- **做得到，而且主機與 app 的連線路徑幾乎不用改**:中繼網址本來就由後台隨憑證下發(`relayUrl`),主機不存網址;只要後台改成「依會員回傳該會員自己的中繼網址」,主機服務照現有流程就會連到使用者帳號裡的中繼。憑證仍由 Purrdr 後台簽發，使用者的中繼 Worker 只放 Purrdr 的**公鑰**。
- **API 部署可行**:`PUT /accounts/{account_id}/workers/scripts/{script_name}`(multipart)可以一次帶上 Durable Object binding(`durable_object_namespace`)與 migration(`new_sqlite_classes`),再以 `POST …/subdomain` 開 workers.dev。首次建立需要帳號層級的 **Workers Scripts Write**;之後更新可換成只對 `purrdr-relay` 這支 Worker 有 **Editor** 的帳號擁有 token。
- **Token 只在部署／更新時需要，中繼執行期不用 token**:建議 token 不長期保存(或只存在 app 的 Keychain),「快過期提示」以 `GET /user/tokens/verify`(帳號 token 用 `GET /accounts/{id}/tokens/verify`)讀 `expires_on`,由 app 檢查並排本機通知，到期日(非機密)同步給後台以便推播到其他裝置。Token 不能用自己延長(延長或 roll 需要 `API Tokens Write`,等同可以自己發新 token,不應索取)。
- **免費方案對單一使用者夠用**:SQLite-backed DO 可用於 Free;每日 100,000 requests(入站 WebSocket 訊息 20:1 計)、13,000 GB-s、100,000 rows written。目前 room 每分鐘一次的 alarm 回報是主要固定開銷(每天最多 1,440 requests 與 1,440 rows written),自架模式可以拿掉。
- **主要衝突**在後台 ADR-0018／0019(共用帳號、全帳號額度、共用回報密鑰、裝置數靠回報):自架模式要有「不回報用量」的中繼設定、每會員的中繼網址、裝置上限改由 DO 自己判斷，以及簽章公鑰輪替的方案(公鑰被寫進每個使用者的 Worker,換金鑰就要替所有人重新部署)。

## 1. 現況(查證)

### 部署與帳號

- 中繼是獨立 Worker `purrdr-relay`(stage `purrdr-relay-stage`),DO class `Room`,migration `{ tag: "v1", new_sqlite_classes: ["Room"] }`。(`purrdr.server` `relay/wrangler.jsonc:5,15-17,22,29-30`)
- 與後台**共用同一個 Cloudflare 帳號**,Free 方案要用 SQLite-backed DO。(`purrdr.server` `docs/adr/0018-relay-durable-object.md:7`)目前網址 `wss://purrdr-relay.lean-lean.workers.dev`、stage `wss://purrdr-relay-stage.lean-lean.workers.dev`,`lean-lean` 是帳號的 workers.dev 子網域。(`purrdr.server` `wrangler.jsonc:33-34,104`、`docs/backend.md:430`)
- 部署:production 由使用者手動 `wrangler deploy`;stage 由 CI 在後台之後自動部署。中繼的 `BACKEND_URL`、`RELAY_REPORT_SECRET` 由使用者 `wrangler secret put`。(`purrdr.server` `docs/backend.md:431,444`)

### 計費與額度

- 額度是**整個 Cloudflare 帳號共用**的，所以逐會員設上限(預設每日 100,000 則入站訊息),加總不能超過帳號預算。(`purrdr.server` `docs/adr/0019-relay-access-control-and-usage.md:11,22`、`src/relay.ts:6`)
- 用量由 room 每分鐘以 alarm 彙總，帶 `RELAY_REPORT_SECRET` 回報 `POST /v1/relay/usage-report`;後台回 `remaining = 0` 時 room 以 `4429` 關閉。(`purrdr.server` `relay/src/room.ts:8,17,242,275`、`docs/backend.md:46,427`)
- 只開放給營運者以 SQL 開通的會員(`members.relay_mode`)。(`purrdr.server` `migrations/0020_relay_enablement.sql:4-6`、`docs/backend.md:315-328`)

### 連線資格(ticket 與中繼配對金鑰)

- 主機上存「中繼配對金鑰」(64 位 hex)加**後台領憑證網址** `ticket_endpoint`;**中繼服務網址不存在主機上**,由後台隨憑證下發。(`purrdr.host` `host-service/service/src/relay/pairing.rs:61-68`、`GLOSSARY.md:41-43`;app 以 `relay.install` 帶 `key`、`ticket_endpoint`,`protocol/host-service.schema.json:2539-2562`)
- 主機服務 `POST /v1/relay/host-ticket { key }` 領憑證，回應 `{ ticket, expiresAt, relayUrl? }`;`relayUrl` 必須是 `wss://<網域>`,缺席視為「中繼網址未開通」。(`purrdr.host` `host-service/service/src/relay/real.rs:27-60,70`;`purrdr.server` `docs/backend.md:47`)
- app 以會員存取權杖 `POST /v1/members/me/relay-tickets { keyHash, deviceId }` 領憑證。(`purrdr.server` `docs/backend.md:45`、`src/relay-ticket.ts:96-129`)
- 憑證是後台以 `RELAY_TICKET_PRIVATE_KEY` 簽的 2 分鐘 ES256 JWT(`iss=purrdr-backend`、`aud=purrdr-relay`),只放匿名 id、房間 id、角色、裝置代號。(`purrdr.server` `src/relay-ticket.ts:13-16,158-179`)
- 中繼只用 vars 裡的 `RELAY_TICKET_PUBLIC_KEY` 驗簽名，不連 D1;沒設 `BACKEND_URL` 或 `RELAY_REPORT_SECRET` 就回 503。(`purrdr.server` `relay/src/index.ts:31-56,64-66`、`relay/wrangler.jsonc:13`)
- `relayUrl` 目前是**整個環境一個值**(`env.RELAY_URL`),不分會員。(`purrdr.server` `src/relay-ticket.ts:177,183-198`)
- 內容端對端加密(Noise NKpsk0 + ML-KEM),中繼看不到內容、也不驗主機身分。(`purrdr.host` `docs/adr/0027-relay-handshake-hybrid-pq.md`、`GLOSSARY.md:55`;`purrdr.server` ADR-0019 第 16 行)

## 2. 可行模式

| 模式 | 做法 | Token | 更新中繼版本 | 評估 |
|---|---|---|---|---|
| **(a) Purrdr 代部署(主研究)** | 使用者在 app 輸入自己的 API token,Purrdr 以 Cloudflare API 把中繼 Worker + DO 部署到使用者帳號 | 需要，部署／更新時 | Purrdr 可代為更新(token 還有效時) | 體驗最好;token 的保管與到期是主要成本 |
| (b) 使用者自己 `wrangler deploy`,只填網址 | clone `purrdr.server` 的 `relay/`,自行部署後把 `wss://` 網址填進 app | 不經 Purrdr | 使用者自己重新部署 | 沒有 token 風險;需要 CLI 能力，版本容易落後 |
| (c) Deploy to Cloudflare 按鈕 | 公開 repo 的按鈕，Cloudflare 讀 wrangler 設定建立 DO 等資源、把 repo clone 到使用者的 GitHub/GitLab,以 Workers Builds 部署 | 不經 Purrdr | 使用者 repo 的後續同步未查證 | repo 是 PUBLIC(`gh repo view` 查證);但 monorepo 子資料夾必須自給自足，`relay/` 依賴上層 `package.json`/`node_modules`,要先拆出 |

(c) 的來源:[Deploy to Cloudflare buttons](https://developers.cloudflare.com/workers/platform/deploy-buttons/)(「Repositories must be public」、支援 Durable Objects、「Cloudflare clones your source repository into the user's GitHub/GitLab account」)。三種模式**後台都要改成每會員中繼網址**(見第 5 節),差別只在誰把 Worker 放上去。

## 3. 模式 (a) 深入

### 3.1 用 API(不靠 wrangler)部署含 DO 的 Worker

官方建議穩定流程是 multipart 上傳，一次建立版本並部署(「Multipart upload (stable): `PUT /workers/scripts/$worker_name`, which implicitly creates a version and deployment」)。([Infrastructure as Code — REST API](https://developers.cloudflare.com/workers/platform/infrastructure-as-code/))

建議步驟(全部在 `https://api.cloudflare.com/client/v4` 之下):

1. **取得 account id**:讓使用者貼上，或 `GET /accounts`(「List all accounts you have ownership or verified access to」;API 參考沒列此端點所需權限，未查證)。([List Accounts](https://developers.cloudflare.com/api/resources/accounts/methods/list/))
2. **確認 workers.dev 子網域**:`GET /accounts/{account_id}/workers/subdomain` 回 `result.subdomain`;新帳號沒有時 `PUT` 同路徑、body `{"subdomain": "…"}` 建立(需 `Workers Admin` 或 `Workers Scripts Write`)。([Get](https://developers.cloudflare.com/api/resources/workers/subresources/subdomains/methods/get/)、[Update](https://developers.cloudflare.com/api/resources/workers/subresources/subdomains/methods/update/))
3. **上傳 Worker**:`PUT /accounts/{account_id}/workers/scripts/purrdr-relay`,`multipart/form-data`,一個 JSON `metadata` part,加上每個 module 一個檔案 part(ES module 用 `application/javascript+module`)。([Upload Worker Module](https://developers.cloudflare.com/api/resources/workers/subresources/scripts/methods/update/))metadata 例:

   ```json
   {
     "main_module": "index.js",
     "compatibility_date": "2026-10-01",
     "bindings": [
       { "type": "durable_object_namespace", "name": "ROOM", "class_name": "Room" },
       { "type": "plain_text", "name": "RELAY_TICKET_PUBLIC_KEY", "text": "-----BEGIN PUBLIC KEY-----…" }
     ],
     "migrations": { "new_tag": "v1", "new_sqlite_classes": ["Room"] },
     "observability": { "enabled": true }
   }
   ```

   - binding 格式 `{"type":"durable_object_namespace","name":…,"class_name":…}`、`plain_text`、`secret_text` 見 [Multipart upload metadata](https://developers.cloudflare.com/workers/configuration/multipart-upload-metadata/);`migrations` 「only available for immediately deployed uploads, not version uploads」(同頁)。
   - `migrations` 支援 `old_tag`/`new_tag` 與 `new_sqlite_classes`,多步驟用 `steps`(Upload Worker Module 頁)。Free 方案只能用 `new_sqlite_classes`(「Workers Free plan: Only Durable Objects with SQLite storage backend are available」)。([DO migrations](https://developers.cloudflare.com/durable-objects/reference/durable-objects-migrations/))
   - 注意:migrations 文件寫「Durable Object lifecycle changes can only be applied via `wrangler deploy`」,與 API 參考允許 multipart 帶 `migrations` 的寫法並存;我的理解是相對於 `wrangler versions upload`(版本上傳不能帶 migration)而言,multipart 立即部署是 `wrangler deploy` 底層所用的同一條路，但**官方沒有明寫，未實測**。另外 IaC 頁說「Durable Object migrations are applied with deployments」,所以不要用 beta 的 versions + deployments 兩段式第一次建立 DO。
   - bundle:`relay/src` 是 TypeScript 並依賴 `jose`,要先用 esbuild/wrangler 打包成單一 JS。建議由 `purrdr.server` 的 Release 產出固定版本的 bundle(附 SHA-256),app 下載驗證後上傳;不要讓 app 或主機現場建置。
4. **開 workers.dev**:`POST /accounts/{account_id}/workers/scripts/purrdr-relay/subdomain`,body `{"enabled": true, "previews_enabled": false}`(對應現在的 `preview_urls: false`)。接受 `Workers Scripts Write`、`Workers Admin`、`Workers Editor`、`Individual Workers Admin`、`Individual Workers Editor`。([Create subdomain](https://developers.cloudflare.com/api/resources/workers/subresources/scripts/subresources/subdomain/methods/create/))
5. **回報後台**:把 `wss://purrdr-relay.<subdomain>.workers.dev` 交給後台(新 API,見第 5 節);後台可先打一次 `GET`,預期 426 `upgrade_required`(`relay/src/index.ts:61-62`)確認 Worker 活著。

### 3.2 最小權限

| 階段 | 最小權限 | 依據 |
|---|---|---|
| 首次建立 Worker、建 DO、建 workers.dev 子網域 | Account → **Workers Scripts Edit/Write**(限定使用者那一個帳號) | Upload Worker Module 與 subdomain 端點接受的權限清單;[Permissions](https://developers.cloudflare.com/fundamentals/api/reference/permissions/):「Workers Scripts Edit: Grants write access to Cloudflare Workers scripts」 |
| 之後更新同一支 Worker | **帳號擁有 token**,scope「Specified Workers」= `purrdr-relay`,角色 **Editor**(可部署、不能刪除) | [2026-09-15 changelog](https://developers.cloudflare.com/changelog/post/2026-09-15-granular-worker-permissions/):Editor「Update and deploy a Worker without the ability to delete it」;DO「inherit the permissions assigned to the Worker that implements them」 |
| 查 token 自身狀態 | 端點頁沒列權限需求(未查證是否任何 token 都能呼叫) | [Verify (user)](https://developers.cloudflare.com/api/resources/user/subresources/tokens/methods/verify/)、[Verify (account)](https://developers.cloudflare.com/api/resources/accounts/subresources/tokens/methods/verify/) |

- 不要讓使用者用「Edit Cloudflare Workers」範本:它還帶 Workers Routes Write(zone)、KV、R2、Tail、Account Settings Read、User Details/Memberships Read,遠超過需要。([API token templates](https://developers.cloudflare.com/fundamentals/api/reference/template/))
- 每 Worker 權限**不能用於還不存在的 Worker**:「Creating a new Worker requires Workers Admin because per-Worker permissions can only apply to Workers that already exist.」([Workers roles](https://developers.cloudflare.com/workers/authorization/workers/))所以首次建立必然需要帳號層級權限，建議**兩階段**:首次用短效(例如 1 天)的帳號層級 token,部署完再請使用者建一把只限 `purrdr-relay` 的 Editor token(若要保存以便自動更新)。
- Editor 能否套用新的 DO migration(例如日後新增 class)**未查證**;同頁說 `wrangler secret put` 需要該 Worker 的 Editor。
- 帳號擁有 token 支援 Workers(✅),以 `cfat_` 開頭，建立者需 Super Administrator 或 API Token Provisioning;Free 方案能否建立帳號擁有 token **未查證**。([Account API tokens](https://developers.cloudflare.com/fundamentals/api/get-started/account-owned-tokens/))
- 可加 IP 限制(`condition.request_ip`),但 app 在行動網路上 IP 不固定，實務上只有「由主機服務部署」時才用得上。([Create Token](https://developers.cloudflare.com/api/resources/user/subresources/tokens/methods/create/))

### 3.3 誰執行部署、token 放哪裡

| 執行者 | token 存放 | 優點 | 風險／成本 |
|---|---|---|---|
| **App(建議)** | iOS Keychain(或不保存，用完即丟) | token 不離開使用者裝置;Purrdr 後台不成為「握有大量客戶 Cloudflare 帳號權限」的攻擊目標 | app 要實作 multipart 上傳與 bundle 下載驗證;自動更新只能在 app 開啟時進行 |
| 主機服務 | 主機狀態資料夾(比照 `relay-pairing.json` 只有本人可讀) | 常駐，可排程檢查與自動更新;可加 IP 限制 | token 落在桌機檔案系統;主機服務要多一個對外 API 客戶端 |
| 後台 | D1 加密存放(現有 `token-encryption.ts` 的模式) | 統一檢查到期、推播最簡單 | **集中風險最高**:外洩即可改寫所有客戶的 Worker;也與 ADR-0019「不記錄會員資料」的精神相反。不建議 |

安全重點:

- 帳號層級 Workers Scripts Write 可改寫／部署使用者帳號內**所有** Worker,token 外洩的影響超出 Purrdr 本身;所以首次部署 token 要短效、不保存。
- 中繼裡放的是**公鑰**(`RELAY_TICKET_PUBLIC_KEY`),外洩無害;不要把 `RELAY_REPORT_SECRET` 放進使用者的 Worker(那是全體共用的回報密鑰，見第 5 節)。
- 使用者對自己的 Worker 有完全控制權(可改程式、看日誌)。因為內容端對端加密且主機身分在 Noise 層釘選(ADR-0027、ADR-0030),使用者改中繼程式碼頂多讓自己的中繼不能用，無法讀內容;憑證裡只有該使用者自己的匿名 id 與房間 id。

## 4. Token 到期機制與「快過期提示」

### 4.1 Cloudflare 提供的機制

- 建立時可設 `expires_on`(「The expiration time on or after which the JWT MUST NOT be accepted」)與 `not_before`;儀表板選項 No expiration／7 天／30 天／90 天／1 年／Custom。([Create Token](https://developers.cloudflare.com/api/resources/user/subresources/tokens/methods/create/)、[Create API token](https://developers.cloudflare.com/fundamentals/api/get-started/create-token/))
- **查自身狀態**:`GET /user/tokens/verify` 回 `result.{ id, status (active|disabled|expired), expires_on?, not_before? }`;帳號 token 要改用 `GET /accounts/{account_id}/tokens/verify`(「The `/user/tokens/verify` endpoint only verifies user API tokens」)。([Verify user](https://developers.cloudflare.com/api/resources/user/subresources/tokens/methods/verify/)、[Verify account](https://developers.cloudflare.com/api/resources/accounts/subresources/tokens/methods/verify/)、[Account API tokens](https://developers.cloudflare.com/fundamentals/api/get-started/account-owned-tokens/))
- **延長**:`PUT /user/tokens/{token_id}` 可改 `expires_on`,但 body 必填 `name`、`policies`,且需要 **API Tokens Write**。([Update Token](https://developers.cloudflare.com/api/resources/user/subresources/tokens/methods/update/))
- **輪替(roll)**:`PUT /user/tokens/{token_id}/value` 產生新值、舊值立即失效,同樣需要 **API Tokens Write**;roll 是否改變到期日，官方頁沒寫(未查證)。([Roll Token](https://developers.cloudflare.com/api/resources/user/subresources/tokens/subresources/value/methods/update/))
- `API Tokens Write` 是 user 層級「Grants write access to user's API tokens」([Permissions](https://developers.cloudflare.com/fundamentals/api/reference/permissions/)),拿到它就能替使用者建立任意權限的新 token,**不應向使用者索取**。結論：token 無法安全地「自己延長」,一定要使用者回 Cloudflare 儀表板重建或延長。
- Cloudflare 有「Access service token 即將到期」的通知(`expiring_service_token_alert`),但那是 Zero Trust 的 service token,不是 API token;**沒找到 API token 到期的官方通知**(未查證是否存在)。([Service tokens](https://developers.cloudflare.com/cloudflare-one/access-controls/service-credentials/service-tokens/))

### 4.2 關鍵觀察:中繼執行期不需要 token

Token 只用於呼叫 Cloudflare API(部署、更新);已部署的 Worker 與 DO 照常運作，不會因 token 到期而停。官方沒有一句話明寫這點(推論自 token 只是 API 認證、Worker 執行不帶 token),**未實測**。因此 token 到期**不會讓中繼斷線**,只會讓 Purrdr 無法替使用者更新中繼版本。提示的真正目的應是「下次需要更新中繼時還有可用的 token」。

### 4.3 建議設計

- **偏好不保存 token**:首次部署與每次更新都請使用者提供短效 token(例如 1 天)。這時不需要到期提示，改為「中繼版本過舊，請提供 token 更新」的提示(後台比對使用者中繼回報或部署時記下的版本與最低需求版本)。
- **若使用者選擇保存 token 以便自動更新**(存在 app Keychain):
  - **誰檢查**:app。開啟時(前景)呼叫 verify,最多每 24 小時一次;另在儲存 token 時讀一次 `expires_on`。
  - **提前多少天**:30、7、1 天各一次(建議值，非官方);`status` 變成 `disabled`／`expired` 或 verify 回 401/403 立即提示。
  - **怎麼通知**:app 依 `expires_on` 排 iOS 本機通知(不需要伺服器);同時把**非機密**的 `expires_on` 與 token 類型(user／account)送到後台存成會員欄位，讓同一會員的其他裝置在帳號頁看到警示，並可沿用現有推播管線(後台每 5 分鐘的 cron 已存在,`purrdr.server` `wrangler.jsonc` triggers、`src/index.ts:54`)在 T-7、T-1 推一則。
  - `expires_on` 缺席(No expiration)不提示，但 UI 應建議設定到期日。
- **主機服務狀態**:主機不持有 token 時不需要知道到期日;只需在中繼連不上時區分「中繼網址未開通」與「連線失敗」(GLOSSARY 已有此區分,`purrdr.host` `GLOSSARY.md:51`),可再加一種「使用者自架中繼回 1027／額度用完」的狀態(見 5.2)。

## 5. 免費方案是否夠用

| 項目 | Free 方案 | 來源 |
|---|---|---|
| DO 可用性 | 可用，只限 SQLite-backed | [DO pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/) |
| DO requests | 100,000/天;含 HTTP、RPC session、WebSocket 訊息、**alarm 呼叫** | 同上 |
| WebSocket 計費 | 建立連線算 1 request;**入站**訊息 20:1;出站訊息與入站協定 ping 不計 | 同上 |
| Duration | 13,000 GB-s/天;可休眠的閒置物件不計 duration;Hibernation 期間「Billable Duration (GB-s) charges do not accrue」 | 同上、[DO WebSockets](https://developers.cloudflare.com/durable-objects/best-practices/websockets/) |
| SQLite | 5M rows read、100,000 rows written/天、總量 5 GB;每次 `setAlarm()` 算 1 row written | [DO pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/) |
| 超過時 | 「further operations on your Durable Objects may fail with an error」,UTC 00:00 重置 | 同上 |
| Workers requests | 100,000/天、每次 10 ms CPU;超過時回 Error 1027 | [Workers limits](https://developers.cloudflare.com/workers/platform/limits/) |
| DO 其他 | Free 每帳號 100 個 class;WebSocket 收訊上限 32 MiB | [DO limits](https://developers.cloudflare.com/durable-objects/platform/limits/) |

估算(單一使用者、1 台主機、最多 3 支 app):

- 在中繼的角度，主機與 app 送出的訊息**都是 DO 的入站訊息**。扣掉固定開銷後，約 100,000 × 20 ≈ 200 萬則/天，是目前後台給每位會員預設上限(100,000 則,`src/relay.ts:6`)的 20 倍。
- 固定開銷:現行 room 在有連線時每分鐘一次 alarm 回報 → 最多 1,440 requests + 1,440 rows written/天;連線約每小時被回收重連(ADR-0018),4 條連線每天約一百次左右的建立連線。自架模式拿掉回報 alarm 後幾乎只剩連線建立。
- 心跳:ADR-0019 定為協定 ping(不計費);但 room 程式碼用的是 `setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping","pong"))`(`relay/src/room.ts:44`),這是**文字訊息的自動回覆**,定價頁只說它不產生 duration,**是否算入站 request 未查證**。若算，則每條連線每 20 秒一則 ≈ 每天 4,320 則 ≈ 216 requests,仍很小。
- 入口 Worker 每次升級連線要驗 ES256(`jose`),Free 方案每次 10 ms CPU 是否足夠**未實測**(目前 `lean-lean` 帳號的方案未查證)。
- 結論：一般聊天與終端機用量下 Free 夠用;重度連續終端機輸出才可能碰到每天 200 萬則的量級。用完時當天中繼失效到 UTC 0:00,而且沒有 Purrdr 端的額度可預警(因為不再回報)。

## 6. 與現有架構的衝突與需要改的地方

### 6.1 purrdr.server(後台與中繼)

1. **每會員中繼網址**:新增欄位(例如 `members.relay_url`,或掛在 `relay_pairings` 上若要允許每台主機不同),`relayServiceUrl()` 先看會員設定、沒有才用 `env.RELAY_URL`(`src/relay-ticket.ts:177,183-198`)。新增 `PUT/DELETE /v1/members/me/relay-url`,沿用現有 `wss://<網域>` 驗證規則。主機與 app 已依 `relayUrl` 連線，不需改連線邏輯。
2. **額度與開通**:ADR-0019 逐會員上限的理由是「額度是整個帳號共用的」(第 22 行);自架時用的是使用者自己的額度,`requireAllowed()` 的額度檢查(`src/relay-ticket.ts:137-148`)應對自架會員略過。是否仍需營運者開通 `relay_mode`,或改為訂閱者／所有會員可自架，是產品決策(未定)。
3. **用量回報與共用密鑰**:現在中繼沒有 `BACKEND_URL`、`RELAY_REPORT_SECRET` 就 503(`relay/src/index.ts:64-66`)。`RELAY_REPORT_SECRET` 是全體共用的一把(`docs/backend.md:303-313`),**不能放進使用者的 Worker**。中繼要加「自架模式」(例如 var `USAGE_REPORTING=off`):不回報、不排 alarm、不檢查那兩個 secret。
4. **裝置上限**:後台以回報的 `relay_room_devices` 判斷 `relay_device_limit`(`src/relay-ticket.ts:121-127`);自架不回報時這張表永遠是空的，等於只剩 room 自己的上限(`relay/src/room.ts:11,110-111`,已實作)。可以接受，但後台對自架會員應略過那段查詢，避免誤以為有效。
5. **簽章公鑰輪替**:公鑰被寫進每個使用者的 Worker(`plain_text` binding),後台換 `RELAY_TICKET_PRIVATE_KEY` 時(`docs/backend.md:301`)所有自架中繼都要重新部署，等於需要每位使用者再提供 token。建議中繼改為同時接受多把公鑰(JWT header 帶 `kid`),或從後台的公開 JWKS 端點抓公鑰並快取;後者讓中繼多一個對後台的依賴，要權衡。
6. **版本相容**:中繼程式改版(例如訊息格式)時，使用者的中繼可能還是舊版。需要一個版本號(部署時寫入 `plain_text` var,或中繼回應帶版本)與最低版本規則，讓 app 提示更新。
7. **ADR**:ADR-0018 的「與現有後台共用 Cloudflare 帳號」與 ADR-0019 的額度／回報段落要以新 ADR 補充「自架中繼」的例外，不改原 ADR 的歷史內容。

### 6.2 purrdr.host(主機服務)

- 連線路徑不用改:網址由後台下發(`pairing.rs:61`、`real.rs:55-59`)。
- 可選：新增錯誤狀態。自架中繼超過 Workers 額度會回 1027(Workers limits 頁),超過 DO 額度則操作失敗;目前 `parse_reply` 只處理後台的錯誤碼(`real.rs:62-67`),連中繼失敗一律當網路問題退避重試。要給使用者「你的 Cloudflare 免費額度用完」的提示，需辨識這些回應(實際回應格式未實測)。
- 若決定由主機服務執行部署或保存 token,才需要新增 token 存放與 Cloudflare API 客戶端;建議不要(見 3.3)。
- GLOSSARY 的「中繼服務」「中繼網址未開通」定義要補上「自架中繼」一詞，並在 `docs/adr/` 新增 ADR(下一號 0032)記錄主機端不保存 Cloudflare token 的決定。
- ADR-0027／0029／0030 不受影響：端對端加密、接回與純中繼配對都不依賴中繼由誰營運;純中繼配對的「同一會員」限制仍由後台發憑證把關(`docs/adr/0030-relay-only-pairing.md:14,20`)。

### 6.3 purrdr.ios(App)

- 新的設定流程：說明要建立哪種 token(首次：帳號層級 Workers Scripts Edit、短效;選用：只限 `purrdr-relay` 的 Editor 帳號 token)、輸入 account id 與 token、下載並驗證中繼 bundle、呼叫 Cloudflare API 部署、把網址送後台。
- Token(若保存)放 Keychain;到期提示與版本過舊提示(4.3)。
- 用量顯示:`relayUsage` 對自架會員沒有意義，要改為顯示「由你的 Cloudflare 帳號計費」。

## 7. 建議

1. 先做**後台每會員中繼網址 + 中繼自架模式(不回報)**:這兩項是 (a)(b)(c) 共用的基礎，主機與 app 的連線不用改，可以先以 (b)(使用者自己 `wrangler deploy`、貼網址)驗證端到端。
2. 再做 (a) 的 app 端代部署：首次部署要求**短效、帳號層級 Workers Scripts Edit** 的 token,不保存;要自動更新的使用者再另建**只限 `purrdr-relay` 的 Editor 帳號 token**,存在 Keychain。Token 絕不送到後台、絕不索取 `API Tokens Write`。
3. 「快過期提示」做在 app:verify 讀 `expires_on`、本機通知 T-30／T-7／T-1;`expires_on`(非機密)同步後台供其他裝置顯示與推播。但產品訊息要說清楚:**token 到期不會讓中繼停**,只會讓 Purrdr 無法替你更新中繼。
4. 在做 (a) 前補兩個實測:multipart 上傳帶 `migrations` 建立 SQLite DO(以 stage 之外的測試帳號)、Free 方案下入口 Worker 驗 ES256 的 CPU 時間。
5. 處理公鑰輪替(`kid` 多把公鑰)與中繼版本號，否則每次換金鑰或改協定都要所有自架使用者重新提供 token。

## 未查證清單

- multipart `PUT …/scripts/{name}` 帶 `migrations` 能否在全新帳號建立 SQLite DO(文件說法有出入,未實測)。
- 每 Worker Editor 角色能否套用新的 DO migration;Free 方案能否建立帳號擁有 token。
- `GET /accounts` 與 `…/tokens/verify` 需要的權限(API 參考未列)。
- Roll token 是否改變 `expires_on`;是否有 API token 到期的官方通知。
- 已部署的 Worker 在 token 到期後照常運作(推論，官方未明寫)。
- `setWebSocketAutoResponse` 的文字 ping 是否計入 DO requests;入口 Worker 驗 ES256 在 10 ms CPU 內;WebSocket 升級後的訊息是否另計 Workers requests。
- 超過 Free 額度時中繼端實際回應的格式(1027 頁面或 DO 例外)。
- Deploy to Cloudflare 按鈕建立的 repo 之後如何同步上游更新。

## 實測(2026-12-12)

用現有帳號的 wrangler OAuth 憑證**只呼叫 Cloudflare API**(不經過 `wrangler deploy`),測試 Worker 用完即刪:

| 步驟 | Node(`fetch`) | Swift(`URLSession`,WSL Swift 6.4.2) |
| --- | --- | --- |
| `PUT /workers/scripts/{name}` 帶 DO binding 與 `new_sqlite_classes` migration | 200,`migration_tag = v1` | 同左 |
| `POST …/subdomain` 開 workers.dev | 200,約 6 秒可連 | 200 |
| WebSocket 連進 DO 並執行 SQL | 回 `v1:hello:sql=1` | 同左(`URLSessionWebSocketTask`) |
| 不帶 migration 再 `PUT` 新版 | 200;HTTP 數秒內換新，DO 在 15 秒內換新(每 10 秒連一次) | 200;**每 5 秒連一次時 DO 30 秒內仍是舊版** |
| `DELETE …?force=true` | 200,之後 404 | 200,15 秒後 404(1042) |

- 3.1 節「DO 生命週期變更只能透過 `wrangler deploy`」的疑慮：在全新 SQLite DO 的建立與更新上不成立。
- 更新後持續有連線的 DO 可能繼續跑舊版，推測要等它閒置被回收才載入新版(未查證官方說明)。中繼的 DO 一直掛著主機的 WebSocket,所以新舊版要能短暫並存，需要時由 App 或主機重連。
- 仍未測：只有最小權限的 API token(含 `tokens/verify` 讀 `expires_on`)、還沒有 workers.dev 子網域的全新帳號、只限單一 Worker 的 token 能否更新、iOS 上實際執行。
