# ADR-0042:接縫放在 Agent 對話,一個工具一個 Agent 來源

日期:2026-12-23
狀態:已決定(raychiutw/purrdr.host#446,母票 raychiutw/purrdr.host#438)。更新 ADR-0010 的操作範圍與 ADR-0024 的正本定義。

## 背景

主機服務只認得 herdr:清單、對話定位、事件都直接建立在 herdr 的 Pane 與快照上。使用者也會用 Orca 開 Agent(之後還有 T3 Code),這些工具沒有 herdr 的 Pane 結構,對話也不一定是主機上的一個檔案。

## 決策

- 接縫是**一段 Agent 對話**,不是 Pane、終端機或 Workspace。主機服務內部的 `AgentSource` 是每個工具要實作的 interface:

  | 入口 | 內容 | 現況 |
  | --- | --- | --- |
  | `watch` | 先給目前狀態,之後給變化;恢復後重給完整清單 | #446 |
  | `read` | 讀一頁對話(最新、游標之後、游標之前)與之後的更新 | #446 |
  | `act` | 送 prompt、回答、停止 | #447 |
  | `terminals` | 選用。接上一個終端機:目前畫面、之後的輸出、寫入文字與按鍵 | #452 |
  | `usage` | 選用。對話用的是哪個登入,以及來源看到的用量 | #522 |
  | `controls` | 選用。讀取與切換對話的模型、推理強度與權限模式 | #523 |
  | `creating` | 選用。列出專案、工作區與可選的項目,新增一般聊天、專案對話(都可以帶第一則訊息)、Bot 與 Bot 群組 | #524、#614 |
  | `presence` | 選用。還沒回報狀態時有沒有安裝、版本、能新增什麼與怎麼安裝;只給 `ade.status` | #509、#544 |

- `AgentSessions` 把各來源合成一份清單,app 的請求只經過它。各來源各自觀看,一個來源故障不影響其他來源。
- **來源的規則**(每個 adapter 都要通過 `tests/agent_source_contract.rs`):
  - `watch` 第一則是目前狀態;重新可用後的第一則是完整清單,取代先前的。
  - `watch` 只回報清單與狀態,不送對話內容。
  - 不確定的狀態回 `unknown`,不猜;不認得的狀態也是 `unknown`。
  - `pane_id`(來源識別碼、冒號、key)要符合推播後台的限制:最多 64 字元,只用英數與 `:`、`_`、`.`、`-`。來源自己的識別碼放不下時,用它算出固定的短值當 key。app 不解析 `pane_id`。
  - 同一個 key 換了一段對話時,`conversation` 要換。
  - 讀過的訊息不重複、不漏;游標失效時回 `reset` 的快照(同 ADR-0024)。
  - 對話換掉、移除或來源斷線時,由來源結束開著的更新。
  - 交出的訊息已經過主機的遮蔽與截斷。
- **動作的規則**(`act`,同一份契約測試):
  - `Err` 代表什麼都沒做;可能已經做了就要回 `Ok`,證明不了是 `Unproven`,不可以回 `Confirmed`。
  - 同一個請求鍵回過 `Ok` 就不再做一次,回第一次的結果;`Err` 的可以再試。
  - 動作帶著主機看到的對話與請求版本,與來源現在的不同就回 `Changed`。請求已被別處回答(`AnsweredElsewhere`)與已不存在(`Gone`)要分得出來。
  - 請求從清單消失時,主機先等進行中的回答有結果,再用 `request_end` 問來源它怎麼結束,才通知所有裝置(`answered`、`answered_on_terminal`、`gone`)。來源答不出來、斷線或 5 秒沒回應都當成 `gone`。
  - 送訊息不可以順帶回答正在等的請求。
  - Agent 放在這一輪之外等回答的問題(Orca Bot 的項目提問,#627)用 `ASIDE_REQUEST_PREFIX` 開頭的請求鍵:對話顯示「需要你」並推播,`SourceSession.status` 仍是 Agent 真正的狀態,排隊訊息與切換設定照它走;只是收掉這種提問不再推一次「完成」。
  - 核准與提問放在 `SourceSession.requests`,選項的文字、順序、語意都用工具給的;工具沒說語意就是 `other`。
  - 看不完整、看不懂的請求不放進 `requests`,也不讓使用者在不知情下核准。在等人(`blocked`)卻沒有任何能在這裡回答的請求時,來源收回 `Answer`;app 看到 `blocked` 而沒有 `answer`,就請使用者到那個工具處理。
- **新增的規則**(`creating`,#524):
  - `Err` 代表什麼都沒送出。送出後證明不了結果是 `Unproven`,不自動再試;確定沒建立是 `Refused` 並附原因。
  - 要先建工作區才能啟動 Agent 時,工作區建好而 Agent 確定沒啟動是 `WorkspaceOnly`,不可以當成什麼都沒做。
  - 每次新增一個識別碼,每一步都交給來源;app 重送同一個識別碼時由主機回第一次的結果,不再呼叫來源(來源不一定認得重送的)。
  - 能確定做不成的(名稱不合規則、Agent 沒安裝、選項不在清單上)在建立任何東西之前就拒絕。
  - 允許的資料夾與「關掉略過權限」由核心檢查,來源只收到檢查過的。
- **終端機的規則**(`terminals`,`agent_terminal`):
  - 沒有終端機的來源不必實作,預設是 `None`。能用的 Agent 宣告 `terminal` 能力。
  - 只看(`View`)與可輸入(`Control`)分開要求。唯讀裝置一律是 `View`,來源不可以為它取得輸入權。
  - 來源把畫面寫進 `TerminalScreen`(重畫、輸出、改尺寸、結束),各條連線從同一份畫面取用;跟不上的連線略過中間輸出,補一張完整畫面,不會拖住來源。
  - 手機開著可輸入的終端機時,排成手機的寬度,離開後還原(2026-12-29 使用者決定,取代「不改變來源的終端機尺寸」:電腦尺寸的畫面在手機上看不清,與 herdr 的 Pane 終端機行為不一致;raychiutw/purrdr.host#521)。格數經 `AgentTerminals::attach` 與 `AttachedTerminal::fit` 交給來源,多支手機時最後要求的決定,他離開就退回上一支。還原由來源自己的機制做,主機不記舊尺寸。只還原主機自己造成的尺寸:電腦收回控制或別的裝置選了尺寸後,主機離開時不動它;只有使用者自己打開或按「接管」(`pane.terminal.open` 的 `user_opened`、`takeover`)才從電腦拿回手機尺寸,app 自動重接不搶。不確定現在的尺寸是誰的時,先唯讀看一眼;看不到就不送任何會改尺寸的訊息,寧可暫時留著手機尺寸。只看(`View`)與唯讀裝置不改尺寸。
  - 捲動:程式在 alternate screen 或開了滑鼠回報時,主機依終端機目前的模式送滾輪或按鍵進去;其他情況由 app 自己捲。
  - 主機結束前呼叫 `restore_sizes`,結束中不接新的終端機。欠的還原記在狀態資料夾,只有在來源確認已經還原、終端機結束、或別人選了自己的尺寸時才刪;做不成(斷線、被拒、清單不全、被強制結束)就留著,當下重試一次,下次連上來源時再補。紀錄讀不了或寫不進去寫進主機服務的 log。
  - 已知限制(Orca,#521):`terminal.setDisplayMode` 在實際沒有改成尺寸時也回成功,主機照樣當成還原了;看完現況到送出 `desktop` 之間電腦剛好收回控制的極短空隙分不出來。
  - 寫入同樣遵守 `act` 的規則:`Err` 是沒有寫進去,證明不了是 `Unproven`。串流裡只要有一段沒送到或證明不了就結束串流,後面的輸入不再送。
  - Agent 從清單消失、終端機結束、來源斷線都會結束串流,並分得出是哪一種。
- **主機不代答**:動作只從 app 的 `agent.prompt`、`agent.stop`、`permission.answer`、`question.answer` 、切換設定的 `agent.controls.switch`(#523)與新增對話的 `agent_source.create` 附的第一則訊息(#524)進來;唯一會在之後才送的是使用者自己排進佇列的訊息,只當成訊息送出。唯讀裝置照 schema 的 `x-write` 擋下,稽核記對話識別碼,不記內容。
- **佇列共用**:做完再送、對象換了就暫停,herdr 與其他來源用同一份邏輯(`agent_observer::send_first`),剛變成暫停時都推播 `queue_paused`。其他來源的 `blocked` 直接變成 `done` 也算做完:輪詢的來源可能看不到中間的 `working`;變成 `idle` 則不算。無法證明送達時暫停成 `unconfirmed`,不自動重送。
- **主機共用的部分問每個來源**(#543):herdr 與其他來源回答同一組問題(工作中的資料夾、有沒有 Agent 正在工作、執行中的 session,`AgentSessions`),herdr 專屬的操作留在 herdr 的模組。沒有裝(找不到任何 herdr 檔案,socket 也沒人在聽)或沒有設定的來源等於不存在;讀不到的來源是「不知道」,不影響其他來源。
  - 忙碌檢查(更新主機服務前):任何來源有 Agent 在工作就延後;其他來源讀不到(還在連線、沒有啟動、需要重新連接、版本不支援)也延後,不當成閒置。「沒有啟動」不分連線被拒與逾時:Orca 的終端機與原生聊天由分離的 daemon 持有,關掉 Orca 後 Agent 可能還在跑。自動更新最多連續延後 3 次(`MAXIMUM_DEFERRALS`),之後照常更新。herdr 照舊:連不上或回應看不懂視為閒置。
  - `sessions.list`:各來源正在執行的不列(Orca 原生聊天的 session id 取自狀態訂閱的 `providerSession`);有來源讀不到,或開著的 Claude／Codex 對話說不出自己的 session id 時回 `running_unknown`。
  - `agents.list`:有其他來源,或沒裝 herdr 而 app 帶 `accepts_herdr_state` 時回清單(沒有來源就是空的);更舊的 app 沒有任何來源時照舊回錯誤。herdr 有裝卻連不上、又沒有其他來源時照舊回錯誤。
  - `file.stat`／`file.read` 與 `git.*`:接受來源回報、在這台主機上的對話資料夾(2026-12-29 使用者同意開放 Orca 的)。只限 hello 帶 `accepts_agent_sources` 的 app;已結束的 Agent(終端機沒有 handle)的資料夾不放行,Windows 上不是磁碟機路徑(UNC)的一律不解析。排除清單、symlink 解析、大小上限與唯讀裝置規則不變;來源的資料夾是根目錄、家目錄、其上層或排除位置(解析前後)時不放行。
  - 沒裝 herdr 時:推播照常開關與查詢,由主機服務直接送,`plugin_installed` 是 false(之後才裝好 herdr 也一樣,用協定現有欄位回報);啟用 Agent 的 herdr 整合、Claude hook、Codex 標題、Antigravity 核准是 `not_applicable`,不寫入。之後裝好 herdr,狀態變成 `not_installed`,重新啟用才安裝。
- **只適用 herdr 的訊息**:訊息指名的 Pane 屬於哪一類在 `MessageTraits` 宣告;`pane.terminal.*`、`pane.send_text`、`pane.send_keys`、`slash.list`、`agent.controls`、`agent.controls.switch`、`agent.background`(一律回 `can_stop_one: false`)其他來源也適用;其他來源的識別碼送到 herdr 專用訊息(例如 `pane.read`)回 `agent_action_unsupported`,不會交給 herdr。
- **skill 清單**(#511):`slash.list` 指名其他來源的對話時,Agent 種類、工作資料夾與 Claude 的 session 取自那個來源的清單,掃描規則與 herdr 的 Pane 共用。讀 Claude 的對話紀錄要用 Agent 自己的識別碼;Orca 只給終端機對話的,原生聊天就只有使用者層與專案層。來源不能用、對話已不在、不認得的 Agent 種類、Agent 在別台電腦上跑時回動作錯誤,不回別的清單。
- **herdr 不宣告 `Answer`**:herdr 的核准與提問來自 hook、畫面與 Codex daemon,仍由 `AgentAnswers` 處理(#445)。herdr 的 `act` 只有送訊息與停止,目前只由契約測試使用;與 WebSocket 共用送出、確認與停止的程式。
- **來源不能用時**:對話留在清單上,狀態 `unknown`、沒有任何能力、不給對話參照。沒有設定的來源完全不出現在清單上,只在 `ade.status` 列出(#509、#544)。
- **對話參照是安全邊界**:app 拿到的是主機隨機產生的值,只在發給它的那條連線有效,不含來源自己的識別碼。對話換掉、不在清單上、不再能讀,參照就失效。猜測、過期與別條連線的參照都回 `transcript_not_allowed`。
- **讀取不佔依序通道**:來源可能是另一個程式,會卡住。以參照讀取在自己的 task 進行,有逾時與數量上限。
- **相容**:app 在 hello 帶 `accepts_agent_sources` 才會收到其他來源的 Agent、狀態、事件與 `agent_sources` 功能名稱。沒帶的連線收到的內容與只有 herdr 時逐位元組相同。例外是保護性的行為,對所有 app 生效:`sessions.list` 不列其他來源正在執行的 session(含 `running_unknown`),忙碌檢查包含所有來源。
- herdr 的清單每次仍向 herdr 要新的快照(#434),事件轉送與常駐觀察者照舊走 `HerdrState`,不改經 `watch`。herdr 的 `watch` 目前只由契約測試使用。

## 考慮過但不採用

- **接縫放在 Pane**:Orca 的對話沒有 Pane,得假造 Workspace、Tab 與版面。
- **接縫放在對話紀錄檔**:有些來源只能經它的 API 讀,沒有檔案。
- **`read` 只回一頁,更新併進 `watch`**:每個來源得隨時訂閱所有對話的內容。更新跟著 `read` 回傳,訂閱只在對話開著時存在,drop 就停。
- **把來源自己的識別碼或路徑給 app**:app 可以拿猜到的值要求讀取。
- **用 `agent.read` 讀 Orca 終端機 Agent 的對話**(raychiutw/purrdr.host#439 原本的建議):Orca 1.4.319 對終端機最多給最近 50 則、每段文字截到 1200 字,沒有游標、訊息識別碼、時間、工具內容與推送,做不到完整對話與不漏不重的更新。`nativeChat.*` 不能用時也不退回它,免得把截斷的內容當成完整對話。
- **先放空的 `act`、`terminals`**:沒有呼叫者就無法驗證形狀。
- **為終端機另開一組協定訊息**:既有的終端機訊息已經夠用,只有送文字與按鍵的結果多一個 `outcome`。

## Consequences

- 改這部分程式前要知道的規則(Orca 的連線、送訊息、回答、終端機)在 `docs/agents/agent-sources.md`。
- 新增一個工具是寫一個 adapter 並通過契約測試,不改協定。
- Orca 收下訊息(交給 Agent 前先記錄,或排進佇列)是「已接受」,不是「已確認」;Orca 1.4.319 的回應多半只能證明到這裡。
- Orca 的停止不保證背景工作一起停:有的 Agent 是結束整個 session,有的只停這一輪、留著背景工作(讀 1.4.328 原始碼)。主機不先說會不會,停完比對前後才說一起停了幾個(`Outcome::StoppedWith`),比不出來就只回 `Confirmed`,是不知道(#608)。佇列裡的訊息會暫停;Orca 沒有提供更小的停止。下一則訊息會接續同一段對話,那一輪結束後 Orca 也會送出先前暫停的訊息。
- Orca 的子 Agent 的核准與提問列在父對話裡,一樣能回答,但協定沒有欄位說是哪個子 Agent 問的。
- 回答送出後斷線是 `Unproven`;使用者再回答一次時會先重讀,已生效的回 `AnsweredElsewhere` 並帶上次的答案,不會做第二次。
- Orca 的終端機 Agent 以 `paneKey` 識別,key 是 `terminal:` 加上 `paneKey` 的 SHA-256 前 32 個十六進位字元;chat 的 `orcaSessionId` 太長時同樣換成 `chat:` 開頭的短值。Orca 沒有終端機狀態的推送,主機每 5 秒重讀清單。
- 兩次重讀之間就結束的一輪(`done` 到 `done`)看不出來:沒有「完成」推播,排隊的訊息也要等下一次看得到的結束才送。Orca 1.4.319 的 `agent.list` 只有 `state` 與 `updatedAt`,後者是最後一次狀態回報的時間,同一輪的工具回報、結束後的補報都會改變它,不能當成新的一輪;沒有這一輪的識別碼或起訖時間(`worktree.ps`、`session.tabs.listAll` 有 `stateStartedAt`,主機目前不讀)。
- 終端機 Agent 的核准、提問、送訊息與停止由主機讀畫面、送按鍵,判讀與 herdr 共用(`agent_pane::Pane`、`screen_prompt`、`screen_answer`、`agent_stop`)。只有判讀得出的 Agent 才宣告:`send` 與 `stop` 是 Claude Code,`answer` 是 Claude Code、Codex、Antigravity。拒絕時附理由只有 Claude Code:選了拒絕之後理由要打進輸入框,而主機只讀得懂它的輸入框。
- Agent 忙碌時從手機送訊息到終端機,權限選單若剛好在主機確認輸入框之後、Enter 抵達之前跳出,Enter 可能選中選單的預設選項。主機讀到輸入框正確後立刻送 Enter,中間不等待,但這段時間無法完全消除。
- 主機只在終端機 Agent 是 `blocked` 時以唯讀方式訂閱它的畫面,最多同時 16 個,不再等人就放開。因此請求最慢約 5 秒才出現。
- 畫面只看得出選單不在了,看不出是誰答的:在電腦上先回答的請求是 `Gone`,不是 `AnsweredElsewhere`。其他裝置收到的結束原因也是 `gone`。約一秒內連續幾次都讀不到選單才算不在;清屏重畫更久時會變成一個新的請求。
- 終端機 Agent 的對話以 `nativeChat.readSession`、`nativeChat.subscribe` 讀,這是 Orca 手機 app 用的同一組方法,有翻頁、穩定的訊息識別碼與推送。它要的是 Agent 自己的識別碼,主機從 `session.tabs.listAll` 找 `paneKey` 與清單上目前的 `orcaSessionId` 都相符的唯一一列取得;對不上、有歧義或 Orca 不給讀,就不宣告 `read`。已對真的 Orca 1.4.319 測過 Claude Code 與 Codex。
- 唯讀裝置在看 Orca 終端機時,Orca 會把它當成會回答終端機查詢的檢視者;那個終端機在桌面上沒有顯示時,程式送出的查詢(例如問游標位置)可能沒有人回答。
- app 重連後要重新讀清單取得新的參照。
- 其他來源的 Agent 能做什麼看它的 `capabilities`。「需要你」與「完成」會推播,規則和 herdr 的 Agent 相同,見 `source_attention.rs`。
- 其他來源的推播只送給看得懂的裝置:主機在裝置紀錄記下最近一次 hello 有沒有帶 `accepts_agent_sources`,以 `push.install`、`push.update_muted` 記下的推播裝置 id 對到推播配對。沒有紀錄(升級前留下的裝置)與對不到裝置的配對(例如經 SSH 直接寫的)都當成看不懂,不送;herdr 的推播不看這些。
