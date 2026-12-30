# ADR-0046:中繼 client 自己部署中繼服務,中繼服務本體釘住來源放在套件裡

日期:2026-12-30
狀態:已決定(raychiutw/purrdr.host#542,規格 raychiutw/purrdr.desktop#78)。只影響中繼 client;手機 App 維持現狀,主機服務不變。

## 背景

中繼服務部署在使用者自己的 Cloudflare 帳號(ADR-0032)。以前只有手機 App 會部署,桌面版也要能部署、更新、刪除,而且兩邊部署的要是同一個服務。

## 決策

### 中繼服務本體

- 本體在公開的 `raychiutw/purrdr.server` 建出。`scripts/sync-relay-service.sh` 從指定的 commit 建置,把 `index.js`、`manifest.json`(版本與上傳用的 metadata)和 `VERSION`(commit、版本、兩個檔的 SHA-256)放進 `host-service/relay-client/relay-service/`,編譯時包進套件。
- 執行時不下載:使用者部署的就是這一版套件測過的那一份,也不必再信任一個下載點。
- 驗證分兩段。CI 以 `--check` 從 `VERSION` 記的 commit 重新建置,逐位元組比對;測試核對包進去的內容和記下的雜湊值、版本相同。
- 要換版本時在 `purrdr.server` 改版並合併,再執行同步腳本。手機 App 有自己的同步腳本,兩邊的 commit 可以不同;部署時只會往新的版本更新,較舊的一邊不會蓋掉新的。

### 部署

- 步驟、命名與標記照手機 App:Worker 叫 `purrdr-relay`,新的 `workers.dev` 子網域是 `purrdr-` 加 8 個小寫英數,第一次上傳用帶 `migrations` 的 metadata,之後用不帶的。只呼叫 Cloudflare 的 API。
- **先看實際狀態再決定。** 每次都從帳號裡有沒有 `purrdr-relay`、有沒有子網域、執行中的服務說自己是哪一版(`/version`)開始,不靠上次做到哪裡的紀錄,所以中斷後重來不會多建立一個。問不到版本、只有呼叫端記得的版本時,也再公開一次。
- **不知道是哪一版就不蓋掉它。** 問不到版本、呼叫端也不記得時,使用者自己要求的會先重新公開再問一次,還是問不到就回 `VersionUnknown`;自動更新直接回 `VersionUnknown`,什麼都不改。
- 建立子網域被拒後先重讀,有了就用它;還沒有才換一個名稱,最多三次。
- 會改變帳號的請求送出後沒有回應,或 Cloudflare 回 5xx,是結果不明,不自動重送。確定沒送出才說連不上。
- **權限不足時說缺哪一項。** 權杖自己查不出有哪些權限,所以由哪一個請求被拒判斷:列帳號是 `Account Settings: Read`,其他是 `Workers Scripts: Edit`。權杖看不到任何帳號另外回報,多半也是少了前者。403 沒有 Cloudflare 的錯誤碼是防火牆擋的,帳號沒有驗證 email 也不是權限,兩者照原文交出;401 再確認一次權杖,權杖有效才算缺權限。
- **自動更新只更新。** 不是使用者要求的時候,帳號裡沒有中繼服務或沒有子網域就停下,不重新建立:可能是使用者在別的裝置刪掉的。手機 App 會重新建立,這裡刻意不同。
- 權杖只放在送給 `api.cloudflare.com` 的請求;問版本的請求送到中繼服務,不帶權杖。Cloudflare 的錯誤說明照原文交出,裡面如果有權杖就拿掉。

### 用量與額度

用量由主機說(`relay.status`,今天收送的訊息數),額度是 Cloudflare 免費方案的每日上限。不讀 Cloudflare 的分析資料:那要使用者多給權杖一項權限,而且和手機 App 顯示的不同。

## 考慮過但不採用

- **部署時才從 GitHub 下載本體**:少一次同步,但要另外簽章與核對,離線或 GitHub 有問題時不能部署,套件也沒測過那個組合。
- **和手機 App 共用同一份檔案**:兩個 repo 之間沒有共用的地方,改成 submodule 或套件都要改手機 App。
- **先以唯讀請求檢查權限**:有 `Workers Scripts: Read` 沒有 `Edit` 的權杖一樣看不出來,而讀取本來就在改變帳號之前。
