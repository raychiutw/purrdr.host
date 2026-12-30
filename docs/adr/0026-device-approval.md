# ADR-0026:新裝置待核准——已核准的裝置核准，舊 app 維持原流程

日期:2026-12-05
狀態:已決定(raychiutw/purrdr.host#205,父票 raychiutw/purrdr.ios#890;app 端見 raychiutw/purrdr.ios#904)。

> **2026-12-23 補充(ADR-0043)**:新裝置帶承諾時(純中繼與 HTTPS 都有),驗證碼由主機與新裝置各自算出、綁定這次連線,不由主機告知;揭露之前不列入待核准。沒帶承諾的舊版裝置仍照本篇。

## 背景

配對碼(QR code 或終端機上的短碼)被別人看到時，對方在 5 分鐘內就能換到一把完整權限的裝置權杖，而權杖能操作 herdr、讀檔、開登入 Shell(ADR-0010)。要讓「人在已配對的手機前」成為第二道關卡:新裝置兌換配對碼後，由已經核准的裝置確認，才真正能用。

## 決策

- **待核准**(**第一台直接核准的部分已由 ADR-0043 取代**:現在一律待核准,第一台由主機終端機核准,沒有人能核准時拒絕):`POST /v1/pair` 帶 `device_approval: true` 且主機上已有已核准(未撤銷)的裝置時，發出的權杖先是待核准;沒有已核准裝置(第一台，或全數撤銷後)直接核准。「有沒有已核准裝置」與新增裝置在同一把裝置檔鎖內判斷，兩支裝置同時第一次配對時不會雙雙直接核准。
- **待核准的權杖只能查自己的狀態**:`GET /v1/pair/status`。WebSocket 等其他入口一律拒絕(`device_pending_approval`／4401);例外是 ADR-0043 加的 `POST /v1/pair/reveal`(揭露)與 `POST /v1/revoke`(作廢自己)。實作上 `DeviceStore::authenticate` 對待核准、被拒絕、作廢的權杖都回拒絕，只有 `approval_status` 查得到狀態(揭露與作廢自己也以它認出權杖)，沒有任何其他程式路徑會把待核准當成已授權。
- **誰能核准**:已核准、非唯讀、未撤銷的裝置，經 `device_approvals.subscribe` 收事件(唯讀裝置訂閱被拒)、以 `device_approval.answer` 核准或拒絕(`x-write`:唯讀裝置被拒並記 write 稽核;處理端再擋一次)。連線中且已訂閱的收 `device_approval.opened`／`closed`;沒有在線訂閱的核准裝置經推播通知(用它 `push.install` 時記下的推播裝置 id 找推播配對)。推播只叫人打開 app，不帶驗證碼。核准裝置收到的 `DeviceApprovalRequest` 與訂閱結果都**不含驗證碼**。
- **驗證碼**:待核准時主機服務以 CSPRNG 產生 6 位數驗證碼，**只顯示在待核准的新裝置畫面上**(`PairApproval.verification_code`)，**不送給核准的裝置**(`device_approval.opened`、`device_approvals.subscribe.result` 都沒有)。核准的人必須看著新裝置，把畫面上的 6 位數**輸入核准裝置**，app 以 `device_approval.answer` 的 `verification_code` 帶回，主機服務以定時比對核對:不符回 `device_approval_code_mismatch`、不核准、仍在等。同一筆累計猜錯 5 次(`MAX_FAILED_APPROVAL_CODE_ATTEMPTS`)就作廢(視同被拒絕:推 `device_approval.closed` outcome `denied`、新裝置查到 denied、記稽核 `code_attempts_exceeded`，之後再答回 `device_approval_closed`)，防暴力猜 6 位數;計次存在裝置檔，主機服務重啟不歸零。拒絕不需要碼。驗證碼只在待核准期間存在，結束(核准、拒絕、作廢)即清掉，不寫進稽核紀錄。
  - 為什麼改成輸入:原本「兩邊顯示同一組、核准時原樣回帶」擋不住誤核准——主機把碼同時給核准裝置又等它原樣送回，使用者按「核准」就等於比對過了，碼沒有擋下冒名裝置。改成使用者輸入後，沒有看著新裝置的人不知道碼，才是真的第二道關卡(未發行的 0.23.0 協定語意修正，不違反只增不改;`protocol/compat/` 凍結檔不動)。
- **10 分鐘作廢**:待核准有 `APPROVAL_LIFETIME`(10 分鐘)。是否過期一律以呼叫端給的時間和裝置檔裡的作廢時間比對(`authenticate_at`、`approval_status`、`answer_approval` 都收 `now`，測試可注入)，不靠背景工作:就算掃描沒跑，過期的權杖也立即失效。另有每 15 秒的掃描與裝置輪詢時順便掃，負責把作廢標進裝置檔、寫稽核、通知核准裝置。結果在另一個行程決定(主機終端機核准或拒絕、`purrdr revoke`)時,也是掃描對照裝置檔才知道要通知;主機服務啟動時把裝置檔裡已經通知過、還在等的請求列進對照範圍,重啟之後照樣通知。
- **拒絕或作廢立即失效**:權杖的 `revoked_at` 設定，之後所有入口回 `device_token_revoked`;用它查狀態仍回 denied／expired(保留 24 小時，之後清掉)，讓 app 知道結果。
- **稽核**:`device_approval` 事件記 pending、approved、denied、expired、auto_approved_first_device、legacy_app_approved(主機上還沒有核准裝置的第一台舊 app)、legacy_app_readonly(舊流程在已有核准裝置的主機上被降成唯讀;這三個自 ADR-0043 起不再產生)、code_mismatch、cancelled(純中繼配對的新裝置在核准前離開,待核准作廢,見 ADR-0030),核准／拒絕帶 `by_device_id`。

## 0.56.x app 的相容

**新配對的部分已由 ADR-0043 取代**:沒帶 `device_approval`(或帶 false)的配對一律拒絕,回 426 `protocol_version_unsupported`,不發權杖、不消耗配對碼,要先更新 app。以下的舊流程與唯讀降級是當時的決定,留作紀錄;已經配對的裝置(包括當時拿到唯讀權杖的)照常使用。

(以下的「0.56.x」泛指不送 `device_approval` 的舊 app。)

0.56.x app 不認得「待核准」狀態:不會輪詢 `/v1/pair/status`、不會顯示驗證碼，拿到不能用的權杖只會看到連線被拒。所以:

- 待核准只給明確帶 `device_approval: true` 的 app。**沒帶(舊 app)或帶 false 走原本的流程**:權杖立刻可用，回應與凍結的 `protocol/compat/0.56` 一致(沒有 `approval`;`read_only` 是凍結 schema 既有的必填欄位，不新增欄位)。
- **舊流程在已有核准裝置的主機上只發唯讀權杖**(`read_only: true`):能連線、能讀，不能寫、不能開 Shell、不能核准別人(寫入類訊息回 `read_only_device`，0.56.x app 本來就認得這個碼，唯讀由主機服務逐訊息強制，與 app 知不知道無關)。主機上還沒有任何核准裝置時(第一台)仍直接核准、權限照配對碼，不受影響(**已由 ADR-0043 取代**:改成拒絕,回 `protocol_version_unsupported`,要更新 app)。「是否已有核准裝置」與新增裝置在同一把檔案鎖內判斷(與待核准流程相同)。配對碼原本就是唯讀的，照舊唯讀。稽核:降成唯讀記 `legacy_app_readonly`，第一台記 `legacy_app_approved`，都不含權杖。
- 協定只增不改:`PairRequest.device_approval`、`PairResponse.approval` 都是選填;新訊息種類(`device_approvals.*`、`device_approval.*`)只有帶 `welcome.features` 的 `device_approval` 才會被新 app 使用;新的錯誤碼與列舉值只出現在新 app 的流程裡，比 0.56.0 舊的 app 送出前由 `legacy_app.rs` 換成舊碼。
- 新 app 對舊版主機服務:舊主機忽略 `device_approval`、回應沒有 `approval`，視為已核准(沒有待核准這件事)。
- 升級前存的裝置檔沒有 `approval` 欄位，一律讀成已核准。

## 取捨與限制

- **舊流程的結果有權限下限**(**已由 ADR-0043 取代**:不再發權杖):當時沒帶 `device_approval` 的配對在已有核准裝置的主機上只發唯讀權杖，由主機強制，不能寫、不能開 Shell、不能核准別人。唯讀能讀 Agent 輸出、畫面、裝置清單等;稽核記 `legacy_app_readonly`。
- **代價**(**已由 ADR-0043 取代**:舊 app 完全不能新配對):0.56.x app 在已有核准裝置的主機上新配對的第二台起的裝置只能讀;要寫入得升級 app(走待核准流程，核准後完整權限)，或在主機上用別的方式提升(例如重新配對成可寫的 SSH 配對、或日後的主機端提升指令，另開票)。升級前已配對的裝置不受影響;第一台舊 app 自 ADR-0043 起不能配對。要完全拒絕舊流程仍可另做主機端開關(`purrdr` 指令，預設關);等 0.56.x 淡出後可改預設開。
- 只有唯讀裝置的主機:待核准沒有人能核准,也不會自動核准。**純中繼配對(ADR-0030)在兌換之前就拒絕**:沒有「能核准的裝置」(已核准、非唯讀、未撤銷)時回 `failed／no_approver_available`,不進入待核准、不消耗配對碼、不計猜錯,稽核記 `pairing_failed`(固定理由 `no_approver_available`)。(2026-12-09 決定,#312;此前只檢查有沒有已核准裝置,唯讀的也算,新裝置會進入待核准後 10 分鐘作廢、使用者不知原因。)HTTP 配對自 ADR-0043 起也一樣:沒有能核准的裝置、也沒有執行中的終端機配對畫面就拒絕,不消耗配對碼。用 `purrdr` 在主機上重新產生、或 SSH 配對(SSH 登入已證明是主機使用者)可解。
- 核准的人看著新裝置的畫面輸入驗證碼。裝置名稱由待核准的裝置自己宣稱，只能當提示。
- **`/v1/pair/status` 的限流看不到真正的來源,所以不分來源,比照 paseo 的 `PasswordAttemptLimiter`。** 主機服務只綁 127.0.0.1,經 Tailscale Serve 或 SSH 橋接進來的連線來源位址全是 loopback,依來源位址的限流(舊的每來源 120 次/分鐘)實際上是所有人共用一個桶,tailnet 上任何一台機器亂填權杖就能讓所有待核准裝置的查詢被擋。改為整個服務一個全域限流器(移植自 paseo `packages/server/src/server/auth/password-attempt-limiter.ts`,參數相同):
  - 只有**查不到的權杖**算失敗;查得到的(待核准、已核准、已撤銷)與讀裝置檔失敗不算失敗,成功一次計數歸零。
  - 前 3 次失敗免費,之後每次失敗下一次嘗試要多等一段延遲,從 500 ms 倍增到上限 5 秒;60 秒沒有失敗歸零,沒有永久鎖定。退避是**延遲**,不是拒絕。
  - 同時最多 2 個在處理、16 個排隊,再多才回 429(`Retry-After: 5`,錯誤碼仍是 `internal_error`,不動協定)。這個上限保護的是負載,不是用來擋人。
  - **取捨(與 paseo 相同):** 延遲不分合法與否,攻擊者亂填權杖造成退避時,合法裝置的查詢也要等到自己的時段(最多 5 秒);攻擊者持續亂填時,待核准的 app 輪詢會變慢,但不會被拒。合法的成功查詢會把計數歸零,所以攻擊者也能靠夾帶一次有效查詢重置自己的退避——權杖 256 位元,猜測不可行,這道限流防的是負載而不是暴力破解。tailnet 內的裝置本來就視為可信,主機無法分辨來源是已知限制。
  未通過驗證的請求不會觸發掃描或寫裝置檔,被拒絕的稽核也有合併上限。
- 推播內容(根層 `event: "device_approval"`，不帶驗證碼、新裝置名稱與主機名稱，raychiutw/purrdr.host#234 取代原本的 `status: device_approval`、`device`)後台(purrdr.server)要認得;不認得的後台會回 400 而不送，核准裝置不在線時就收不到通知(連線中的事件不受影響)。
- 已核准的裝置要重新 `push.install` 才會記下推播裝置 id;升級前就裝好推播的裝置在那之前離線時收不到待核准推播。

## Consequences

- 裝置檔多了 approval 相關欄位(皆選填、舊檔相容);`Device` 多三個欄位。
- 新增 `welcome.features` 的 `device_approval`;app 沒看到就不訂閱、不帶 `device_approval` 配對。
