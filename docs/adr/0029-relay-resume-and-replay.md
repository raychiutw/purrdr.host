# ADR-0029:中繼通道的接回與序號補送

日期:2026-12-07
狀態:已決定(raychiutw/purrdr.host#220;後台與中繼服務見 purrdr.server 的 ADR-0018、ADR-0019 與 purrdr.server#72;握手見 ADR-0027)。

## 背景

#72 的實測顯示 Durable Object 的 WebSocket 會被平台回收(`1006`),主機與 app 常在同一毫秒一起斷,1–8 秒內重連得上。重連後中繼服務給的連線 id 是新的,Noise 握手也是新的,斷線期間雙方送出的訊息會漏掉。中繼服務本身不暫存任何訊息(ADR-0019),所以漏訊要由兩端補回。

## 決策

- **序號放在 Noise 通道之內、`connection::serve` 之下**:主機服務協定(`ClientMessage`／`ServerMessage`)與 protocol schema 完全不動。補送、去重、緩衝集中在 `relay/`。
- **協商才啟用**:app 握手後先送裝置權杖(種類 5),再送「接回請求」(種類 6)才啟用。沒送種類 6 的 app(舊版)維持原行為:斷線就結束、重連重新握手。主機在權杖之後最多等 `RESUME_WAIT`(2 秒)看下一個框是不是種類 6,不是(或逾時)就當舊 app。
- **斷線期間主機保留 `serve` 與訂閱**:通道斷了之後 `serve` 不結束,輸出進重送緩衝,app 接回後補送。session 登記表放在監督者(`supervisor`)層,跨越多次連線存活:主機自己的中繼連線被回收時,所有 session 一起進入「等待接回」。配對被移除或換掉時整個登記表清掉。
- **邏輯連線的身分**:app 自己產生隨機 128-bit **session id**,放在種類 6。主機找到同一個 session id,**且裝置權杖相同**才接回;查不到、已過期或權杖不同,一律當成新 session。session id 只在加密通道裡傳。新連線出現而舊連線還沒被通知斷線(半開)時,以新的為準,丟掉舊通道。
- **名額**:3 個 app 的名額只算目前有通道連著的連線。等待接回的 session 不佔名額,但最多同時保留 3 個,等待期限就是緩衝保留時間。名額在中繼服務的 `app up` 通知那一刻就檢查(此時還不知道這條連線是不是接回):已有 3 個連線時,接回請求也一樣在握手之前被拒絕(明文 `relay_device_limit`),等待中的 session 照舊保留到期限;舊連線的 `down` 到了再試就接得回(見下方「半開連線占名額」)。特性測試:`a_resume_is_refused_at_app_up_when_three_connections_are_already_counted_and_works_after_a_down`。
- **線格式**(沿用 ADR-0027 的 `[種類 1 byte][內容]`,再以 Noise 傳輸模式加密):

  | 種類 | 方向 | 內容 |
  | --- | --- | --- |
  | 6 接回請求 | app → 主機 | JSON `{"v":1,"session_id":"<32 位小寫 hex>","last_received_seq":N}`;第一次連線 `last_received_seq` 為 0 |
  | 7 接回回覆 | 主機 → app | JSON `{"v":1,"resumed":true\|false,"last_received_seq":M}`;不認得的 `v` 回 `{"v":1,"error":{"code":"relay_unsupported_version","message":…}}` 後結束 |
  | 8 有序號文字分段 | 雙向 | 8 bytes 大端 `seq`,接文字片段 |
  | 9 有序號文字結尾 | 雙向 | 8 bytes 大端 `seq`,接最後一段文字 |
  | 10 ack | 雙向 | 8 bytes 大端:我連續收到第幾號 |

  主機收到種類 6 並回種類 7 之後,雙方才送種類 8／9／10;兩個方向都不再送種類 0／1(無序號文字)。ping、pong、close 照舊不編號。
- **序號與 ack**:每個方向各自一組序號,從 1 起,只對主機服務協定的文字訊息編號。同一則訊息切成多段時每段帶同一個 `seq`。ack 是累積式的。每收到 16 則,或距離上次送出超過 1 秒,就補送一個純 ack(種類 10),讓對方丟掉已確認的緩衝。收到比預期小的 `seq` 直接丟掉(去重);比預期大視為錯誤,結束這條連線(等重新連線接回)。收到一半的訊息在斷線時丟掉,重送時整則從頭來。
- **接回**:`resumed:true` 時雙方都從對方回報的 `last_received_seq` 之後補送,沿用原序號。`resumed:false` 時是全新的 session,序號從 1 起,不補送任何東西,原本保留的 `serve` 與訂閱結束;app 自行重新同步:聊天用游標(ADR-0024 游標失效時主機重送快照),終端機用 `pane.terminal.replay`(ADR-0025)。這個過程不關連線、不重新握手。
- **重送緩衝**:只放記憶體,不落地,存的是加密之前的明文框(重連後 Noise 是全新的,舊密文不能重送)。每條連線預設 2 MiB 或 256 則(先到者為準)、保留 30 秒;超過就丟最舊的,不關連線、不阻塞主機輸出;被丟掉的部分之後被要求補送就走重新同步。主機服務重啟視為補不回來。可用環境變數 `PURRDR_RELAY_REPLAY_BYTES`(1 KiB–16 MiB)與 `PURRDR_RELAY_REPLAY_SECONDS`(1–300)調整;超出範圍或讀不懂時用預設值並記一筆 log。
- **可觀測性**:不改 protocol schema。service log 只記事件:接回成功並補送 N 則、退回重新同步(附原因碼 `reason=`:`unknown_session` 主機沒有這個 session、`token_mismatch` 同一個 session id 屬於別的裝置權杖、`buffer_gap` 重送緩衝不含 app 缺的部分、`session_ended` 接回的當下 session 剛好結束)、緩衝因上限丟棄舊資料。log 不含訊息內容與 session id。

## 為什麼這樣做

- 序號放在協定訊息裡(每個 `ServerMessage` 加欄位)得改上百種訊息、schema 與 codegen,iOS 也要跟著改;放在傳輸層只多一層包裝。
- 重連不保留 `serve` 的話,訂閱隨之消失,「不漏」補不到斷線期間產生的事件。
- 補不回來時的重新同步不用新發明:聊天游標與終端機重畫本來就有。
- 緩衝不落地,與「中繼模式不記錄任何內容」一致。

## 取捨

- 主機多一種「通道已斷、等待接回」的狀態,要管期限與數量。
- 等待期間 `serve` 的輸出佔記憶體,每條連線最多預設 2 MiB,最多 3 條等待中。
- 主機最多等 `RESUME_WAIT` 才知道舊 app 不會送種類 6,不過舊 app 握手後本來就會馬上送第一則訊息,實際上不會等到逾時。等的期間收到 ping 先回 pong、pong 略過;只有文字或 close 才表示舊 app。
- **半開連線占名額(已知限制,不在 #220 處理)**:3 個名額的檢查在中繼服務的 `app up` 通知那一刻,此時還不知道這條連線是不是接回。舊連線若還沒收到 `down`,同一個 app 的重連會被 `relay_device_limit` 拒絕;等舊的 `down` 到了就能接回(app 稍後重試)。中繼服務對同一個 host 連線依序送通知,實際上 `down` 通常先到。
- **撤銷**:`connection::serve` 訂閱撤銷廣播(`revocations.subscribe()`),被撤銷的裝置的 `serve` 立刻結束,不論通道連著與否;session 隨 `serve` 結束(`from_serve` 回 None)。所以等待接回期間被撤銷的裝置不會再收到補送。
- **處理端跟不上時不丟 session**:交給 `serve` 的收件佇列滿了,該則訊息視為沒收到(序號不前進、不算進 `last_received_seq`),通道改為「已斷、等待接回」,session 與 `serve` 都保留;app 接回後依回報的 `last_received_seq` 重送其餘的,不漏。只有 `serve` 自己已經結束時 session 才跟著結束。

## 測試向量

線格式的位元組範例與行為案例在 `fixtures/relay-resume/`,iOS 端用同一份對拍(見該目錄的 README)。
