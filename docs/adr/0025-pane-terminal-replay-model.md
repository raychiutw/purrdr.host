# Pane 終端機的 headless model 與重播

app 的終端機畫面在重連、換 Pane、被 iOS 切斷背景連線後是空的:`pane.terminal.open` 之後 herdr 只送「目前畫面」的 `terminal.frame`,看不到之前的內容(raychiutw/purrdr.host#202,父票 raychiutw/purrdr.ios#889)。主機服務替 Pane 保留一份終端機狀態，app 重連時一次取回。

## 決策

- **每個 Pane 一份 headless terminal model**:用 `alacritty_terminal`(Apache-2.0，`default-features = false`)的 `Term` 吃 herdr `terminal.frame` 的 ANSI bytes，捲出畫面的行保留最近 **10,000 行**(超過丟最舊的;寬的 Pane 另受每份 **20 MiB** 的預算限制，見下)，**只存記憶體**,不落地。這與 ADR-0012 的「畫面不落地」一致;`alacritty_terminal` 是主機服務內的程式庫，不新增子行程，也沒有放寬 `no_command_execution`。
- **model 的生命週期(2026-12-05 更新，raychiutw/purrdr.host#202)**:**沒有人開終端機串流時也維護**。herdr 的畫面只經 `terminal session observe|control` 子行程送出，所以主機服務替每個 Pane 常駐一條唯讀的 `herdr terminal session observe <pane> --cols <欄> --rows <列>`(**常駐觀察者**,`resident_models.rs`),以 pane id 為 key。
  - **何時補起、收掉**:掛在 Agent 觀察者既有的 pane 訂閱上(`herdr_state.rs`):訂閱上與 pane 增減而重新訂閱時，以那次的 snapshot 對帳 —— 新的 Pane 建空 model 並開觀察者(第一則畫面前就能重播)，消失的 Pane 收掉觀察者並釋放 model，已結束的觀察者重開;既有的定時比對發現 pane 格數變了時也對帳。**不新增對 herdr 的輪詢**。需要 Agent 觀察者(正式執行)。
  - **格數**:取 snapshot `layouts[].panes[].rect`(沒有時欄數 80、列數 `scroll.viewport_rows`),超過協定上限的夾進 500×200。實測 herdr 0.9.5:observe 收到的是**自己要求格數**的畫面(從左上角裁切),不會改 pane 的大小，也只在開始時送一次完整重繪;control 結束後 pane 回到 rect 的格數。
  - 觀察者因 herdr 沒跑、斷線等結束時退避(1 秒起、加倍、最多 60 秒)後重開;herdr 回報 `terminal <id> exited` 時釋放 model、不再重開。app 開的串流收到 `exited` 也釋放。detached、被接管等原因 Pane 還活著，保留。
  - **與 app 的串流並存**:串流開著時(`StreamGuard` 計數)以串流的畫面為準，常駐觀察者的畫面丟棄;串流全部結束後，model 停在串流的格數與內容，常駐觀察者的差異更新對不上，**要等完整重繪**:收到這種差異更新時重開觀察者(開始時必送完整重繪)。以 terminal id 開的串流照舊在第一則畫面時建自己的 model。**Pane 關閉時一併釋放(#202)**:每次對帳(訂閱上、pane 增減、格數變)都以 snapshot 裡所有 pane 的 pane id 與 terminal id 為「還活著的 target」,不在其中、也沒有串流開著的 model 全部釋放——包括用 terminal id 開的串流、排不上觀察者的 Pane 的串流所建的 model(串流 detach 後 Pane 才關,沒有別人會釋放它們,會一直佔著 16 個名額之一)。還有串流開著的先留著(剛開的 Pane 可能還沒進 snapshot),串流結束後下一次對帳再收。
  - **上限 16 份，滿了拒絕新增、不淘汰**(原本淘汰最久沒收到畫面的;常駐後淘汰會讓 model 在對帳時來回重建)。沒排上的 Pane(依 pane id 排序)沒有觀察者、app 開串流也不建 model,重播回 `invalid_message`;有 Pane 關掉空出名額時，下次對帳補上。
- **記憶體預算**:每份 model 的歷史行數為 `min(10,000, 20 MiB ÷ (欄數 × cell 大小))`,建立與改格數時套用(變寬時丟最舊的行)。macOS arm64 上 cell 是 24 bytes:80 欄維持 10,000 行，500 欄約 1,747 行;16 份最多約 320 MiB。
- **重播請求 `pane.terminal.replay`**(`welcome.features` 的 `terminal_replay`):不經 herdr，只讀主機記憶體，唯讀裝置也可用。主機服務把歷史行、畫面各列(帶 SGR 顏色與樣式)、輸入模式(滑鼠 click／drag／motion、utf8／SGR 編碼、focus、bracketed paste、application cursor／keypad、alternate scroll)與游標重組成一段 ANSI bytes，分成 **64 KiB** 一塊的 `pane.terminal.replay.chunk`,最後以 `pane.terminal.replay.end` 當結束標記;`end` 另以結構化欄位回報游標與模式。app 把分塊依序餵進格數等於 `width`／`height` 的新 terminal 即還原。沒有 model 的 target 回 `invalid_message`。
- **協定只增不改**:新訊息種類，沒有新增 app 會送的 required 欄位(`protocol/compat/` 的凍結檔不動)。
- **輸入模式的推送(2026-12-06,raychiutw/purrdr.host#209)只做登入 Shell**:登入 Shell 的 model 吃 PTY 原始輸出(#208)，程式設定的 DECCKM、application keypad、Kitty 鍵盤旗標(`CSI > 旗標 u` push、`CSI < u` pop、`CSI = … u`;alacritty 的 `kitty_keyboard` 打開)、bracketed paste、滑鼠、focus、alternate scroll 與 alternate screen 都解析得到。每次讀到輸出後與上次推過的比，**有變才**送 `shell.input_modes`(`welcome.features` 的 `shell_input_modes`)，排在造成變動的 `shell.output` 之後、在同一個臨界區;attach 時的目前模式在重播裡(`pane.terminal.replay.end` 多一個選填的 `kitty_keyboard_flags`，分塊 bytes 也以 `CSI > 旗標 u` 還原)。
  - **herdr Pane 不做，因為拿不到**。實測(herdr 0.9.5，隔離的 `--session purrdr-test-209`):在 Pane 裡 `printf` 出 `ESC[?1h`、`ESC[>1u`、`ESC[?2004h`、`ESC[?1000h`、`ESC[?1006h`、`ESC =`、`ESC[?1049h`，以及執行 `vi`,`terminal session observe` 與 `control` 收到的 frame 裡唯一的 DEC 私有模式序列是 herdr 自己的 `?2026`(synchronized update)與 `?25`(游標顯示);alternate screen 也只是重畫 cell。stdout 除了 `terminal.frame` 只有 `terminal.closed`，`pane get`、`api snapshot` 與 `api schema --json` 也沒有任何輸入模式欄位。猜測(例如看前景程式名稱)不可靠，不做。
  - 所以 Pane 終端機的重播模式欄位維持「通常是預設值」，`kitty_keyboard_flags` 一律 0。要支援需要 herdr 在協定裡提供 Pane 的模式(另案向 herdr 提)。

## 已知限制(以 herdr 0.9.5 的實測 frame 為準)

- **herdr 的 frame 不是 PTY 輸出**:是 viewport 的 cell 差異，以游標定位重畫，**不含任何換行**,也不帶程式開的滑鼠與輸入模式。所以:
  - 歷史靠比對更新前後的畫面、偵測「整個畫面往上捲了 k 列」來補;重疊至少要有一列有字，免得清畫面被當成捲動。alternate screen 沒有歷史。
  - **兩個畫面更新之間捲過一整個畫面以上時，中間的行 herdr 沒送，歷史有缺口，無法補回**(herdr 會合併連發的更新，`cat` 大檔時最明顯)。要補需要別的來源(例如 `pane.read` 的 scrollback)，另案處理。
  - 模式欄位只反映 frame 裡實際出現的序列，目前 herdr 不送，所以通常是預設值(#209 實測確認，見上)。
- 登入 Shell 的 Kitty 鍵盤旗標，主畫面與 alternate screen 各有一個堆疊;重播只還原目前畫面堆疊的最上層，另一個畫面的與堆疊裡較深的項目不還原(程式 pop 時會回到 0 而非原本的值)。
- ~~model 只在「有人開著終端機串流」時收到畫面~~(2026-12-05 起由常駐觀察者補上)。同一個 Pane 以 pane id 與 terminal id 開仍是兩份 model(terminal id 那份只在串流期間更新)。
- 常駐觀察者的格數來自 snapshot,只在訂閱對帳與定時比對(Agent 觀察者的檢查週期，預設 30 秒)時更新:版面改了到下次比對之間，觀察者收到的是舊格數的裁切畫面。
- 沒有 Agent 觀察者(例如測試或沒有家目錄的執行方式)時沒有常駐觀察者，行為與 2026-12-05 前相同。
- 完整重繪(`full`)開頭的 `ESC[2J` 會被換成逐列清除:alacritty 的清除畫面會把目前畫面推進歷史。
- 多條串流同時餵同一個 target(例如觀察者與控制者)時畫面更新交錯，model 可能短暫不一致，下一個完整重繪會修正。

## Consequences

- 主機記憶體每個 Pane 的歷史最多約 20 MiB,上限 16 份(約 320 MiB)。
- 每個 Pane(最多 16 個)多一個常駐的 `herdr terminal session observe` 子行程;仍是 ADR-0010 允許的唯一 herdr CLI(`terminal session`),而且唯讀。
- 新依賴 `alacritty_terminal`(連帶 `vte`、`polling`、`parking_lot` 等)，Windows、Linux、macOS 都能編譯;它的 tty 模組不會被用到。
- 後續票(raychiutw/purrdr.host#208、#209)依賴 `terminal_model.rs` 的 `TerminalModels`(`feed`／`ensure`／`feed_resident`／`attach_stream`／`release`／`replay`)與 `pane.terminal.replay` 協定。
