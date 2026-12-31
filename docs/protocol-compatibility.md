# 協定相容規則

主機服務與 app 各自發行，使用者的 app 與主機服務版本可能差很多。相容靠兩份契約(詞彙見 `GLOSSARY.md` 的**協定契約**、**功能契約**)。

## 協定契約：只增不改

已發行 app 認得的東西，新版主機服務都不能動：

- 不刪欄位、不刪列舉值、不刪訊息種類與定義。
- 不改欄位型別。
- app 會送的訊息(從 `ClientMessage` 走得到的定義)不新增 required 欄位，因為舊 app 不會送。
- 舊 app 必填的回應欄位仍必填。
- 新欄位一律選填，新能力用新的訊息種類。

每個 app 版本線的協定凍結在 `protocol/compat/<版本>/`(`host-service.schema.json` 與 `examples/`)：

| 目錄 | 對應 app | 基準 |
| --- | --- | --- |
| `protocol/compat/0.55/` | 0.55.x | 主機服務 0.17.0(a6ccc31) |
| `protocol/compat/0.56/` | 0.56.x | 主機服務 0.22.0 發行時(tag `host-service-v0.22.0`,e630681) |

凍結的是「那個 app 建置時對應的協定」，不是之後 master 的:0.23.0 起新增的欄位與訊息(例如 `update_channel`)不在 0.56 裡。之後有新的 app 版本線，照同樣方式從那個版本線對應的主機服務 tag 取 schema 與 `protocol/examples/` 放進新目錄，並新增對應的相容測試。

### legacy app 測試

- `host-service/service/tests/protocol_compatibility.rs`(0.55)與 `protocol_compatibility_0_56.rs`(0.56)：
  - 凍結的 client 範例新主機服務解得開、重新編碼後欄位一個不少。
  - 凍結的 server 範例經新型別重新編碼後，舊 app 讀的欄位都在、舊 app 解得開。
  - 凍結的每個 client 範例實際送進服務，回覆與推送都符合凍結的 schema。
  - schema 稽核:目前的 `protocol/host-service.schema.json` 相對凍結的 schema 沒有上述破壞性改動。**新增 required 欄位(app 會送的訊息)會讓 CI 失敗。**
- 共用的檢查在 `host-service/service/tests/support/frozen_protocol.rs`。
- 0.56 版本前的 app 不認得新的錯誤碼與列舉值，送出前由 `host-service/service/src/legacy_app.rs` 換成舊值;0.55 的測試驗證這一層。

稽核紅燈時的處理:把新欄位改成選填，或改用新的訊息種類;不要為了讓測試過而改凍結目錄。

## 功能契約：能力開關與提示更新

新訊息不能只靠改協定，因為舊主機服務根本不認得:

- 主機服務在 `welcome.features` 回報支援的功能名稱，每個新功能要有一個名稱，說明寫在 schema 的 `Welcome.features` 與對應訊息的 description。
- app 只在名稱出現時才使用對應的新訊息;沒出現就隱藏或停用功能，並提示使用者**更新主機服務**。
- 功能名稱一旦發行就不能消失(0.56 的測試 `welcome_keeps_every_feature_the_frozen_app_checks_by_name` 檢查 0.22.0 列出的名稱)。
- 舊版主機服務沒有 `features`，等於沒有任何功能。

## 改變既有行為的新功能:用請求旗標，不用預設值

有些新功能改的不是「多一種訊息」，而是**既有請求的結果**(例如新裝置待核准,ADR-0026:配對後的權杖先不能用)。舊 app 不認得新的結果，預設改變會讓它直接壞掉。規則:

- 由 app 在**既有請求**上帶選填旗標(`PairRequest.device_approval`)表明它認得新流程;沒帶(舊 app)原則上走原本的流程、回應與凍結的協定一致。舊流程不適用新規則時，先限制它的結果(權限由伺服器強制)，等新 app 普及後改成拒絕，用舊 app 認得的錯誤碼請使用者更新，不靠舊 app 配合。新裝置待核准走過這兩步:ADR-0026 只發唯讀權杖，ADR-0043 起一律拒絕(426 `protocol_version_unsupported`);已經配對的不受影響。
- 回應的新資訊放在選填欄位(`PairResponse.approval`);新 app 對舊版主機服務:沒有這個欄位就當作沒有新流程。
- 旗標只在請求之前就知道的情況才用;請求之後才知道的能力仍走 `welcome.features`。
- 要有測試:凍結範例(`protocol/compat/<版本>/examples`)送進新主機服務，行為與回應形狀都與舊版相同;改成拒絕的，驗證舊 app 解得開那個錯誤、已配對的裝置照常(`host-service/service/tests/device_approval_compat.rs`)。
- 代價要寫進 ADR:舊流程的權限下限(唯讀)、稽核，以及何時停止接受。

## 送出識別碼保留多久

app 為 `agent.prompt`、`agent.start` 與 `agent_source.create` 產生的 `idempotency_key`,主機服務記在資料夾的 `accepted-requests.json`(0.19.0 起,`host-service/service/src/accepted_requests.rs`):

- 從收到時起保留 24 小時,主機服務重新啟動後仍有效。全主機最多 1000 筆,超過時先丟最舊的。
- 識別碼屬於一支裝置。重新配對後是新的裝置,主機不認得先前的識別碼。
- 保留期間重送同一個識別碼,不再交給 Agent,回第一次的結果。確定沒送到 herdr 的(`may_have_reached_herdr` 是 false)例外,會重新執行。
- 重新啟動時還沒做完的,主機不知道 Agent 收到沒有,回 `request_interrupted`,不說成已經送達。
- 主機忘記之後再送會當成新的請求,Agent 可能收到第二次,主機分辨不出來。所以要保存識別碼的 app 自己記建立時間並留餘裕:連線套件的 `OutgoingMessage` 在建立 23 小時後,或時鐘差了這麼多時,不送出並回 `Error::MessageExpired`。

縮短保留時間會讓已發行的 app 重複送出,等於破壞協定契約。

## Swift 端 `.unrecognized` 慣例

主機服務新增列舉值時，已發行的 app 若用封閉列舉會解碼失敗。因此 `protocol-codegen` 為每個字串列舉多產生一個 `unrecognized` 案例(Swift 端是 `case unrecognized`，Rust 端是 `Unrecognized`)，不認得的值解成它，整則訊息不因此失敗(spec #116);schema 本身不能用 `unrecognized` 這個值。從有這個案例的 app 起才能容忍新列舉值，更早的 app(0.56.0 前)是封閉列舉，所以 `host-service/service/src/legacy_app.rs` 依 hello 的 `app_version` 把新值換成舊 app 認得的。守門的測試是 `protocol_unknown_values` 與 codegen 的 `unknown_enum_values`。
