# Pane 終端機的 headless model 與重播

app 的終端機畫面在重連、換 Pane、被 iOS 切斷背景連線後是空的:`pane.terminal.open` 之後 herdr 只送「目前畫面」的 `terminal.frame`,看不到之前的內容(raychiutw/purrdr.host#202,父票 raychiutw/purrdr.ios#889)。主機服務替 Pane 保留一份終端機狀態，app 重連時一次取回。

## 決策

- **每個 Pane 一份 headless terminal model**:用 `alacritty_terminal`(Apache-2.0，`default-features = false`)的 `Term` 吃 herdr `terminal.frame` 的 ANSI bytes，捲出畫面的行保留最近 **10,000 行**(超過丟最舊的)，**只存記憶體**,不落地。這與 ADR-0012 的「畫面不落地」一致;`alacritty_terminal` 是主機服務內的程式庫，不新增子行程，也沒有放寬 `no_command_execution`。
- **model 的生命週期**:第一則畫面更新到達時以 `target`(開串流時的 pane id 或 terminal id)為 key 建立;**跟著 Pane，不跟著 app 連線**(斷線重連仍在，這是重播存在的理由);herdr 回報 `terminal <id> exited` 時釋放。detached、被接管等原因 Pane 還活著，保留。同時最多 16 份，超過時丟棄最久沒收到畫面的。
- **重播請求 `pane.terminal.replay`**(`welcome.features` 的 `terminal_replay`):不經 herdr，只讀主機記憶體，唯讀裝置也可用。主機服務把歷史行、畫面各列(帶 SGR 顏色與樣式)、輸入模式(滑鼠 click／drag／motion、utf8／SGR 編碼、focus、bracketed paste、application cursor／keypad、alternate scroll)與游標重組成一段 ANSI bytes，分成 **64 KiB** 一塊的 `pane.terminal.replay.chunk`,最後以 `pane.terminal.replay.end` 當結束標記;`end` 另以結構化欄位回報游標與模式。app 把分塊依序餵進格數等於 `width`／`height` 的新 terminal 即還原。沒有 model 的 target 回 `invalid_message`。
- **協定只增不改**:新訊息種類，沒有新增 app 會送的 required 欄位(`protocol/compat/` 的凍結檔不動)。

## 已知限制(以 herdr 0.9.5 的實測 frame 為準)

- **herdr 的 frame 不是 PTY 輸出**:是 viewport 的 cell 差異，以游標定位重畫，**不含任何換行**,也不帶程式開的滑鼠與輸入模式。所以:
  - 歷史靠比對更新前後的畫面、偵測「整個畫面往上捲了 k 列」來補;重疊至少要有一列有字，免得清畫面被當成捲動。alternate screen 沒有歷史。
  - **兩個畫面更新之間捲過一整個畫面以上時，中間的行 herdr 沒送，歷史有缺口，無法補回**(herdr 會合併連發的更新，`cat` 大檔時最明顯)。要補需要別的來源(例如 `pane.read` 的 scrollback)，另案處理。
  - 模式欄位只反映 frame 裡實際出現的序列，目前 herdr 不送，所以通常是預設值。
- model 只在「有人開著終端機串流」時收到畫面;沒有串流的期間沒有紀錄。同一個 Pane 以 pane id 與 terminal id 開會是兩份 model。
- 完整重繪(`full`)開頭的 `ESC[2J` 會被換成逐列清除:alacritty 的清除畫面會把目前畫面推進歷史。
- 多條串流同時餵同一個 target(例如觀察者與控制者)時畫面更新交錯，model 可能短暫不一致，下一個完整重繪會修正。

## Consequences

- 主機記憶體多一份每個 Pane 最壞約「10,000 行 × 欄數」個 cell 的歷史(欄數 80 時約 20 MB),上限 16 份。
- 新依賴 `alacritty_terminal`(連帶 `vte`、`polling`、`parking_lot` 等)，Windows、Linux、macOS 都能編譯;它的 tty 模組不會被用到。
- 後續票(raychiutw/purrdr.host#208、#209)依賴 `terminal_model.rs` 的 `TerminalModels`(`feed`／`release`／`replay`)與 `pane.terminal.replay` 協定。
