# ADR-0033:啟用 Agent 由主機記錄啟用裝置,最後一支停用才還原

日期:2026-12-19
狀態:已決定,Claude Code 端到端已實作(purrdr.host#378);Codex、Antigravity 與其他種類的項目已由 #379 接進同一張表(上層 spec 為 raychiutw/purrdr.host#377;app 端見 raychiutw/purrdr.ios#1483,詞彙「啟用 Agent」在 purrdr.ios 的 GLOSSARY)。

## 背景

手機要在主機上用某種 Agent,主機得先裝好好幾項設定(Agent 整合、Claude Code hook、Antigravity 手機核准與用量讀取、Codex 標題設定)。原本每一項各有一組協定訊息,由 app 逐項詢問使用者再安裝或還原。主機上的設定只有一份,但「啟用哪些 Agent」只存在各支手機上:一支手機關掉、撤掉 hook,另一支還在用的手機就失去手機核准;若改成連線時自動補裝,兩支手機會來回互改同一台主機。

## 決策

- **主機記錄「哪些裝置啟用了哪些 Agent」**,app 只送「這支裝置啟用／停用某種 Agent」(`agent_activation.enable`／`disable`,寫入類;`register` 是升級時一次登記;`status` 唯讀)。由主機決定要不要動主機上的設定。
- **第一支裝置啟用時**把該 Agent 需要的設定全部裝好;中間的啟用與停用只改紀錄;**最後一支停用(或被撤銷)才全部還原**。還原沿用各項既有的安裝紀錄,只還原 Purrdr 加的部分,使用者自己裝的不動。
- **只算已配對、已核准、未撤銷的裝置,不看當下有沒有連線**:一支手機放著沒開,它的啟用仍被算進去,不會因為離線就被當作沒人用。
- **撤銷一律經「與裝置清單對帳」**:`device.revoke_self`、`POST /v1/revoke`、`devices.revoke` 撤銷後對帳;主機上的 `purrdr revoke`(另一個程序,收不到通知)在下一次任何 `agent_activation.*` 請求開頭對帳。不在「已配對、已核准、未撤銷」清單裡的裝置視同被撤銷,它若是最後一支就在那時還原。撤銷路徑先回撤銷結果、對帳在背景做,herdr 安裝或還原卡住不會拖慢撤銷回覆;對帳失敗只記主機服務 log(不含使用者資料),下次請求再試。讀不到裝置檔時不對帳(不把暫時的讀取錯誤當成全部被撤銷)。
- **舊版 app 的裝置不算**:舊版 app 不登記,所以它在主機上開的設定(例如 hook)不計數;第一支新版裝置啟用時,已裝好的項目視為完成、不重寫(沿用該項既有的「已裝好就略過」),之後最後一支停用時才會一併還原。
- **單項失敗不影響其他項**,失敗項在回覆裡帶原因碼,啟用紀錄照樣保留;已啟用但某項沒裝好時再送一次啟用就是「再試一次」,只補沒裝好的(設定都好時重複啟用不重裝)。還原失敗的 Agent 記在「待還原」,**任何** `agent_activation.*` 請求(含唯讀的 `status`)開頭都會對帳並重試待還原清單。
- **狀態機是純值**(`agent_activation`):輸入事件(啟用、停用、對帳、還原結果),輸出決策(安裝、還原);持久化在狀態資料夾的 `agent-activations.json`(原子寫入,壞了回 `host_write_failed`、不覆寫)。實際安裝與還原由執行器(`agent_setup::AgentSetupExecutor`)呼叫既有模組,測試換成記錄呼叫的替身。所有操作在同一把鎖底下,兩支裝置交錯操作時只裝一次、只撤一次。
- **舊訊息保留**:`agent_integration.*`、`claude_hooks.*`、`antigravity_hooks.*`、`antigravity_usage.*`、`codex_pane_title.*`、`codex_launcher.*` 不動,給舊版 app;`welcome.features` 的 `agent_activation` 宣告新訊息,沒宣告的舊主機服務 app 不送。

## 取捨

- 不看當下連線:一支被遺棄(沒撤銷)的手機會讓設定一直留著。撤銷或從主機上 `purrdr revoke` 才會讓它不算。這是刻意的,否則放著沒開的手機會在別支手機操作時被當成沒人用。
- `restart_required` 只在這次操作新裝好設定時為 true,不持久化;之後讀 `status` 不保留。
- 狀態讀取失敗(herdr 找不到)時整合那項以 `failed` 與原因碼回報,而不是 `not_installed`,因為不知道裝了沒有。

## 對 ADR-0028 的影響

Codex 標題設定改由「啟用 Codex」一併開啟、不另詢問(#379 實作);原「標題設定要使用者同意」那段由該票更新。

## 單項的 locked／failed 分類(#379)

各項安裝錯誤先轉成同一個型別(`ItemFailure`),分類只在各模組的轉換那一處決定,呼叫端不比對原因碼:

- **locked**:使用者自己的設定擋住——設定檔讀不懂、無法安全修改、唯讀或被停用。Purrdr 不寫、重試也沒用,app 提示使用者自己處理。
- **failed**:找不到、權限或寫入錯誤、內部錯誤,可再試一次(再送一次啟用只補沒裝好的)。

原因碼以項目名稱開頭(例如 `codex_pane_title_config_unsafe`、`antigravity_usage_write_failed`),看得出是哪一項;完整清單在 schema 的 `AgentActivationItem.reason`。前綴由型別與測試強制:`ItemFailure` 建構時帶著是哪一項(`SetupItem::reason_prefix()` 是唯一的前綴表,`claude_hook` 項沿用 `claude_`,與 `claude_hooks.*` 的錯誤碼同一組),原因碼不以該前綴開頭就失敗;每個模組的分類表格測試(共用 `assert_classified`)逐一核對。herdr 整合的失敗也是 `ItemFailure`(全是 `failed`,沒有使用者設定擋住的情況)。

**解除鎖定後再啟用會補裝**:`locked` 不是記起來的狀態,每次都由設定檔現況重新判斷(唯讀、讀不懂、被停用)。使用者解除鎖定後再送一次 `agent_activation.enable`,那一項現況已是 `not_installed`,就被補裝;還鎖著時照舊不寫。所以不需要另外「重試 locked」的路徑(測試 `a_locked_item_is_installed_when_the_user_enables_again_after_unlocking`)。
