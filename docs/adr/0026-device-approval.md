# ADR-0026:新裝置待核准——已核准的裝置核准，舊 app 維持原流程

日期:2026-12-05
狀態:已決定(raychiutw/purrdr.host#205,父票 raychiutw/purrdr.ios#890;app 端見 raychiutw/purrdr.ios#904)。

## 背景

配對碼(QR code 或終端機上的短碼)被別人看到時，對方在 5 分鐘內就能換到一把完整權限的裝置權杖，而權杖能操作 herdr、讀檔、開登入 Shell(ADR-0010)。要讓「人在已配對的手機前」成為第二道關卡:新裝置兌換配對碼後，由已經核准的裝置確認，才真正能用。

## 決策

- **待核准**:`POST /v1/pair` 帶 `device_approval: true` 且主機上已有已核准(未撤銷)的裝置時，發出的權杖先是待核准;沒有已核准裝置(第一台，或全數撤銷後)直接核准。「有沒有已核准裝置」與新增裝置在同一把裝置檔鎖內判斷，兩支裝置同時第一次配對時不會雙雙直接核准。
- **待核准的權杖只能查自己的狀態**:`GET /v1/pair/status`。WebSocket、`POST /v1/revoke` 等其他入口一律拒絕(`device_pending_approval`／4401)。實作上 `DeviceStore::authenticate` 對待核准、被拒絕、作廢的權杖都回拒絕，只有 `approval_status` 查得到狀態，沒有任何其他程式路徑會把待核准當成已授權。
- **誰能核准**:已核准、非唯讀、未撤銷的裝置，經 `device_approvals.subscribe` 收事件(唯讀裝置訂閱被拒)、以 `device_approval.answer` 核准或拒絕(`x-write`:唯讀裝置被拒並記 write 稽核;處理端再擋一次)。連線中且已訂閱的收 `device_approval.opened`／`closed`;沒有在線訂閱的核准裝置經推播通知(用它 `push.install` 時記下的推播裝置 id 找推播配對)。推播只叫人打開 app，不帶驗證碼。
- **驗證碼**:待核准時主機服務以 CSPRNG 產生 6 位數驗證碼。待核准的裝置(`PairApproval.verification_code`)與核准的裝置(`DeviceApprovalRequest.verification_code`)各顯示同一組，使用者比對;**核准時 app 必須把畫面上的碼帶回(`verification_code`)，主機服務以定時比對核對**，不符回 `device_approval_code_mismatch`、不核准、仍在等。選擇「顯示並比對、核准時回帶」而不是「核准的人輸入碼」:使用者不必打字，同時仍擋下「畫面換了一筆、按到另一筆」的誤核准。拒絕不需要碼。驗證碼只在待核准期間存在，結束(核准、拒絕、作廢)即清掉，不寫進稽核紀錄。
- **10 分鐘作廢**:待核准有 `APPROVAL_LIFETIME`(10 分鐘)。是否過期一律以呼叫端給的時間和裝置檔裡的作廢時間比對(`authenticate_at`、`approval_status`、`answer_approval` 都收 `now`，測試可注入)，不靠背景工作:就算掃描沒跑，過期的權杖也立即失效。另有每 15 秒的掃描與裝置輪詢時順便掃，負責把作廢標進裝置檔、寫稽核、通知核准裝置。
- **拒絕或作廢立即失效**:權杖的 `revoked_at` 設定，之後所有入口回 `device_token_revoked`;用它查狀態仍回 denied／expired(保留 24 小時，之後清掉)，讓 app 知道結果。
- **稽核**:`device_approval` 事件記 pending、approved、denied、expired、auto_approved_first_device、legacy_app_approved、code_mismatch，核准／拒絕帶 `by_device_id`。

## 0.56.x app 的相容

0.56.x app 不認得「待核准」狀態:不會輪詢 `/v1/pair/status`、不會顯示驗證碼，拿到不能用的權杖只會看到連線被拒。所以:

- 待核准只給明確帶 `device_approval: true` 的 app。**沒帶(0.56.x 以前)或帶 false 走原本的流程**:權杖立刻可用，回應與凍結的 `protocol/compat/0.56` 一致(沒有 `approval`)。稽核記 `legacy_app_approved`。
- 協定只增不改:`PairRequest.device_approval`、`PairResponse.approval` 都是選填;新訊息種類(`device_approvals.*`、`device_approval.*`)只有帶 `welcome.features` 的 `device_approval` 才會被新 app 使用;新的錯誤碼與列舉值只出現在新 app 的流程裡，比 0.56.0 舊的 app 送出前由 `legacy_app.rs` 換成舊碼。
- 新 app 對舊版主機服務:舊主機忽略 `device_approval`、回應沒有 `approval`，視為已核准(沒有待核准這件事)。
- 升級前存的裝置檔沒有 `approval` 欄位，一律讀成已核准。

## 已知的缺口(風險，不是「已解決」)

- **降級繞過**:攻擊者拿到配對碼後只要不帶 `device_approval`，就走舊流程拿到立即可用的權杖，待核准形同虛設。這是為了不弄壞 0.56.x app 付出的代價(它沒有任何辦法完成待核准)。稽核有 `legacy_app_approved` 可事後查。要補洞需要主機端開關「拒絕不認得待核准流程的 app 配對」(`purrdr` 指令，預設關)，另開票;等 0.56.x 淡出後可改預設開。
- 只有唯讀裝置的主機:待核准沒有人能核准，10 分鐘後作廢(不會自動核准——否則等於沒有關卡)。用 `purrdr` 在主機上重新產生、或 SSH 配對(SSH 登入已證明是主機使用者)可解。
- 比對驗證碼是使用者的行為，主機服務只能核對「app 回帶的碼」;使用者若不比對直接核准，這道關卡擋不住(釣魚式「請幫我核准」)。裝置名稱由待核准的裝置自己宣稱，只能當提示。
- `/v1/pair/status` 沒有速率限制(權杖 256 位元，猜測不可行;但仍是未驗證入口)。
- 推播內容(`status: device_approval`、`device`)後台(purrdr.server)要認得;不認得的後台會回 400 而不送，核准裝置不在線時就收不到通知(連線中的事件不受影響)。
- 已核准的裝置要重新 `push.install` 才會記下推播裝置 id;升級前就裝好推播的裝置在那之前離線時收不到待核准推播。

## Consequences

- 裝置檔多了 approval 相關欄位(皆選填、舊檔相容);`Device` 多三個欄位。
- 新增 `welcome.features` 的 `device_approval`;app 沒看到就不訂閱、不帶 `device_approval` 配對。
