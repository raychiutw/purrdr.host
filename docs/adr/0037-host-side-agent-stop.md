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
- **只有 Claude Code。** Codex、Antigravity 回 `unsupported`,app 維持原本行為。
- **只停一個背景子代理(raychiutw/purrdr.host#549,能力旗標 `agent_stop_one`)也由主機操作 Agent 自己的介面。** `agent.background` 從對話紀錄列出還在跑的,
  每一個帶子代理自己的識別碼;`agent.stop` 的 target `agent` 以它指定。不送訊息請 Agent 去停:要多花一輪,而且它不一定照做。
- **在詳細頁停,不在清單上停。** Claude Code 的 `/tasks` 清單裡,一個子代理停了或結束,游標就落在下一個,讀完畫面再按鍵可能停到別的。
  詳細頁固定在同一個子代理上,它結束後換成 `✔ Completed`,也沒有 `x to stop`。所以先打開詳細頁,標題與種類都對才按 `x`。
- **分不出是哪一個就不給識別碼。** 畫面上只有名稱,沒有識別碼。同時有兩個同名的、名稱是空的或找不到種類時不給,也不停。
- **輸入框裡有使用者的字時不打 `/tasks`**(同 `agent.controls.switch`),回 `input_not_empty`;有面板開著時也不打,字會被面板收走。
- **一定關掉清單。** 做完按 Esc,只在認得出清單還開著時按。打開之後 app 斷線也照樣做完:清單留在畫面上時,之後送進去的字會被當成按鍵。
- **有沒有停掉以對話紀錄為準。** 畫面只看得到它不見了:可能是停掉、自己結束、名稱被截斷或捲到外面。紀錄沒說它結束就不回 `stopped` 或 `gone`。
- **在等自己開的背景工作的子代理算還在跑**(raychiutw/purrdr.host#578)。2.1.358 起,子代理這一輪做完、自己開的指令還沒跑完時,窗格那一列換成
  `waiting on 1 shell · <任務> · since 7:07 AM`,對話紀錄的通知仍寫 `completed`,差在說明是 `stopped with background work of its own still running`。
  停止全部停得掉它,連它開的指令一起結束。它不在 `/tasks` 清單上,所以列得出來但沒有識別碼,不能只停它。
  這時主回合可能已經結束、herdr 說閒著;紀錄可能是關掉之前留下的,所以閒著時畫面上也看得到才列。
  狀態由 `waiting_on` 表示,這種列畫面上沒有經過時間,`elapsed_seconds` 固定是 0;不認得 `waiting_on` 的舊 app 會顯示成 0 秒。
- 使用者直接在電腦上打字時主機擋不住。讀畫面到按 `x` 之間有很短的空檔,這時關掉清單,`x` 會留在輸入框裡。

## 實測依據

- 主回合在跑:頁尾有 `esc to interrupt`,輸入框上方有 `…` 的 spinner 行;只剩背景子代理時是 `✻ Waiting for 1 background agent to finish`、頁尾 `↓ to manage`,沒有 `esc to interrupt`。
- 主回合與背景子代理都在跑時,Esc 只中斷主回合,背景子代理繼續。
- 第一次 `ctrl+x ctrl+k` 顯示 `ctrl+x ctrl+k again to stop background agents`;第二次停掉,列變成 `◯ … stopped · 48s · …`,之後 Claude 自己開一個很短的新回合回報。
- **背景指令(run_in_background 的 shell)停不掉**:沒有確認提示(只顯示 `No background agents running`),`sleep` 行程仍在。結果以 `background_shells` 如實回報,app 不得顯示「全部已停止」。

只停一個(2026-12-30,macOS,獨立開的 Agent,沒有經過 herdr):

| Agent | 能不能只停一個 | 做法 | 主機 |
|---|---|---|---|
| Claude Code 2.1.358 | 可以 | `/tasks` 選一個,`enter` 打開詳細頁,`x` 停掉。其他子代理與主回合照常;主回合在跑時也能打開 | 支援 |
| Codex 0.173.0 | 可以,但不完整 | `/subagents` 切到那一個再按 Esc,中斷它這一輪;它開的背景指令還在跑。指令中心(`/agents`)的 `x` 停的是整個工作 | 回 `unsupported` |
| Antigravity 1.6.5 | 可以 | 輸入框按 `↓` 選一個,`enter` 打開有識別碼的詳細頁,`shift+k` 停掉;輸入框的字還在 | 回 `unsupported` |

- 輸入框下方的窗格也能選一個按 `x`,沒有採用:列上顯示的是目前進度,不是名稱,認不出是哪一個。
- 清單有兩種版面。全螢幕版面以 `▔` 開始、佔到畫面底,看不到輸入框;傳統版面(`tui: default`)以 `─` 開始,下面仍有空的輸入框,主回合在跑時頁尾的 `esc to interrupt` 會不見。按鍵與詳細頁相同,Esc 只關掉清單,不中斷主回合。
- 停掉時主對話紀錄馬上多一筆 `<task-id>…</task-id>`、`<status>killed</status>`,Claude 自己開一個很短的新回合回報。
- Codex 與 Antigravity 沒有接上,是因為主機還沒有列出它們的背景子代理;要做時從上面的做法開始。

在等自己開的背景工作(2026-12-30,Claude Code 2.1.358,macOS;隔離的 HOME 與本機的假模型伺服器,沒有經過 herdr):

- 三個子代理,兩個在等指令、一個在跑:`ctrl+x ctrl+k` 兩次後三個都是 `stopped`,它們開的 `sleep` 也不見了,各多一筆 `<status>killed</status>`。
- 全部都在等指令、主回合已經結束時也一樣停得掉。頁尾的 `N background tasks` 不含在等的子代理。
- 指令跑完後子代理自己接著做,做完再通知一次(同一個 `task-id`,說明不同)。
- 畫面窄時任務截成 `…`,和經過時間之間只剩一個空白;有還沒交給它的訊息時 tokens 後面多 `· 1 queued`。這兩種原本也看不懂。

## 後果

- 判讀依賴 Claude Code 的畫面字樣,改版可能變成 `unreadable` 或 `not_stopped`(都不會誤送第二個鍵),並記一筆判讀診斷。
- 停掉的子代理列在 `pane.screen_state` 的 `agents_pane` 回 `failed`(先前整個窗格是 `unknown`)。
