# 中繼 client 與共用套件

改 `host-service/` 底下的共用套件、中繼 client 與它的小工具之前要知道的規則。設計與取捨見 `docs/adr/0029-relay-resume-and-replay.md`、`0030-relay-only-pairing.md`、`0032-relay-room-keys-without-backend.md`、`0043-pairing-code-computed-on-both-sides.md`、`0044-multiple-https-addresses.md` 與 `0045-ssh-uses-the-system-ssh.md`。

主機服務與 client 共用的部分拆成獨立套件,依賴方向固定是 `relay-cli` → `relay-client` → `relay-wire` 與 `protocol`:

- `host-service/protocol`(`purrdr-protocol`):協定型別,由 codegen 產生、只依賴 serde。主機服務以 `crate::protocol` 重新匯出;主機自己的邏輯不放進來。
- `host-service/relay-wire`(`purrdr-relay-wire`):中繼的線格式與純規則(框、協商、配對連結與配對訊息、接回、關閉碼),沒有 I/O。兩端都要一致的東西放這裡,不各寫一份。
- `host-service/relay-client`(`purrdr-relay-client`):中繼 client(GLOSSARY)。不依賴 `service`,也不進主機服務的發行檔;`test-support` feature 只給測試換掉連線。
- `host-service/relay-cli`(`purrdr-relay-cli`):中繼 client 的命令列小工具,薄外殼。

中繼 client 的整合測試對行程內真的主機服務加假中繼:配對與連線在 `service/tests/relay_client.rs`,聊天、對話、送訊息與停止在 `relay_client_operations.rs`,開新聊天在 `relay_client_new_chat.rs`,讀取與切換 Agent 的設定在 `relay_client_controls.rs`,方案用量與 Context 用量在 `relay_client_usage.rs`,子 Agent、Workflow、工具輸出全文與停止背景 Agent 在 `relay_client_background.rs`,對其他來源的聊天送出、停止與回答在 `relay_client_other_actions.rs`,使用它們的終端機在 `relay_client_other_terminals.rs`,工作資料夾的改動與差異在 `relay_client_changes.rs`,slash 指令與 skill 在 `relay_client_slash_commands.rs`,上傳到主機與主機取檔在 `relay_client_files.rs`,主機檔案管理在 `relay_client_file_management.rs`,文字檔在 `relay_client_text_files.rs`,上傳與下載檔案和資料夾在 `relay_client_transfers.rs`,註記在 `relay_client_notes.rs`,啟用 Agent 在 `relay_client_agent_activation.rs`,已配對裝置與核准新裝置在 `relay_client_devices.rs`,查看與更新主機服務、安裝與啟動 herdr 在 `relay_client_host_service.rs`,改名與關閉 Tab 在 `relay_client_tabs.rs`,改名與關閉 Workspace 在 `relay_client_workspaces.rs`,其他來源的聊天在 `relay_client_other_sources.rs`(來源是虛構的工具),ADE 的狀態與版本在 `relay_client_ades.rs`,新增 worktree 在 `relay_client_worktrees.rs`,改變有沒有送到 herdr 在 `relay_client_reached_herdr.rs`,核准與提問在 `relay_client_requests.rs`,舊的 session 在 `relay_client_sessions.rs`,瀏覽資料夾在 `relay_client_folders.rs`,模型與權限模式的選項在 `relay_client_launch_options.rs`,版面在 `relay_client_layouts.rs`,終端機在 `relay_client_terminal.rs`(自己一個執行檔),登入 Shell 在 `relay_client_shells.rs`(真的 PTY,只在 Unix 跑),Claude Code 狀態列的位置在 `relay_client_status_bar.rs`,加入這台電腦在 `relay_client_this_computer.rs`,以 HTTPS 配對在 `relay_client_https.rs`,以 SSH 加入在 `relay_client_ssh.rs`(只在 Unix 跑),以 SSH 安裝與移除主機服務在 `relay_client_host_setup.rs`(只在 Unix 跑;真的 `install.sh`、假的下載與主機服務),共用 `service/tests/support/relay_host.rs`。操作的測試以 `each_way!` 經每種連線方式各跑一次;新的連線方式加進 `Way`。`service/tests/support/relay_app.rs` 是獨立的參考實作,不得改成呼叫 client。規則:

- 斷線由 client 自己處理(`relay-client/src/resume.rs`,規則同 ADR-0029):接得回就補送;接不回就開新的 session,重送讀取、不重送已送出的寫入。斷線後重連遇 409 可能是自己的舊連線還占著名額,有限次重試後才說裝置已滿;第一次連線遇 409 立刻說明。
- 怎麼建立通道只有一個接點:`connector.rs` 的 `Connector`。經中繼是一條密文的線(`connect`),直接連是一條協定訊息的線(`open`);連上之後的打招呼、沉默逾時、重連與操作都在 `resume.rs` 的 `Link` 以上,不分連線方式。新的直接連線方式只加一個 `Place`、它的憑證內容與建立通道的方法。
- 直接連線沒有接回:斷線後是新的 session,照「主機不記得」處理。主機每 15 秒的 WebSocket ping 算聽到主機,45 秒沒聽到就重連。
- 加入與連線這台電腦,是執行主機服務的 `ssh-pair` 與 `bridge`(`host_program.rs`)。它收一個 `Launch`:要執行的 `Command`、等回答的上限,經 `ssh` 時還有那一次的暫存資料夾與紀錄(`Attempt`),用來說明失敗原因。權杖與裝置名稱只經標準輸入,不進參數;放掉連線後程式沒有自己結束就停掉它。偵測用不需要權杖的路徑,才不會在稽核留下被拒絕的連線。
- SSH 在 `ssh.rs`(加入、確認金鑰、連線)、`ssh_command.rs`(選項、遠端指令、失敗原因)、`ssh_host_key.rs` 與 `ssh_destination.rs`。它執行系統的 `ssh`,之後和這台電腦走同一段 `host_program.rs`。改選項之前先讀 ADR-0045,並以 `ssh -G -F <暫存設定檔>` 確認組合有效;新版才有的選項會讓舊的 `ssh` 直接失敗。
- 沒確認過的主機金鑰一律停在登入之前;連線只用 `StrictHostKeyChecking=yes`。金鑰變了沒有略過的選項,也不自動改用另一份紀錄。
- 以 SSH 安裝與移除主機服務在 `host_setup.rs`。安裝只執行正式 Release 的一行安裝腳本(`install.sh`),下載、核對雜湊值與失敗時的還原都由它和主機服務做;腳本整份下載完才執行,並清掉主機上會改變來源或版本的環境變數。要裝哪一版是 `HostServiceRelease`,只收合格的版本號,因為它會寫進遠端指令。安裝與移除都拿著 `SshHost`,所以一定登入過、核對過主機金鑰,呼叫端也看得到會改變什麼。
- 安裝與移除沒有連線可以重送:做之前先看有沒有裝,途中斷線就再登入看實際狀態,最多等 90 秒,看不出來是 `OutcomeUnknown`,從不自動執行第二次。安裝期間主機上有 `~/.purrdr-installing`(裡面是那個 shell 的識別碼),看到它還在進行就只等結果;超過 15 分鐘或那個 shell 不在了就不算。有沒有裝看 `install.json` 與 `--version`,不用 `version`:它會先連 GitHub,主機連不出去時要等到逾時。
- 失敗的原因:`install --json` 的失敗種類對應到 `Error`;還沒執行到主機服務時只有 `install.sh` 的英文訊息,由 `why_not_installed` 比對其中幾句,改那個腳本的訊息時要一起看。主機的說明放在 `HostSetupError::detail`。
- Windows 主機只看得到有沒有裝,不能安裝與移除:Win32-OpenSSH 把遠端指令放在工作物件裡,指令結束就停掉裡面的程式,裝好後啟動的主機服務與延後刪除資料夾的指令都會被停掉。
- 測試的 `ssh` 是 `service/tests/support/fake_ssh.rs`:照選項核對主機金鑰,再在本機執行遠端指令。測試不執行真的 `ssh`。
- HTTPS 的 TLS、請求與 WebSocket 在 `https.rs`,配對流程在 `https_pairing.rs`,兩者之間是 `Connector::https`(一個請求一個回應)。指紋是 SPKI 的 SHA-256;不接受的憑證要在送出任何東西之前就擋下,原因分成系統不信任(帶指紋)與公鑰不同。
- 配對分成 `Client::pair`(連結,先試 HTTPS 位址)、`pair_at`(自己輸入位址與配對碼)與 `pair_over_relay`(只用中繼,小工具用這個)。`Stage::ConfirmFingerprint` 與 `Stage::RelayOffered` 會停下來,呼叫端以 `Pairing::proceed` 同意。
- 配對碼送出之後一律不重送、不換位址。`POST /v1/pair` 在背景做完,拿到的權杖由 `Issued` 保管:沒有結果就放掉時以 `/v1/revoke` 作廢。核准了但沒有人收下的憑證由 `Unclaimed` 移除。
- HTTPS 連不上與系統不信任憑證算斷線,會繼續重試(換網路或登入網頁擋住時就會這樣);公鑰和指紋不同就結束。
- 沒安裝與沒在執行在連上之後都算斷線,會繼續重試:主機服務更新或重新啟動時就會這樣。
- 失敗原因是 `relay-client/src/error.rs` 的 `Error`,每一種要有依據:中繼的 401 不說明原因,只能說「可能」;401、409 以外的 HTTP 拒絕是 `RelayBusy`,不是連不到中繼;會改變主機的請求結果不明時用 `OutcomeUnknown`。
- 主機在等核准的連線上不會自己 ping,所以由 client 每 15 秒 ping,45 秒沒收到主機任何東西就結束配對。
- hello 帶 `accepts_herdr_state`(沒有 herdr 的主機也連得上、撤銷得掉),`app_version` 固定是 `0.56.0`,意思是看得懂那一版起的錯誤碼,不是 client 自己的版本;不帶的話主機會把較新的錯誤碼換成舊的,分不出結果不明與請求已經結束。
- 公開介面只有型別化的操作,不露出協定訊息、訂閱編號或游標;`Connection` 上一個操作一個模組。主機沒有的功能回 `HostTooOld`,唯讀裝置的寫入回 `ReadOnly`,兩者都不送出。
- 主機有沒有一項功能只看 `Capability`(`capability.rs`):有功能名稱的用 `Sign::Feature`,沒有功能名稱的舊訊息用 `Sign::Since`(第一個含有那則訊息的正式版;beta 比同版號的正式版舊,看不懂的版本當成沒有)。
- 新的操作用 `host.rs` 的 `Host::read` 與 `Host::change` 送(列表共用 `chats::list`):先看唯讀與 `Capability`,主機的錯誤轉成 `Error`。要連同主機的說明用 `try_change`;主機自己就要花一段時間的讀取用 `read_within`。要分辨這裡沒有對應的錯誤碼時才直接用 `Host::request`(`git_project`;`status_bar` 把主機的任何錯誤都當成沒有),仍先 `require`。`rejected` 是功能有、主機仍回 `invalid_message` 時的原因,呼叫端要能從它知道改哪裡。
- 新操作的失敗原因在 `Error::reason` 對應,由 `read`、`change` 與第一則訊息使用;較早的操作(列表、送訊息給聊天、停止、回答、終端機)用較粗的 `of_host`,使用端已經照它顯示,不改;例外是只有其他來源才會有的 `ActionUnsupported` 與 `ActionRefused`,`of_host` 也分得出來。主機沒說有沒有送到 herdr 時看 `leaves_doubt`:herdr 逾時、斷線或回應看不懂都是 `OutcomeUnknown`。使用者能採取不同行動的原因各有一種;herdr 給了這裡不認得的錯誤碼是 `HerdrRefused`,沒有回答是 `HerdrFailed`。會改變主機的請求有沒有送到 herdr 由主機以 `may_have_reached_herdr` 說,`Error::of_change` 是唯一判斷的地方,建立、啟動、改名、關閉、新增 worktree、送訊息、停止、強制結束與回答都用它:`false` 確定沒送到,回 `HerdrStopped`、`HerdrMissing` 或 `HerdrFailed`,使用端可以讓使用者再送;`true` 可能送到了,回 `OutcomeUnknown`,不自動重送。沒有這個欄位(較舊的主機,或 herdr 以錯誤碼回應)就照各操作原本的判斷:`change` 遇到 `herdr_unavailable` 一律 `OutcomeUnknown`,原因由重新讀取 `Connection::workspaces` 取得;送訊息、停止與回答回原本的原因,其實可能已經送到。`message` 只給人看,不解讀。
- 開新聊天在 `new_chat.rs`,列表在 `workspaces.rs`。建立 Workspace 與 Tab 沒有識別碼,結果不明就回 `OutcomeUnknown`,由呼叫端重新讀取 `Connection::workspaces`;主機沒給編號也算不明,不猜。
- `NewTab` 只能由建立得到,`Connection::discard` 只收它。關之前重新讀取列表,還是剛建立時的樣子才關;Agent 啟動了或結果不明、多了 Pane 或 Agent、shell 正在執行指令、關掉會連同原本就有的 Workspace 一起關的都留著。關掉或已經不在的不再送,結果不明後再關要比對終端機識別碼,編號可能已經給了別的 Tab。送出關閉之後,除非主機明確說沒關、之前也沒有不明的關閉,那個 Tab 不能再啟動 Agent。建立的回應沒有終端機識別碼,所以第一次關之前編號就換了主人的看不出來。
- 替 Tab 改名與關閉在 `tabs.rs`,都沒有識別碼,結果不明時由呼叫端重新讀取 `Connection::workspaces`。Tab 不在是 `TabGone`。改名(0.13.1)比關閉(0.15.0)早有,各有自己的 `Capability`。有幾個 Pane、Agent 是否在工作、是不是 Workspace 的最後一個 Tab,都從同一份列表看;關掉最後一個 Tab 會連 Workspace 一起關。
- 替 Workspace 改名與關閉在 `workspaces.rs`,規則和 Tab 相同,兩者都從 0.6.1 起,共用一個 `Capability`。改名回傳主機實際使用的名稱,主機沒說就是空的,不猜。同一個 repo 的其他 worktree 還開著時 herdr 不關,是 `WorktreesOpen`;已經不在是 `WorkspaceGone`。關掉 Workspace 不會刪除 worktree 的資料夾。
- 新增 worktree 在 `worktrees.rs`,和建立 Workspace 一樣得到 `NewTab`。分支已經存在時,主機會切到那個分支,不算失敗。git 拒絕的原因是 `WorktreeRefused` 加 `WorktreeError::detail`:原文隨主機的語言而不同,只給使用者看,不解讀。
- `Connection::git_project` 用 `git.status` 判斷,主機只收目前有 Agent 的工作資料夾。每個 Pane 的資料夾都問得到而且答案相同才回是或不是,否則是 `Unknown`。
- 舊的 session 在 `sessions.rs`:`recent_sessions` 是整台主機(`Capability::AllSessions`),`sessions_in` 是指定資料夾(`Capability::FolderSessions`),Claude 與 Codex 各問一次再合併。主機不說清單有沒有截短,到了上限 50 筆就當成可能還有。整台主機的清單會排除正在執行的,主機讀不到 herdr 或 Orca 等其他來源、或有 Agent 說不出自己的 session 時不保證;指定資料夾一律不排除,由 `may_include_running` 說明;`PastSession::is_open_in` 比對 Workspace 列表裡每個 Pane 的 Agent,不能用聊天列表,它一個 Tab 只有一個。摘要是對話內容,`Debug` 不印。
- 接續以 `AgentLaunch::resume` 在 `NewTab` 啟動,建立與啟動的規則和開新聊天相同。Tab 要開在 session 原本的資料夾:主機只確認對話紀錄還在,不比對資料夾。
- 瀏覽資料夾在 `folders.rs`,起點是打招呼時主機說的家目錄。上一層與子資料夾的路徑照主機的系統組(Windows 與其他不同),使用端不自己拼。
- 模型與推理強度的選項在 `launch_options.rs`,只列主機給的。`AgentLaunch::with_options` 換了內容就換識別碼;主機沒有這項功能時不送,不會悄悄用預設值啟動。
- 權限模式也在 `launch_options.rs`,由 `Connection::permission_modes` 讀,和模型清單分開:主機拿不到模型清單時仍給得出來;`None` 是這種 Agent 沒有這項設定(目前只有 Claude Code 有)。主機關掉的模式不在清單裡;`default` 是使用者在主機上的設定,可能是裝置不能指定的,使用端要照樣顯示。`AgentLaunch::with_permission_mode` 換了內容就換識別碼。`agent.start` 從 0.6.1 就收權限模式,但那些主機說不出有哪些、預設是什麼,所以看 `launch_permission_modes` 這項功能,沒有就不送。
- 終端機以 Pane 開啟(`open_pane_terminal`),不必有 Agent;只有終端機的 Tab 就是建立之後不啟動 Agent。以聊天開啟的 `open_terminal` 是同一條路。
- 登入 Shell 在 `shells.rs`,由主機持有,使用端拿到的是同一種 `Terminal`。放掉 `Terminal` 是離開(`shell.detach`),`Connection::close_shell` 才是結束;斷線、收得太慢(主機或連線套件的緩衝滿了,例如輸出很多而使用端來不及畫)與在同一條連線再接一次,原來的都以 `Interrupted` 結束,Shell 還在,由使用端決定要不要 `attach_shell`,先收到重播。推送只帶 `shell_id`,`connection.rs` 記著每個 Shell 現在屬於哪個訂閱。主機不說輸出是哪個大小,事件裡的是最近一次要求的。捲動由使用端的終端機自己做。經中繼時四項操作都在這裡就回 `NotThroughRelay`:主機本身不擋。
- Claude Code 自己畫的狀態列在 `status_bar.rs`,由主機判讀,這裡不讀畫面文字。只要有一點不確定(包括主機以錯誤回答)就是 `None`,使用端照原樣顯示。讀到的是那一刻的畫面:`StatusBar::rows_in` 比對列數,不同就不給;主機不說欄數,所以改了大小或畫面有新內容之後要重新讀取。主機只讀畫面最後 40 列,也不說有沒有截掉:終端機超過 40 列時一律是 `None`。`bottom_rows` 比功能旗標 `pane_screen_agents_status` 晚出現,所以 `Capability::StatusBar` 看版本(0.29.1)。
- 版面在 `layouts.rs`:每個 Pane 的位置、分割方向與比例照 herdr 給的,起點換成 Tab 的左上角;有一處看不懂就整個不給。`Connection::watch_workspaces` 訂 herdr 的 Workspace、Tab、Pane 與 `layout.updated` 事件,收到就重讀整份列表。herdr 不認得其中一個事件會拒絕整個訂閱,那時只在重試時重讀。
- 一個 Tab 有好幾個 Agent 時,聊天列表只有第一個;`Workspace::chat` 把任一 Pane 的 Agent 變成可以讀對話、送訊息與停止的 `Chat`。
- 一次 `AgentLaunch` 有自己的識別碼。Pane 的 shell 還沒準備好(`agent_pane_busy`)時換識別碼再試幾次;識別碼依次數固定,再送同一次會照同樣的順序拿到同樣的結果,不會啟動兩次。
- 只有 `Launched::Ready` 給的 `ReadyAgent` 能建立第一則訊息(`OutgoingMessage::first`);還沒就緒的從聊天列表送。`Chat::id` 的 `pane()` 與 `NewTab::pane` 相同就是那一筆聊天。
- 憑證要留到下次啟動時,用 `Credentials::to_secret_string` 存進系統安全儲存區,以 `from_secret_string` 讀回;格式帶版本,改欄位要遞增並仍讀得懂舊版,否則使用者得重新配對。中繼以外的連線方式多一個 `kind`;沒有 `kind` 的就是中繼。
- 持續更新的內容(聊天列表、Workspace 與版面、對話、核准與提問)走 `host.rs` 的 `Follow`:第一次與每次重新同步都給全部,之後給增減;讀不到時說一次原因並繼續試。接得回時主機留著訂閱,不必重新同步。
- 連線現在怎麼樣走 `Connection::status`(`status.rs`):連著、重連中與原因、結束與原因。第一次連不上由使用 client 的程式自己重試;連上之後斷線由 client 重連。
- 聊天的最後一句(`previews.rs`)跟列表分開讀:先給列表,再把要讀的合併成一個請求;只讀新出現、狀態變了、換了對話或事件提到的,工作中的每 30 秒再讀一次,剛停下來的補讀一次。事件提到的即使狀態和上次一樣也要核對:斷線期間或很快跑完的一輪,「工作中」與「閒置」會一起處理,再讀到的狀態和之前相同。帶上次的版本,路徑每條連線重新定位;讀不到不影響列表。最後一句是對話內容,`Debug` 不印。
- `ChatUpdates::refresher` 與 `OtherChatUpdates::refresher` 給出 `Refresher`:要求立刻重讀,等到讀完才回來,讀到的內容仍從 `next` 出來。重讀途中再要求的等同一次;等著重試時要求會馬上試。有任何一個最後一句因為主機忙或連線問題沒有得到回答就是失敗,已經有的內容不收回;主機回答了但讀不到對話紀錄的不算失敗。
- 聊天列表訂閱 herdr 事件被拒有三種(`chats.rs` 的 `Refusal`):讀完列表之後有聊天關閉是 `pane_not_found`,重讀列表再訂閱,連續被拒時越隔越久;herdr 不支援事件就每 30 秒重讀並核對,每次順便再試一次訂閱;兩者都不當成錯誤。其他的才是原因。每次重新訂閱成功都把每個最後一句再核對一次,因為沒有訂閱的空檔裡事件會漏掉。Workspace 與其他來源的列表不分這幾種,被拒就是錯誤,過一會兒重試。
- 最後一句像不像機密只由主機判斷(`push_preview::may_contain_secret`,和推播同一個函式,案例在 `protocol/push-preview-cases.json`),以 `LastMessage::may_contain_secret` 原樣交給使用端。這裡不另外判斷:`text` 已經清掉格式控制字元,看不出偽裝。空的是主機太舊,使用端自己檢查;重新連上後會整句重讀,主機更新過就拿得到。
- 要記住一筆聊天(釘選、選取)用 `Chat::tab`:一筆聊天就是一個 Tab,Agent 重開、換對話或換 Pane 都不變。`ChatId` 是 Agent 現在的 Pane,只用來對它做事;`OtherChat::id` 是例外,它不是 Pane,可以存起來。Tab 關掉後 herdr 可能把編號給別的 Tab。
- Agent 的顯示名稱(`agent_names.rs`)與 app 的 `AgentNames` 一致;認不得的顯示主機給的名稱。
- `Credentials::address` 是 HTTPS 憑證加入時實際連上的位址,可以顯示;其他連線方式沒有。
- `Credentials::is_same_host` 只比同一種連線方式的憑證(HTTPS 都有指紋時比公鑰、否則比位址;中繼比主機指紋;主機重裝後指紋會變,是另一台)。不同連線方式是不是同一台,連上後比 `Connection::host_id`;它只用來認出同一台,不能用來信任主機。
- 執行中的 Agent 的設定在 `controls.rs`:目前的值、可選項與切換結果都照主機說的。`Setting` 分開讀得到、讀不出來(包括不認得的值)與這種 Agent 沒有。主機查不到模型支援哪些推理強度時給的是常見的那幾級,以 `efforts_are_guessed` 說明。主機不說哪幾項能切換(例如 Antigravity 列得出推理強度,現在只有 Claude Code 能切換模型與推理強度),結果是 `Unsupported` 才知道。這裡沒有模型清單,要選的從 `launch_options` 拿。權限模式的名稱在這裡和啟動時不同(`normal` 與 `manual`),轉換只在 `PermissionMode`;`DontAsk` 只會讀到,不能選。Ultracode 另有功能名稱。切換帶現在的 session 由主機比對;看到聊天時主機還不知道 session 的,先重讀列表,換了 Agent 或已經有 session 就是 `ChatChanged`。主機讀不出畫面或沒有確認到生效是 `NotConfirmed`,可能已經送出按鍵,不當成已切換。
- 方案用量與 Context 用量在 `usage.rs`,都只讀,`Capability::Usage` 從 0.19.0 起:方案用量的訊息 0.12.0 就有,但到 0.19.0 才有帳號、舊值的說明與 Antigravity。`Connection::plan_usage` 問的是一種 Agent 在主機上登入的帳號,不是某個聊天;主機同一種五分鐘內只自動查一次,期間給的是同一個結果,包括失敗;不是最新的看得出來,因為 `PlanUsage::read_at` 是主機讀到的時間。使用者按重新整理,或剛登入、裝好 Agent 之後用 `refresh_plan_usage`,不要定時呼叫。查詢失敗時主機給同一個帳號上次的值,以 `is_last_known` 說明。重設時間過了的額度主機不給,`limits` 空的不是用量為零。
- 沒有方案用量的原因各是一種 `Error`:沒有安裝、沒有登入、主機不支援這種 Agent、這次問不到又沒有上次的值,以及 `UsageNotEnabled`。最後一種只有 Antigravity 會有:它沒有可以查的介面,用量由主機在啟用 Antigravity 時裝的設定在它執行時存下,停用就沒有(啟用見 `agent_activation.rs`);Claude Code 與 Codex 不需要啟用。啟用了但還沒執行過是成功而 `read_at` 是空的。
- 判斷幾台主機是不是同一個方案:同一種 Agent,而且 `PlanUsage::account` 兩邊都有值並相等(email 與工作區都相同)。是同一個就合成一份,用 `read_at` 較新的;有一邊是空的就當成不同的,各自列出,不加總。Antigravity 沒有帳號,一律分開列。帳號只用來比對與顯示,不寫進記錄,`Debug` 不印。
- `Connection::context_usage` 每次都從對話紀錄重新讀一個聊天的;主機不確定模型的上限時只給 token 數,不要自己猜百分比。主機只往回看最近的 200 行,找不到回覆就是空的。其他來源的聊天目前沒有。
- 主機沒有背景 Agent 的清單,由 `delegated`(`delegated.rs`)從手上的訊息整理:只看得到已經讀進來的,Agent 程式關掉時對話裡不會有紀錄,會停在執行中。結果的意思由主機說(`DelegationResult`);主機太舊沒有說時,不等它做完的當成還在執行。做完的 Agent 可能又被叫回來(`DelegationResult::Resumed`),那次呼叫不是 `Part::Delegation`,結束的通知也沒有原來的呼叫,所以以 `TaskId` 對回原來的工作。
- 子 Agent 的對話和一般對話同一種:`ConversationId::of_agent_called_by` 給出識別碼,用 `Connection::conversation` 讀,可以一層一層往下。它的紀錄還沒寫出來時是 `ConversationUnavailable`,會繼續試。
- `Connection::workflow` 跟著一個 workflow 的進度(`workflows.rs`):主機不推送,每三秒問一次,沒變就不送內容。`is_running` 是假的就是結束了;主機看不懂紀錄時給原文,不猜。它與找子 Agent 的對話直接用 `Host::request` 和 `of_host`:紀錄還沒寫出來是 `ConversationUnavailable`,不是 `Error::reason` 說的 `SessionGone`。workflow 裡各個 Agent 的對話主機沒有提供。
- 工具結果只有摘錄時帶 `full`,用 `Connection::tool_output` 一次讀一頁(最多 256 KiB),要讀多少由使用端決定。那一行被改寫就是 `OutputGone`。
- 工作資料夾的改動在 `changes.rs`,只有讀取。主機只讓裝置看有 Agent 在裡面的資料夾,所以參數是聊天,每次先重新讀取列表取得 Agent 現在的資料夾。`Connection::changes` 是檔案列表,`diffs` 是每個檔案的差異,`diff` 只讀一個;`Diffs::truncated` 時有的檔案只剩 `TooLarge`,用 `diff` 一次讀一個。沒有內容的原因各是一種 `DiffContent`。改名由主機判斷(`Capability::Renames`),只認內容完全相同的(還沒 `git add` 時換行經過轉換、或只改了大小寫而檔案系統不分大小寫的認不出來),畫面上只有新的那一筆;較舊的主機是一個刪除加一個新檔,這裡不猜。
- 上傳到主機的附件(`attachments.rs`)先上傳再送訊息:`Connection::upload` 成功才有 `Attachment`,`OutgoingMessage::with` 只收它,所以上傳中斷時不會有訊息送出去。上傳的失敗都從 `upload` 回來,`OutcomeUnknown` 只會來自 `send`。上傳屬於這條連線,中斷了從頭再傳;放掉就取消,主機在連線結束時刪掉傳到一半的。訊息裡的附件是接在文字後面、一行一個的主機路徑,主機讀對話時會認出來並另外列在 `Part::Files`。主機不看內容,照片裡的位置等中繼資料由使用端在上傳前拿掉。
- 主機取檔(`files.rs`)先查詢再讀:`Connection::find_file` 給的 `HostFile` 是查詢當下的版本,`read_file` 只讀那個版本。能讀哪些由主機決定:Agent 工作資料夾裡的,與這條連線開過的對話裡提到的暫存檔、工具輸出和上傳的檔案,而且不在排除清單。後一種要先開啟對話;直接連線斷掉重連後主機不記得開過哪些,讀到一半也會變成 `FileNotAllowed`,重新開啟對話再讀。它和主機檔案管理(`files.*`)是兩種權限,這裡不用那一種。
- 主機檔案管理在 `file_management.rs`(`files.*`,功能旗標 `file_management`)。允許的根目錄、看不到的項目與上限都由主機決定,這裡不放寬,也不能從這裡改。清單一次一頁,`FolderContents::more` 有值就是還沒列完。搬移、複製、刪除與計數每個路徑各有結果(`ItemOutcome`),照要求的順序;主機少給或給了不認得的原因時是 `OutcomeUnknown`。計數是不刪東西的 `files.delete`,協定當成寫入,所以唯讀裝置不能算;沒有等到答案不是結果不明,而是 `NotCounted`。錯誤碼對應在 `Error::of_file_management`,單獨回應與逐項結果共用。
- 讀寫文字檔在 `text_files.rs`(`files.text.*`,範圍同主機檔案管理)。存回一定要帶讀到的 `TextVersion`,版本不同是 `TextSave::Changed` 與現在的版本,不是錯誤;另存新檔是另一個操作(`create_text`),從不覆蓋。上限 `TEXT_LIMIT` 是協定寫定的 1 MiB,超過的在這裡就擋下:太長的訊息會讓直接連線中斷。主機的 `files_too_large` 在這裡是 `TextTooLarge`,下載檔案時是 `TransferTooLarge`。
- 在這台電腦與允許的根目錄之間傳檔案和資料夾在 `transfers.rs`,這台電腦那一側的檔案在 `local_files.rs`。上傳用 `folder.upload.*`(功能旗標 `folder_upload`,資料夾另外用 `files.mkdir`),下載用 `files.download`,都分塊,不整個放進記憶體。單一檔案的上限(`DIRECT_TRANSFER_LIMIT`、`RELAY_TRANSFER_LIMIT`)與要先問使用者的大小(`RELAY_CONFIRMATION`)和手機 app 同樣的數字,在傳之前就檢查;資料夾先列完全部才開始,所以問之前什麼都沒傳。主機的上傳另有 25 MiB 的上限,由主機回 `FileTooLarge`,這裡不重複檢查。
- 傳輸從不覆蓋:下載先寫隱藏的暫存檔,完整了才以硬連結換成正式名稱(不支援時先佔住名稱再換),同名時用和主機一樣的編號規則;放掉或失敗就刪掉暫存檔。上傳到一半放掉時,送一塊位置不對的讓主機刪掉收到的,協定沒有取消。最後一塊結果不明才是 `OutcomeUnknown`,之前的都是 `UploadFailed`。
- 傳資料夾時,一個項目自己的問題(太大、名稱不能用、主機不允許、途中被改)記在 `Transferred::skipped`,其他的繼續;連線類的問題整個停下。兩邊都不跟著連結走。主機不列出的項目(排除清單裡的、指到範圍外的連結、名稱不是文字的)這裡不知道,不在清單裡。主機一條連線最多同時收 8 個上傳,`Host::uploads` 讓多的排隊。下載時主機給的每個名稱都要是單純的一個檔名(`local_files::is_name`,也看這台電腦的系統),不然不下載:主機不能決定寫到選定的資料夾外面。
- 已配對裝置在 `devices.rs`:清除別台用 `Connection::remove_device`,主機上已經沒有也算成功;是這台裝置自己就回 `ThisDevice` 而不送出,移除自己一律走 `Connection::revoke`。最後連線的時間分得出「從未連線」與「主機太舊沒有記」。
- 等著核准的新裝置在 `new_devices.rs`:重新同步會再給一次全部(`All`),其餘同一台只給一次。驗證碼只顯示在新裝置上,由使用者輸入、主機核對;這裡拿不到,也不檢查。驗證碼錯是 `WrongCode`,可以再試;這一次錯滿五次是 `TooManyWrongCodes`(主機以 `code_attempts_exceeded` 說明),逾時由 `NewDeviceEnd::Expired` 得知。
- 主機服務的版本與更新在 `host_service.rs`。`Connection::update_host_service` 只要求一次;結果不看斷線,也不看說明文字:以 `StartedUpdate::progress` 比對之後讀到的狀態,正在執行的版本(打招呼時說的)換了就是更新好了,沒換而主機說更新還在進行(`updating`)就再等,否則是失敗,原因是 `last_update` 的原文。較舊的主機沒有 `updating`,只能說還沒有確認。要求本身結果不明時不重送,從 `Connection::host_service` 看。主機只說有沒有 Agent 在工作,有幾個由使用端從聊天列表算。
- 安裝與啟動 herdr 在 `herdr_setup.rs`:工作在主機上進行,和連線無關,重新連線後照樣讀得到進度。主機太舊是 `HostTooOld`,系統不支援是 `HerdrSetupFailure::SystemUnsupported`,這兩種主機都不能代為安裝。herdr 的版本從 `Connection::ades` 看;協定沒有 herdr 的最新版本與更新,不用終端機指令代替。
- 啟用 Agent 在 `agent_activation.rs`(`agent_activation.*`,ADR-0033),不用較早只裝其中一項的操作。啟用就是同意,不另外詢問;主機以裝置記帳,別的裝置還啟用著時停用不會動設定。啟用後有一項沒裝成仍然是成功的回應,狀態一律看主機回的 `items`。`Failed` 再啟用一次會補裝,`Blocked` 是使用者自己的設定擋住,重試沒有用;認不得的原因是 `Other`,認不得的項目與狀態不當成失敗。
- You Should Know 註記在 `notes.rs`:主機只交出外掛的檔案原文與版本,這裡只取出一個聊天的那一則,看不懂的當成沒有。處理時帶讀到的版本由主機比對;別處同時改過就重讀,還是同一則(種類、句子與時間都相同)才再送一次,第二次還是衝突就交給使用端(`NotesChanged`)。Claude Code 沒有裝外掛、外掛沒有資料、沒有註記都是 `None`,檔案壞了才是 `NotesUnreadable`。處理與復原會改寫使用者家目錄裡外掛的檔案:使用端在每台主機第一次處理之前,要先說明並取得使用者同意,這裡不替它問也不記。
- slash 指令與 skill 在 `slash_commands.rs`:`Connection::slash_commands` 給 herdr 的聊天,`other_slash_commands` 給其他來源的。主機只列得出 Claude Code、Codex 與 Antigravity 的;其他 Agent 是 `None`,不是錯誤,也不是空的清單。主機對認不得的 Agent 與不見了的 Pane 都回 Claude Code 的清單,所以先重新讀取列表看 Pane 裡現在是哪一種,不是原來的就是 `ChatChanged`。Agent 內建的指令(例如 `/compact`)主機不列,由使用端自己處理。
- 選了一項就把 `SlashCommand::prefix` 接著 `name` 放進輸入框:`$` 可以放在文字中間,`/` 只能在開頭。
- `!` 開頭的 shell 指令(例如 `!git status`)沒有另外的操作,用 `OutgoingMessage` 照原文送就夠了:主機把整段文字交給 herdr 打進輸入框,不等 Agent 反應,所以結果是 `Delivery::Sent`。指令與輸出之後以 `Part::Command` 與 `Part::CommandOutput` 出現在對話裡(Claude Code)。唯讀裝置不能送。其他來源的終端機 Agent 不收 `!` 開頭的文字,那是主機刻意擋的,不另外開票。以上只對假的 herdr 測過,真的 Agent 執行 `!` 指令還沒有在實機確認。
- `Connection::stop_background` 只停背景 Agent。背景指令停不掉:`background_commands` 不是零就不能說全部停了。`StopOutcome::Unsupported` 是主機不會停這種 Agent 的;它和 `stop` 不同,不改送 Esc,因為那停的是主回合。
- 強制結束(`Connection::force_stop`,在 `stop.rs`)是另一個操作:對 Pane 送一次 Ctrl-C,可能連 Agent 程式一起結束,使用端先問過使用者。先重新讀取列表,只有同一個 Agent、同一段對話而且正在工作時才送,並帶上現在的 session 由主機在送出前再比對一次;停下來了、在等回答、看不出狀態各有自己的 `ForceStopOutcome`,不送;主機不知道 session 時沒有東西可以比對,當成看不出狀態。主機送出前只再比對 session,不看狀態:讀完列表到送出之間(包括途中斷線重連,最長一個請求的期限)才停下來的仍會收到。0.7.0 之前的主機會忽略 `expected_session` 直接送出,所以當成沒有這項功能。不在 herdr Pane 裡的聊天(有 `source`)是 `ActionUnsupported`;這裡看 `source` 是因為按鍵只送得進 herdr 的 Pane。
- herdr 以外來源的聊天在 `other_sources.rs`。以 `Client::including_other_sources` 要求了,hello 才帶 `accepts_agent_sources`;沒要求的連線收到的內容不變,`other_chats` 一律是 `HostTooOld`。它和 `chats` 分開列,型別也不同:`OtherChat` 沒有 Tab 與 Pane,herdr 讀不到時照樣列出,而「讀不到 herdr」與「herdr 上沒有聊天」仍看 `chats` 是錯誤還是空的。
- `OtherChat` 能做什麼只看 `abilities`,不看 `source` 與工具名稱;不認得的能力略過。來源不能用時聊天還在,狀態不明、沒有任何能力。主機服務剛啟動、來源還沒回報時列表是空的,回報後才出現。
- 其他來源的對話用同一個 `Connection::conversation` 讀,`ConversationId` 裡面是主機給這條連線的參照。重新連線(主機不記得這條連線),或來源中斷後恢復、列表上的值變了,舊的就失效,開著的對話一直是 `ConversationUnavailable`:這裡不自動換成新的,因為分不出那筆聊天是不是換了一段對話。使用端從 `watch_other_chats` 拿新的重新開啟,也不把它存起來。
- 要求了其他來源的連線,`Connection::requests` 也會收到它們等著的核准與提問,`AgentRequest::chat` 和 `OtherChat::id` 相同。
- 對其他來源的聊天做事:送訊息用 `OutgoingMessage::to_other`(要有 `Ability::Send`),在群組發言用 `OutgoingMessage::to_group_of`(要有 `Ability::PostToGroup`),兩者都交給 `Connection::send`;停止用 `Connection::stop_other`;核准與提問用原本的 `answer_approval` 與 `answer_question`。主機對送訊息與發言走同一個動作,只有這裡把它們分開,所以不要用一個代替另一個。其他來源的核准只收 `Approval::options` 裡的(`has_only_options`),允許一次與拒絕也在裡面;提問不能取消(`can_cancel`)。看到的聊天沒有那項能力就是 `ActionUnsupported`,來源那時不能用則是 `SourceUnavailable`,都不送;工具這次不接受是 `ActionRefused`,工具不能用是 `SourceUnavailable`,三者都沒有做。主機說已確認、已接受、沒辦法證明,送訊息是 `Delivery::Confirmed`、`Delivery::Sent`、`OutcomeUnknown`,停止是 `Stopped`、`Requested`、`OutcomeUnknown`,回答是 `Delivered`、`Accepted`、`Unconfirmed`。結果不明時套件不再送。
- `stop` 只停主回合,`stop_other` 可能連背景工作一起停:有的工具只能結束整個 Agent,有的只停一輪,主機沒有說是哪一種,使用端要先告訴使用者背景工作可能會一起停。
- 其他來源的終端機用 `Connection::open_other_terminal` 開,拿到的是同一個 `Terminal`。要有 `Ability::Terminal`:終端機結束後主機就不列它,所以看列表就知道打不開,不必試。打不開的馬上結束或回錯誤,不等重播。`TerminalOpening::User` 只在使用者自己打開或要拿回來時用;中斷後自動重新打開用 `Automatic`,電腦上的人已經把大小拿回去時不會搶。大小是不是這台裝置決定的看 `Terminal::is_sized_here`,不是時照事件給的大小顯示。放掉或斷線後由主機還原原本的大小。主機沒有 `Capability::OtherTerminalSizes` 時 `resize` 與 `scroll` 照樣送,但沒有作用。已知限制:打開的那一刻程式正在輸出時,重播與等著的畫面沒有共同的序號,那一小段可能在歷史裡出現兩次。
- 其他來源的終端機輸出是程式的原始內容:較早的內容由使用端自己的終端機捲,開啟時的重播已經帶了歷史;只有程式在用全螢幕或滑鼠模式時才送 `Terminal::scroll`。
- 每個 ADE 的狀態與版本在 `ades.rs`,由 `Connection::ades` 讀,每次都重新問。有哪些 ADE 與順序照主機說的,不寫死;不認得的狀態是 `Unknown`,不當成沒有安裝。herdr 不能用的原因就是它的狀態。連著而主機沒有給能用的回應是 `HostBusy`;連線的問題是別的錯誤,等回應時連主機的 ping 都沒收到也算,因為斷線要沉默 45 秒才判定,比請求的期限久。
- 只有送訊息與啟動 Agent 會重送寫入:每則 `OutgoingMessage` 與每次 `AgentLaunch` 帶自己的識別碼,重送的內容完全相同。註記只在主機明確說沒有改時才再送。停止、強制結束、回答與其他寫入送出後結果不明就是 `OutcomeUnknown`,由使用者決定。
- 終端機的輸入、改變大小與捲動不等回應,只送給還開著的那個串流;主機不記得這條連線時丟掉,不送到重新開啟的終端機。關閉前先送完已經收下的輸入。
- 核准內容是不是全部只由主機判斷,以 `Approval::completeness` 交給使用端:主機說的四種、這個版本不認得的(`Unrecognized`)、主機會判斷但這一筆沒說(`NotStated`)、主機不會判斷(`HostTooOld`)分開,只有 `Complete` 的 `is_complete` 是真。client 不從文字推測,也不因此擋回答;要不要讓使用者直接允許由使用端決定;寫檔與套用修改只給路徑也算 `Complete`,使用端要提醒先到電腦上確認。畫面上的內容取自 `screen_details`,沒有它時才讀 `tool_input_json`。案例與主機、手機共用 `protocol/approval-completeness-cases.json`。
- 核准的選項與預覽、工具與模型的名稱、終端機結束的原因都用主機給的欄位,不解讀 Agent 的文字;主機沒給就是沒有。
- 小工具不論怎麼結束都從主機移除自己(`device.revoke_self`,有期限;連線已經放棄時另開一條):送出撤銷之後被中繼或主機拒絕就是已移除,只有確認不了時才請使用者手動移除。Unix 的 SIGTERM 與 SIGHUP、Windows 的關閉視窗與關機也會移除,但 Windows 只給幾秒,時間不夠就會留在主機的清單上。
- 小工具從隱藏讀取到結束都不回顯,結束時丟掉還沒讀的輸入,貼上的多行才不會流進 shell。

經中繼配對的裝置在憑證送出之前離開(取消、斷線、中繼斷線)時,即使剛被核准也會被主機撤銷,稽核記 `revoked`、`by: undelivered`(`service/src/relay/pairing_service.rs`)。主機服務重新啟動時,上次留下還沒核准的立刻收回;已核准的分不出憑證送出了沒有,從啟動起給 10 分鐘,期間連上過就留著,到期才撤銷(`ApprovalHub::withdraw_interrupted`)。「送出」是交給中繼連線;app 沒有回覆確認,之後才遺失的主機不會知道。
