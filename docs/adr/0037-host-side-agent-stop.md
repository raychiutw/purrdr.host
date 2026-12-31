# ADR-0037:停止由主機判斷,背景子代理經 ctrl+x ctrl+k 停掉

日期:2026-12-22
狀態:已決定(raychiutw/purrdr.host#429;實測於 Claude Code 2.1.355 + herdr 0.9.5,macOS)。

## 背景

app 的「停止」是直接送 Esc。Claude Code 主回合結束、只剩背景子代理時,herdr 仍回報 working,Esc 停不到任何東西。要分辨「主回合在跑」與「只剩背景子代理」得讀畫面,而 app 不讀畫面(purrdr.ios#1401)。

## 決策

- **新訊息 `agent.stop`(寫入類、帶 `expected_session`),能力旗標 `agent_stop`。** target 分 `turn` 與 `background`,結果是結構化代碼;app 不讀畫面。舊版 app 直接送 Esc 的路徑不變。
- **停主回合不順手停背景子代理。** 只剩背景子代理時回 `background_only` 與個數、一個鍵都不送,由 app 詢問使用者後再送 `background`。
- **判不出來就不送。** 找不到輸入框(對話框、全畫面面板),或 herdr 說 working 但畫面上沒有任何解釋,回 `unreadable`;app 可退回自己送 Esc。Agent 在等回覆時一律不送。
- **主回合的 Esc 只送一次**(閒置時連按兩次會打開回到先前訊息的選單);**`ctrl+x ctrl+k` 看到確認提示才送第二次**(提示約 3 秒失效)。
- **轉圈行只認狀態列的位置**:輸入框上方由下往上第一個頂格的行(略過空行、縮排行、排隊中的 `❯` 訊息)。
  歷史訊息裡以「·」開頭且含「…」的行不算主回合在跑。
- **停主回合與停全部只有 Claude Code。** Codex、Antigravity 回 `unsupported`,app 維持原本行為。只停一個則三種都可以(raychiutw/purrdr.host#579)。
- **只停一個背景 Agent(raychiutw/purrdr.host#549,能力旗標 `agent_stop_one`)也由主機操作 Agent 自己的介面。** `agent.background` 從對話紀錄列出還在跑的,
  每一個帶子 Agent 自己的識別碼;`agent.stop` 的 target `agent` 以它指定。不送訊息請 Agent 去停:要多花一輪,而且它不一定照做。
- **在詳細頁停,不在清單上停。** Claude Code 的 `/tasks` 清單裡,一個子 Agent 停了或結束,游標就落在下一個,讀完畫面再按鍵可能停到別的。
  詳細頁固定在同一個子 Agent 上,它結束後換成 `✔ Completed`,也沒有 `x to stop`。所以先打開詳細頁,標題與種類都對才按 `x`;標題要完整相符,被截斷的可能是另一個開頭相同的,不停。
- **分不出是哪一個就不給識別碼。** 畫面上只有名稱,沒有識別碼。同時有兩個同名的、名稱是空的或找不到種類時不給,也不停。
- **只停一個 workflow(能力旗標 `workflow_stop`)走同一條路**,target `workflow` 以啟動時的 run id 指定,對話紀錄把它換成名稱與 task id。只有 Claude Code。
  還在跑、而且沒有另一個同名的在跑時,`transcript.workflow_run.result` 才帶 `can_stop`;其他情形各有結果(已經結束是 `gone`,紀錄裡沒有它是 `unreadable`,另有 `ambiguous`、`unsupported`),不送鍵。
- **輸入框裡有使用者的字時不打 `/tasks`**(同 `agent.controls.switch`),回 `input_not_empty`;有面板開著時也不打,字會被面板收走。
- **一定關掉清單。** 做完按 Esc,只在認得出清單還開著時按。打開之後 app 斷線也照樣做完:清單留在畫面上時,之後送進去的字會被當成按鍵。
- **有沒有停掉以對話紀錄為準。** 畫面只看得到它不見了:可能是停掉、自己結束、名稱被截斷或捲到外面。紀錄沒說它結束就不回 `stopped` 或 `gone`。
  Codex 是例外:被強制結束過的 Codex 不會替子 Agent 的紀錄收尾,所以它那一段的畫面在好幾次讀取之間都沒變、也沒有在跑的狀態列時,就回 `gone`。
  寫回覆時狀態列會暫時不見,畫面還在變就不算停了。
- **在等自己開的背景工作的子 Agent 算還在跑**(raychiutw/purrdr.host#578)。2.1.358 起,子 Agent 這一輪做完、自己開的指令還沒跑完時,窗格那一列換成
  `waiting on 1 shell · <任務> · since 7:07 AM`,對話紀錄的通知仍寫 `completed`,差在說明是 `stopped with background work of its own still running`。
  停止全部停得掉它,連它開的指令一起結束。它不在 `/tasks` 清單上,所以列得出來但沒有識別碼,不能只停它。
  這時主回合可能已經結束、herdr 說閒著;紀錄可能是關掉之前留下的,所以閒著時畫面上也看得到才列。
  狀態由 `waiting_on` 表示,這種列畫面上沒有經過時間,`elapsed_seconds` 固定是 0;不認得 `waiting_on` 的舊 app 會顯示成 0 秒。
- **Codex 與 Antigravity 照識別碼停,不看名稱**(raychiutw/purrdr.host#579)。Codex 的 `/subagents` 清單每一列都有對話的識別碼;
  Antigravity 的清單只有名稱,但詳細頁有,同名的就一個一個打開看。所以這兩種沒有分不出來的情形。
- **Codex 做完一定切回原本的那一段。** 停一個要先切到它的對話,而那裡不收使用者的訊息;留在那裡,之後從 app 送的訊息都進不去。
  狀態列寫的是原本那一段,或 `/subagents` 標 `(current)` 的是它,才算切回。那個子 Agent 正在等核准時兩個都看不到,這時不按任何鍵,回報畫面可能還留在那裡。
  試兩次都切不回去就回 `is_left_on_agent`,請使用者到終端機切回。
- **Codex 留下的背景指令如實回報。** 按 Esc 只中斷那一個子 Agent 的這一輪,它開的指令繼續跑,所以 `leaves_shells` 是 true。
  停掉後從它那一段的畫面讀出還剩幾個,放在 `background_shells`;看不出來就不給,不當成零。Antigravity 的指令會跟著停。
- **Codex 比 0.173.0 舊的不列也不停**,看的是對話紀錄開頭的版本。認不得這兩種的畫面時回 `unsupported`,一個鍵都不送。
- **閒著時照樣列出來。** 主回合結束、背景的還在跑時,herdr 對這兩種都說閒著。Antigravity 的清單就在主畫面上,拿來去掉關掉之前留下的紀錄;
  Codex 的主畫面看不到,所以 Codex 被強制結束過的話,當時還在跑的會一直列著,要停它時才回 `gone`。
- 使用者直接在電腦上打字時主機擋不住。讀畫面到按 `x` 之間有很短的空檔,這時關掉清單,`x` 會留在輸入框裡。
  Codex 是讀畫面到按 Esc 之間:這時切回主對話,中斷的會是主回合。

## 實測依據

- 主回合在跑:頁尾有 `esc to interrupt`,輸入框上方有 `…` 的 spinner 行;只剩背景子代理時是 `✻ Waiting for 1 background agent to finish`、頁尾 `↓ to manage`,沒有 `esc to interrupt`。
- 主回合與背景子代理都在跑時,Esc 只中斷主回合,背景子代理繼續。
- 第一次 `ctrl+x ctrl+k` 顯示 `ctrl+x ctrl+k again to stop background agents`;第二次停掉,列變成 `◯ … stopped · 48s · …`,之後 Claude 自己開一個很短的新回合回報。
- **背景指令(run_in_background 的 shell)停不掉**:沒有確認提示(只顯示 `No background agents running`),`sleep` 行程仍在。結果以 `background_shells` 如實回報,app 不得顯示「全部已停止」。

只停一個(2026-12-30,macOS,獨立開的 Agent,沒有經過 herdr):

| Agent | 能不能只停一個 | 做法 | 主機 |
|---|---|---|---|
| Claude Code 2.1.358 | 可以 | `/tasks` 選一個,`enter` 打開詳細頁,`x` 停掉。其他子 Agent 與主回合照常;主回合在跑時也能打開 | 支援 |
| Codex 0.173.0 | 可以,但不完整 | `/subagents` 切到那一個再按 Esc,中斷它這一輪;它開的背景指令還在跑。指令中心(`/agents`)的 `x` 停的是整個工作 | 支援(#579) |
| Antigravity 1.6.5 | 可以 | 輸入框按 `↓` 選一個,`enter` 打開有識別碼的詳細頁,`shift+k` 停掉;輸入框的字還在 | 支援(#579) |

- 輸入框下方的窗格也能選一個按 `x`,沒有採用:列上顯示的是目前進度,不是名稱,認不出是哪一個。
- 清單有兩種版面。全螢幕版面以 `▔` 開始、佔到畫面底,看不到輸入框;傳統版面(`tui: default`)以 `─` 開始,下面仍有空的輸入框,主回合在跑時頁尾的 `esc to interrupt` 會不見。按鍵與詳細頁相同,Esc 只關掉清單,不中斷主回合。
- 停掉時主對話紀錄馬上多一筆 `<task-id>…</task-id>`、`<status>killed</status>`,Claude 自己開一個很短的新回合回報。

Codex 與 Antigravity 只停一個(2026-12-30,Codex 0.173.0、Antigravity 1.6.5,macOS;隔離的 HOME、本機的假模型伺服器與另外開的 herdr 0.9.5):

- Codex 主對話的 rollout 有 `SubAgentActivity`,帶子 Agent 的對話識別碼與路徑;有沒有在跑看它自己的 rollout 最後一筆是 `task_started`、`task_complete` 還是 `turn_aborted`。
- Codex 主回合正在等子 Agent 時也打得開 `/subagents`,停掉其中一個後主回合繼續等。已經做完的子 Agent 按 Esc 沒有作用。
- Codex 被強制結束時,子 Agent 的 rollout 沒有結尾;接續之後清單上還有它,但沒有在跑。
- Antigravity 在 `brain/<主對話>/.system_generated/subagents/` 列出子 Agent,其中的 `state` 停掉後仍是 `SUBAGENT_STATE_ALIVE`,不能用。
  停掉與做完都會在主對話的 `messages/` 多一則系統訊息;再交代它事情時,它自己的 `messages/` 多一則,就又開始跑。
- Antigravity 的畫面矮時,詳細頁打開會停在最下面,看不到識別碼。herdr 的 `pane.send_keys` 不收 `ctrl+home` 與 `pageup`,所以照畫面上的行數按 `up`。
- Antigravity 的子 Agent 在詳細頁開著時做完,會變成 `● done`,`shift+k kill` 的提示還在,所以按之前先看是不是 `running`。

在等自己開的背景工作(2026-12-30,Claude Code 2.1.358,macOS;隔離的 HOME 與本機的假模型伺服器,沒有經過 herdr):

- 三個子 Agent,兩個在等指令、一個在跑:`ctrl+x ctrl+k` 兩次後三個都是 `stopped`,它們開的 `sleep` 也不見了,各多一筆 `<status>killed</status>`。
- 全部都在等指令、主回合已經結束時也一樣停得掉。頁尾的 `N background tasks` 不含在等的子 Agent。
- 指令跑完後子 Agent 自己接著做,做完再通知一次(同一個 `task-id`,說明不同)。
- 畫面窄時任務截成 `…`,和經過時間之間只剩一個空白;有還沒交給它的訊息時 tokens 後面多 `· 1 queued`。這兩種原本也看不懂。

只停一個 workflow(2026-12-31,Claude Code 2.1.358,macOS;隔離的 HOME 與本機的假模型伺服器,沒有經過 herdr):

- 執行中的 workflow 也在 `/tasks`,`enter` 打開詳細頁後 `x` 只停它:另一個 workflow、背景指令與主回合照常,紀錄多一筆同一個 `task-id` 的 `<status>killed</status>`。清單上只有名稱,所以同名的有兩個在跑時不提供。
- 詳細頁和子 Agent 的不同:停了之後留在原頁,說明那一行最後寫 `stopped`(自己做完是 `done`),Esc 先回清單、再按一次才關掉;背景工作只有它一個時 `/tasks` 直接打開它。
- 傳統版面在主回合閒著時,清單下面沒有輸入框,上緣是 `─`。
- 主 Agent 自己以 TaskStop 停掉背景指令或 workflow 時沒有結束通知(停掉子 Agent 時有),只有那次呼叫的結果(`Successfully stopped task: …`,帶 `task_id`)。
- 執行中的紀錄只有 `journal.jsonl` 與執行時存下的腳本,結束才寫 `workflows/<run id>.json`。宣告了哪些階段只看得到腳本的 `meta`,所以階段總數從那裡讀,只接受單純的值。
- Codex 與 Antigravity 沒有 workflow。

## 後果

- 判讀依賴 Claude Code 的畫面字樣,改版可能變成 `unreadable` 或 `not_stopped`(都不會誤送第二個鍵),並記一筆判讀診斷。
- 停掉的子代理列在 `pane.screen_state` 的 `agents_pane` 回 `failed`(先前整個窗格是 `unknown`)。
