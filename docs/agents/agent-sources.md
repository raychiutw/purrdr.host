# Agent 來源與 Orca 的實作規則

設計與取捨見 `docs/adr/0042-agent-sources.md`;這裡是改這部分程式前要知道的規則。

## Agent 來源(`agent_source`、`agent_sessions`,ADR-0042、raychiutw/purrdr.host#446)

- 一個工具一個 `AgentSource` adapter;規則寫在 ADR-0042,新的 adapter 要在 `tests/agent_source_contract.rs` 實作 `Rig` 並通過同一組契約。記憶體來源只在 `tests/support/`。
- 其他來源的 Agent、狀態與事件只給 hello 帶 `accepts_agent_sources` 的連線;沒帶的連線收到的內容不能變。
- app 給的對話參照只經 `ConnectionSessions::conversation` 解析,不要另外拿 app 傳來的值去問來源。
- 等來源回答的工作不放在依序通道(`source_conversations`)。
- 對其他來源做動作只經 `ConnectionSessions`(`act`、`answer_permission`、`answer_question`),它核對清單、版本與能力;`act` 的 `Err` 一定是什麼都沒做。同一個請求鍵只做一次可用 `ActOnce`。
- 其他來源的終端機只經 `ConnectionSessions`(`attach_terminal`、`read_terminal`、`write_terminal`);串流在 `source_terminal`,畫面與寫入在 `agent_terminal`,不混用 herdr 專用的 `TerminalModels`。
- 新訊息帶 Pane 識別碼時,在 `PaneScope::of` 宣告只適用 herdr 還是任何來源。
- 其他來源等著的核准與提問在 `source_requests`;主機不代答,不要加任何自動回答的路徑。

## 連接 Orca(`orca`,raychiutw/purrdr.host#448、spec #438)

- `purrdr orca connect | status | disconnect`;沒有配對就不建立任何連線。監督者(`orca/supervisor.rs`)每 5 秒重讀 `<state-dir>/orca-pairing.json`,並把狀態寫到 `orca-status.json` 給 `status` 看(超過 20 秒沒更新就當作服務沒在執行)。
- 配對連結是長期憑證(不會過期、可重複使用):只從 stdin 收,不進參數、log、稽核與錯誤訊息。只收手機範圍、位址是回送位址的連結;連上後另以 Orca 回報的 `deviceScope` 再查一次。
- 每個 ADE 的狀態、版本、能新增什麼與怎麼安裝只由 `ade.status` 回報(#509、#544),沒有設定的來源不進 `agent_sources`。每個來源(herdr 也是)以 `AgentSource::presence` 回報,`ConnectionSessions::ades` 只補上清單已知的狀態,並在不能用時拿掉能新增的種類。herdr 只有 `not_installed` 與 `not_running` 時是 `by_purrdr`:判斷不出來時 `herdr.setup` 一定失敗。各種情況的完整回應在 `protocol/ade-status-cases.json`,主機與 app 共用。
  - 能新增的種類(`orca/creation.rs`)看 Orca 的能力清單,Bot 與群組另以 `bots.list` 的 `botsEnabled` 看功能有沒有開(讀 1.4.326 原始碼;舊版不帶這個欄位,當成有開)。每次查詢都重問,最多等 5 秒,問不到就是 `unknown`,舊版 Orca 沒有的是 `outdated`。沒接上卻還列著時也是 `unknown`。
  - 還沒設定時,有沒有安裝看 `OrcaInstallation`:只看固定位置的檔案,每次查詢都重新看。Linux 找不到時是 `unknown`,因為 AppImage 放在哪裡都行;macOS 只看兩個「應用程式」資料夾,放在別處會說成沒安裝。
  - 配對指令(`pairing_commands`,#603)由來源的 `presence` 提供,核心只在 `not_paired` 與 `reconnect_required` 送出;不含連結。Orca 的指令名稱在 Linux 是 `orca-ide`,macOS 與 Windows 是 `orca`(讀 1.4.327 原始碼),其他系統不回報。
  - 版本先用連線上 `status.get` 的 `appVersion`,沒有連線才執行 Orca 的指令加 `--version`(1.4.324 在 macOS 試過,不會開啟 Orca;Windows 與 Linux 只讀過原始碼)。Windows 裝在自訂資料夾時,沒連上就沒有版本。
  - Windows 與 Linux 的位置讀自安裝檔設定,還沒在真的主機確認。
- 加密只實作 E2EE v2 直連加 `aes-256-gcm`(1.4.319 與 2026-12-22 的 `main` 都有),格式以 `fixtures/orca-1.4.319/handshake.json` 守門。不退回舊的加密格式,Orca 不認得就是「版本不相容」。
- 不要用 `appVersion` 判斷功能,看協定版本範圍(要涵蓋 3)與能力清單(`OrcaFeatures`)。
- 配對失效與版本不相容每 5 分鐘才重試:Orca 會統計連續被拒的登入。
- 狀態訂閱的 `snapshot` 要**併進**已知的狀態,不是取代;對話不在了另有 `removed`。Orca 替對話命名時會廣播只有名稱、`sessions` 是空的快照,訂閱時也先送一份。重新訂閱才清空。
- 停止註記是識別為 `orca:stop%3A…` 的狀態列,送成 `interruption`,不送英文原文。
- 送訊息與停止(`orca/actions.rs`,#450)的規則:
  - 送訊息一律帶 `delivery: "queue-if-active"`。不帶時 Orca 預設插進正在進行的那一輪。
  - 摘要帶 `awaitsAnswer` 時不送一般訊息:Orca 會把下一則訊息當成那個提問的答案。要回答就走下面的提問回答。
  - 只有 Orca 明確拒絕(`ok:false`,或四種參數與權限錯誤)和確定沒寫上連線的(`CallFailure::NotSent`)才回 `Err`;其餘錯誤、逾時、斷線都回 `Unproven`。`agent_session_operation_unknown` 是 Orca 自己也不確定,不算拒絕;例外是 `details.reason` 為 `rewindUnconfirmed`:Orca 在寫入前就擋下,確定沒有送出,算拒絕。
  - `clientOperationId` 由請求鍵算出,Orca 以它去重;內容指紋的格式以 `tests/orca_actions.rs` 裡用 Orca 原始碼算出的值守門。
- 回答核准與提問(`orca/requests.rs`、`orca/answers.rs`,#451)的規則:
  - 等待中的請求只從 `agentSession.currentRequests` 讀:內容完整,不受手機範圍的 256／512 bytes 摘錄影響,子 Agent 的也在裡面。訂閱與歷史裡的項目可能是縮短的,不拿來給人核准。
  - 看不完整的不放進 `requests`(Claude 的 `detail` 超過 4000 字會被 Orca 截斷、Orca 自己的截斷註記、沒有 `detail`、不認得的 `subject`、預填的答案)。沒有任何可回答的請求時收回 `answer` 能力;app 看到 `blocked` 而沒有 `answer` 就請使用者到 Orca。
  - 回答前重讀一次並核對 itemId 與 revision,不看 fence。成功後再用 `agentSession.item` 讀回:別人已選同一個選項、或 Orca 沒能把答案交給 Agent(`<itemId>#delivery` 那一列),Orca 都回 `ok:true`。
  - Codex 不停下來等答案的提問(`request_user_input_async`)不在 `currentRequests`:它是 assistant 訊息裡的 `tool-call` 區塊,等著回答的項目看狀態摘要的 `awaitsQuestion.itemId`(只有最新的一個)。用 `agentSession.item` 讀完整內容,答案寫成一則訊息(每題 `> 題目`、空行、答案,與 Orca 自己的相同),**不帶 `delivery`**,插進正在進行的一輪:排進佇列的要等這一輪結束,Codex 收不到。
    - 送出前看歷史頁的 `submissions`:提問之後已有使用者的訊息(送達中也算)就是已回答,不再送。摘要的狀態事件會晚到,不能只看它。
    - 對應的 submission(`clientMessageId` 或 `queuedMessageId` 是回覆裡的識別)為 `accepted` 才算 Codex 收到。摘要不再等這個提問不是證明:使用者可能在 Orca 略過,或 Codex 又問了新的一題。
    - 權限模式或 Plan 模式與這一輪不同時,Orca 會改排到下一輪,結果是 `Accepted`。
    - 這種提問沒有 `resolution`,在 Orca 上回答、略過或 Codex 自己結束都分不出來:請求消失一律是 `Gone`。
  - Codex 的核准沒有 `toolName`,只有固定標題(`Run a command?`、`Apply file changes?`)對應成 `Bash`、`apply_patch`,其他標題原樣顯示。
  - 這個 Orca 不收我們的回答時(`invalid_argument` 或沒有這個方法),這條連線不再宣告 `answer`。
  - 指紋用的方法名是 `agentSession.respondTo:approval` 與 `agentSession.respondTo:question`,不是 RPC 名。
- 對話的種類(`chat_kind`,#604;讀 Orca 1.4.326 原始碼):
  - `bots.list` 的每個 Bot 有 `folderWorkspaceId`,它的對話都開在那個資料夾工作區,`agent.list` 的 `worktreeId` 是 `folder:<id>`。Orca 自己也是這樣從對話找 Bot。
  - `bots.groups.list` 的成員 session(含討論串)是 `bot_group`,優先於資料夾。`bot-group-` 開頭但不在任何群組的、終端機對話、其他資料夾工作區(專案的資料夾)都不帶。
  - `bots.list` 在背景問,清單與狀態不等它,回來後有變才推送;同時只有一個在途,重新連線時丟掉舊的。問的時機只有清單重讀之後:資料夾工作區的對話有變,或距上次問成功超過 30 秒。沒有資料夾工作區的對話就不問。
  - Orca 明確拒絕(例如沒有這個方法、不允許)當成問過,照同樣的時機再問;5 秒沒回或斷線不算,下一次清單重讀再問。兩種情況都沿用上次成功的結果。
  - 重新連上 Orca 時先用上次成功的結果,問到新的再換掉;服務剛啟動時清單先不帶分類。
  - 只刪除 Bot、沒有其他變化時,靠清單的定期重讀(Orca 支援終端機畫面時 5 秒,否則 30 秒)發現,最晚約 60 秒。群組成員每次清單重讀都重問,刪除群組在下一次重讀就反映。
- 在 bot 群組發言(`orca/groups.rs`,#499;以下都對真的 Orca 1.4.324 試過,除非另外註明):
  - 群組成員的對話(`bot-group-` 開頭)不能直接送訊息。主機用成員的 session 在 `bots.groups.list` 找出群組與討論串,經 `bots.groups.send` 發言;能力是 `post_to_group`,不是 `send`,舊版 app 不認得就不會提供輸入。
  - 只呼叫 `bots.list`(成員的名字只有這裡有)、`bots.groups.list`、`bots.groups.send`,發言不碰會建立、修改、刪除 bot 或群組的方法(新增在 `orca/creating.rs`)。
  - 沒有指名時,Orca 照群組的回覆設定決定誰回答,可能不是使用者正在看的 bot。主機在開頭加一行 `@名字 `(結尾多一個空格,讀回來時才分得出不是使用者打的),由這個成員回答;使用者自己打了成員的名字或 `@everyone` 就照打的送。指名的判斷(`orca/mentions.rs`)與 Orca 的 `bot-group-mentions.ts` 一致,期望值由 Orca 自己的程式算出,放在 `fixtures/orca-1.4.324/mentions.json`。
  - `messageId` 是由請求鍵算出的 UUID:同樣的識別碼加同樣的文字不會貼兩次,文字不同是 `groupMessageIdReused`。先前已經貼過一則,所以回 `Unproven`。
  - 錯誤碼一律是 `runtime_error`,原因在 `error.data.botFailure.code`。`group` 開頭的都在貼上去之前就擋下(讀原始碼);沒有原因的當成 `Unproven`。
  - `groupChangedBeforeSend` 重讀群組再送一次。發言與開討論串都不改變 `revision`。
  - Orca 存下貼文就是 `Accepted`,不回 `Confirmed`。
  - 成員在等核准或提問時,貼文會排進它的佇列,不會變成答案。`awaitsAnswer` 的提問例外:下一則訊息就是答案,所以群組或討論串裡有任何成員在等這種提問就不送。
  - 開頭(可以在指名之後)的 `/compact` 是指令,它後面的 `@名字` 不算指名;其他 `/` 開頭的文字是一般訊息;都照送。
  - 有其他電腦成員的群組,手機不能發言(只讀過文件與原始碼)。
  - Orca 交給成員的使用者訊息包著一段英文說明與群組紀錄,`own_words` 只留使用者打的那一段,並去掉主機加的那一行指名。格式不符就送全文。
- 終端機 Agent(`orca/terminals.rs`,#452)的規則:
  - 以 `paneKey`(`tabId:leafId`,兩段都可能是 UUID)識別。它超過推播後台的長度上限,對外的 key 是 `terminal:` 加上由 `paneKey` 算出的固定短值;`paneKey` 只留在 adapter 內,接上時從目前的清單對回。handle 會失效,每次接上都用 `terminal.list` 重找,不存起來。
  - 尺寸(#521,讀 1.4.326 原始碼):只有 `Control` 在 `terminal.subscribe` 帶 `viewport`;`intent: "user"`(解除電腦先前收回的控制)只在使用者自己打開或按接管時帶,之後用 `terminal.updateViewport`,平常不帶 `claim`(電腦收回控制後不套用);同一個 Pane 已經在訂閱時使用者又打開或按接管,那條訂閱送一次帶 `claim: true` 的格數(Orca 只在電腦收回控制時理它,不理就照平常再送一次;這一步只用假 Orca 驗過)。`updateViewport` 出錯當成不知道有沒有套用;`terminal.send` 不帶 `viewport`。格數夾在 Orca 收的 20–1024 欄、8–500 列。
  - Orca 的 `mobileAutoRestoreFitMs` 預設 `null`:手機全部離開或斷線後**不會自己還原**,要到電腦上按還原。所以主機放開前送 `terminal.setDisplayMode desktop`(Orca 用自己記的桌面尺寸還原),解除訂閱後再送 `auto`(還在訂閱時送會立刻又排成手機尺寸;停在 `desktop` 則下一支手機排不了)。這一段只在 `Terminals::execute` 做。不改使用者的 Orca 設定。
  - 欠的還原(`orca/fitted.rs`)依 `paneKey` 記在 `--state-dir` 的 `orca-fitted-terminals.json`:要過的格數、還沒在回報看到的格數、是否由我們停在 `desktop`(Orca 明說沒做就收回,沒回覆的當成做了)。現在這個尺寸是誰的只有四種(`Standing`):我們的、只差改回 `auto`、別人的、不知道。手機訂閱串流裡的回報可能是舊的(`Resized` 還沒處理到就離開),所以決定前一律先解除訂閱、另以唯讀訂閱看一眼現況(`Terminals::settle`,沒做成再試一次);看不到,或看到的尺寸不是要過的而要的那個還沒確認(**不知道**),就留著紀錄、不送任何會改尺寸的訊息。途中有手機來要過尺寸時,先前那次還原做完不刪紀錄。紀錄在還原做完、終端機結束或確認是別人的才刪。紀錄檔讀不了時改名成 `.corrupt` 保留(改不了名就不寫);寫檔失敗再試一次(Windows 檔案被占用)才記 log。
  - handle 換了(訂閱回結束或 `terminal_handle_stale`)時依 `paneKey` 重找;`terminal.list` 回 `truncated` 時找不到不算結束。做不成重試一次,之後等下次連上。
  - 結束的終端機:`agent.list` 仍列出但不帶 `terminalHandle`,不宣告 `terminal`、`send`、`stop`、`answer`;`terminal.list` 的 `connected: false` 直接回 `NotFound`,不訂閱(Orca 要等 10 秒才回)。
  - 捲動編碼在 `agent_terminal`(來源共用):滑鼠回報開著送滾輪(SGR 或舊式),只在 alternate screen 送方向鍵(`alternate_scroll`),鍵盤的 Page Up/Down 送按鍵,其他不送。
  - 可輸入用 `client.type: "mobile"`,唯讀用 `"desktop"` 而且不可以呼叫 `terminal.send`:手機類型的訂閱就有輸入資格。
  - 同一個終端機、同一種權限共用一條訂閱。Orca 只記最後一條手機訂閱,各開一條時先離開的會帶走別人的輸入資格。
  - 畫面從二進位串流還原,不用 `terminal.read`(會濾掉空行)。二進位與文字 frame 共用加密的計數器,每一則都要解開,否則之後全部解不開。
  - `terminal.send` 帶 `requireWriteSettlement`;`runtime_error` 分不出有沒有寫入,當成 `Unproven`。
- 終端機 Agent 的回答、送訊息、停止(`terminal_agent.rs`、`terminal_prompt.rs`、`orca/prompts.rs`,#452)的規則:
  - 判讀畫面與決定按鍵只用 herdr 那一份(`screen_prompt`、`screen_answer`、`claude_composer`、`agent_stop`),這裡只加送鍵前後的確認。選項編號一律從當下的畫面讀。
  - 判讀用的訂閱只用 `View`,而且只在 `blocked` 時存在。動作也先用 `View` 走一遍,確定要送鍵才改用 `Control`,並從頭再判斷一次。
  - 數字與 Enter 分開送:Codex 0.178 按數字只移動游標,0.173 按數字就送出,連著送的 Enter 會核准下一個請求。游標已在那一項時只按 Enter。
  - 選單消失或換成別的,連續兩次讀到才算回答成功;其餘是 `Unproven`,不補按鍵。
  - 請求的 `key` 每次出現都不同,`revision` 由畫面內容算出:同樣的核准再問一次是新的請求。
  - 送訊息只在 `claude_composer` 讀得出、而且是空的輸入框時打字,看到輸入框裡只有這則訊息才按 Enter。`!` 開頭與控制字元不打(會變成 shell 指令或按鍵)。
  - 同一個終端機的動作經 `Turns` 一個接一個做;主機回答時監看不判讀。
- 終端機 Agent 的對話(`orca/terminal_conversation.rs`、`orca/native_messages.rs`,#453)的規則:
  - 用 `nativeChat.*`,不用 `agent.read`(最多 50 則、每段 1200 字、沒有游標與工具內容),也不退回它。已對真的 Orca 1.4.319 測過 Claude Code 與 Codex;repo 裡沒有錄製檔。
  - 對應只在 `Chats::set_tabs`:分頁的 `agentStatus` 要 `paneKey` 與 `orcaSessionId` 都和清單相符,而且兩邊都只有一列用這個識別碼;其他情形一律不宣告 `read`。`READABLE_AGENTS` 是 Orca 讀得了的 Agent。
  - 每次讀、重讀與開始訂閱前都重做一次對應(`locate`),不用快取的識別碼。清單只在這次沒問到時沿用上次的對應。
  - Orca 沒有對應的能力旗標。每條連線先以不存在的訂閱呼叫一次 `nativeChat.unsubscribe`(沒有副作用),回 `method_not_found` 或 `forbidden` 就整條連線不宣告 `read`;之後讀取被這樣拒絕也一樣。
  - `transcriptPath` 只在用識別碼回 `notFound` 時才帶,而且只帶 Orca 這次給的值。app 給的值只有翻頁位置(解析成整數)會傳給 Orca。
  - 訂閱一定帶自己的 `subscriptionId`:不帶時取消訂閱會停掉這條連線的全部訂閱。
- 用量(#522):
  - context:原生聊天讀 `agentSession.options` 與訂閱事件的 `contextUsage`(`orca/options.rs`,只認 `report`、`estimate`);終端機 Agent 由它自己的對話紀錄算,和 herdr 同一份算法(`conversation::facts_of`)。
  - 方案用量:來源以 `AgentUsage` 回報「對話用的是哪個登入」與「來源看到的用量」,要不要沿用本機讀法只在核心(`source_usage.rs`)決定:email 加組織識別(Claude,本機讀 `.claude.json` 的 `oauthAccount.organizationUuid`)或工作區帳號識別(Codex,`account/read` 的 `workspaceRouting.chatgptAccountId`)都相同,或 Agent 的設定資料夾就是本機讀法讀的那一個;任一邊拿不到就用來源的值,沒有就回空的 `periods`。跑在別台電腦的聊天一律不沿用本機讀法。
  - 查詢節流只記住判斷得出來的結果;暫時判斷不出(`may_change`、沒有資料、問不到)下一次請求就再問。
  - 週期種類依長度:不到一天 `five_hour`、6–8 天 `week`、28–31 天 `month`,其他長度不回報;由短到長排序(herdr 的讀法同一條規則)。用量推播不帶週期種類,`month` 跨過門檻照樣通知。
  - Orca 管理的帳號一律不沿用本機讀法(email 相同也一樣)。Codex 終端機在 Orca 有管理帳號時分不出用哪一個,回報沒有。
  - Orca 回報的用量不發用量推播。
- 主機不存轉換後的訊息。app 把讀過的訊息與游標留在記憶體,所以兩種 Orca 對話的游標都帶主機版本(`paging.rs`):別的版本給的游標當成失效,整頁重讀,舊訊息才會換成新的樣子。herdr 對話的游標(`conversation.rs`)沒有帶版本。
- Agent 訊息與安靜回覆(#567,`orca/agent_mail.rs`;讀 1.4.326 原始碼,1.4.327 的格式相同):
  - 是不是 Agent 寄的只看 journal 的 `from`,不看文字;使用者打的假信封仍是使用者的話。背景回報看 `memorySource`(有 `origin` 的是使用者排定的自動化,照常顯示)。Orca 自己開始的巡視與整理、群組裡別的 Bot 點名,1.4.326 沒有欄位可看,只認 Orca 寫的固定開頭(`BACKGROUND_RUNS`、`groups::asked_by`),只留標題或名稱、不送指示;帶 `typedBy` 的一律是使用者的話。啟動、交辦與追加交代(`agent-start`、`agent-handoff`)是 `sent`。
  - 主旨與內文依 `orchestration.messages[].content` 的範圍取,以 UTF-16 計。範圍缺漏或對不上就拿掉信封、任務代碼與指示行(`ORCA_INSTRUCTIONS`),新版 Orca 多了指示要補進去。
  - 信太長時 Orca 只送「有幾封信、用什麼指令看」,沒有信封也沒有範圍:只送寄件者名稱,內文是空的。
  - 安靜回覆只認整則就是 `NO_REPLY`。沒有帶 `accepts_agent_messages` 的 app 不送它;寫到一半的可能已經送出,寫完時要整頁重來,接回的連線也一樣(`may_hold`)。
  - 送哪一種由 `ReadRequest::agent_messages` 決定;通知一律讀看得懂的那種:最近做完的一輪由 Agent 訊息或 Orca 自己開始、途中使用者也沒說話(`is_between_agents`,途中的訊息看 `turnScope`),或最後是安靜回覆時,不送「完成」通知(#598);「需要你」照送,最後是安靜回覆時不帶內容;讀不到對話時照常送。
  - 終端機 Agent 的對話沒有寄件者欄位,Agent 寄的訊息仍顯示成使用者的話。
- 建議提示詞(#568;讀 1.4.326 原始碼,只用假 Orca 驗過):
  - 有 `agent-session.prompt-suggestions.v1` 才在 `agentSession.subscribe` 帶 `capabilities.promptSuggestions: 1`;較舊的 Orca 遇到不認得的參數會整個拒絕。
  - 建議不在 journal 裡,只在沒有項目的 `batch` 帶 `promptSuggestion`(`null` 是拿掉)。每次訂閱後 Orca 都會重述現在的值,所以打開與重新開始的頁一律先帶空的 `suggestion`,不把舊的留給 app。
  - 有人訂閱時 Orca 才讓 Agent 產生建議;主機只在 app 開著對話時訂閱。Claude 啟動時沒有人在讀的話,Orca 會拿掉產生建議的啟動選項;之後才從 app 打開的,要等 Agent 重新啟動才有建議(`claude-structured-acquisition-launch.ts`)。
- 模型、推理強度與權限模式(#523):
  - 只給 hello 帶 `accepts_agent_source_controls` 的連線:已發行的 app 帶了 `accepts_agent_sources` 但不認得 `next_turn`,會顯示成沒切成功。沒帶的看不到 `agent_source_controls`,讀與切都回 `agent_action_unsupported`。
  - 來源以 `AgentControlling` 回報與切換;回 `None` 的對話(終端機裡的 Agent)由核心(`source_controls.rs`)照 herdr 同一套程序讀畫面、送鍵,先以只看畫面的連接做,要打字才接上能打字的。核心拿著 `AgentTerminals::turn` 的順位才送鍵,和回答、送訊息、停止不會交錯。
  - Orca 原生聊天(`orca/controls.rs`):`agentSession.setOption` 只記下選擇。模型與推理強度要 `current.confirmed` 有那一項、權限模式要 `runningPermissionMode` 變成目標才算 `switched`,否則是 `next_turn`;不看 Agent 種類。
  - Orca 回報的模型與推理強度是下一則訊息會用的值,沒有「這一輪正在用的」。回 `next_turn` 時該項帶切換前的值,之後的讀取就是新的值。
  - Orca 不回報一種 Agent 有哪些權限模式,`modes_of` 照 Orca 1.4.326 的對照表;`auto` 在 Claude 還要目前的模型有 `supportsAutoMode`,沒說就不列(Orca 自己也不給)。推理強度含 `chatEfforts`(Claude 的 `ultracode`);模型說 `effortsKnown: false` 是不知道,不是沒有。
  - 離開規劃時先換權限再離開。主機上 `purrdr bypass-permissions deny` 時不列也不收 `bypassPermissions`。
- 新增專案對話、Bot 與 Bot 群組(#524,`source_creation.rs`、`orca/creating.rs`;讀 1.4.326 原始碼,只用假 Orca 驗過):
  - `agent.launchReplay` 要 hello 時宣告 `agent.launch.v2`。`agent_session_operation_unknown` 是結果不明,其他有名稱的錯誤碼都是什麼都沒做。
  - 新工作區不用 launch 的 `create-worktree`:Agent 沒啟動時它不說工作區有沒有建好。先 `worktree.create`(`clientMutationId`)再對它 launch。
  - 專案的 setup 設定成「每次都問」時,沒帶 `setupDecision` 的 `worktree.create` 只回 `runtime_error`;所以先讀 `repo.hooks`,回 `setup_choice_required`,不替使用者決定要不要執行。
  - `bots.create` 與 `bots.groups.create` 的 `clientWriteId` 只供 `clientWrite.answer` 查結果,重送會再做一次;不重做靠主機自己的 `accepted_requests`。
  - `runtime_error` 分不出有沒有做,一律當成不明。
  - `worktree.list` 不帶 `limit` 只回 200 個。`agentSession.modelCatalog` 帶 `waitForListing` 時最多等約一分半。
  - `agent_source.create_options` 的 Bot 所在專案(#595):`bots.list` 只有 `projectId`,名稱以 `project.list` 的 `displayName` 對應(讀 1.4.327 原始碼)。沒有綁專案、對不到、對到不只一個或這次問不到都省略,Bot 照樣列出;沒有任何 Bot 綁專案時不問。
  - `agent_source.projects` 的專案是 Orca 的 repo;`bots.create` 的 `projectId` 是 Orca 的 project,用 `project.list` 對應。只列這台主機上的,SSH 與別台主機的不列。
- **實機驗證**:Orca 用獨立的 `HOME` 與 `ORCA_USER_DATA_PATH`,`orca serve --bind 127.0.0.1 --port <空的埠>`,連結用 `orca pair --mobile --address 127.0.0.1`。

## 協定訊息的特性(`message_traits`,raychiutw/purrdr.host#444)

- 每種 app 訊息的特性只在 `MessageTraits::of` 宣告,漏掉訊息或任何一項都編譯不過;`connection.rs` 不另外列訊息清單判斷。寫入類只看 schema 的 `x-write`。
- `WithoutHerdr`:`Unavailable` 是 herdr 連不上或跑不起來時會回 `herdr_unavailable`;其他(用不到 herdr、自己降級、回別的錯誤碼、沒有回應)都是 `Handled`。宣告 `Handled` 卻回 `herdr_unavailable` 時,debug 版會失敗。
- `WriteAudit::RefusedOnly`:收到時只記被唯讀拒絕的,允許的由處理端記。
- `message_traits/baseline.json` 是集中宣告前錄下的特性。新訊息不必加;刻意改變既有訊息的特性時才一起改。

## 回答 Agent 請求(`agent_answers`,raychiutw/purrdr.host#445)

- hook、畫面判讀、Codex daemon、Antigravity 送鍵要走哪一種,只在 `AgentAnswers` 依請求的 `Content` 決定;`connection.rs` 只把訊息交給 `permission`／`question` 並把結果轉成協定訊息,不看 Agent 種類或請求來源。
- `typing_pane` 回主機要送鍵的 Pane,呼叫端在執行回答之前先排隊鎖住它。
- 沒有證明就不能回採用:`PermissionAnswered.outcome` 是 `None` 代表只交給 Agent、沒有確認;`Unconfirmed` 與 `TimedOut` 是送了但無法證明。
- 唯讀裝置由 `connection.rs` 依 `x-write` 在進來之前擋掉,這個 module 不再判斷。
