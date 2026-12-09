# ADR-0031:主機檔案管理的範圍與寫入權限

日期:2026-12-08
狀態:已決定,已全部實作(purrdr.host#297–#303,`file_management` 旗標已宣告)(上層 spec 為 raychiutw/purrdr.host#295;app 端的同意與降級見 purrdr.ios 的對應 ADR,以 `purrdr.ios#ADR-編號` 互引,上層 spec 為 raychiutw/purrdr.ios#1131)。

## 背景

purrdr.ios 要讓使用者在手機上像 SSH/SFTP 一樣管理主機檔案(瀏覽、下載、上傳、刪除、重新命名、新增資料夾、移動、複製、編輯文字檔),但不必開 SSH。主機服務原本只有三種跟檔案有關的能力:**主機取檔**(`file.stat`／`file.read`,只限 Agent 碰過的路徑)、**上傳**(`file.upload.*`、`folder.upload.*`)、**列資料夾**(`directory.list`,任意絕對路徑,不給內容)。沒有一個由主機端決定、手機無法擴大的「範圍」,`directory.list` 能列任意路徑也不適合當成「管理」的範圍。風險在於中繼模式下裝置權杖外流,等於可以存取範圍內的全部檔案,所以範圍必須只能在主機上設定。

## 決策

- **範圍是「允許的根目錄」**:預設只有使用者家目錄(Windows 為使用者資料夾),預設值在讀取時計算,沒有設定檔等於預設。設定檔是主機服務資料夾的 `file-roots.json`(原子寫入)。**只能在主機上**以 `purrdr file-roots list|add|remove` 增減,**協定裡沒有任何訊息能改根目錄**(手機被盜時別人不能擴大範圍);`files.roots` 只唯讀回清單與一行可拷貝的設定指令範例。設定檔讀不懂時 fail closed(沒有任何根目錄)。
- **排除清單沿用主機取檔的同一份**(`x-excluded-file-locations`、`host_files::is_excluded`)與主機服務資料夾:命中的項目從列表消失、不可讀寫,**對外與「不存在」同碼**(`files_not_found`),不洩漏排除項目存在。根目錄本身落在排除清單內時,設定指令拒絕。
- **單一入口 `file_scope::FileScope`**:所有 `files.*` 處理(#298–#302)的路徑都先經它:文字正規化(折掉 `.`／`..`)→ 找最深的既有祖先並解析 symlink(Windows 含 junction、8.3 短名)→ 比對根目錄(`files_out_of_scope`)→ 排除清單(`files_not_found`)。之後的操作一律用解析後的實際路徑,不用請求的寫法。**開檔後再核對一次**(`open_file`／`verify_handle`):以 handle 的實際路徑重做比對,檢查與開檔之間被換成 symlink 也讀不到外面。Windows 路徑比對不分大小寫。不存在的尾段(mkdir、rename、新增檔案)接在解析後的祖先上再比對。
- **版本是不透明字串,有兩種、互不比對**:
  - **下載版本**(`files.download`、`files.list` 的項目)由「檔案大小-修改時間奈秒」組成(例如 `5-1733650000123456789`);下載每塊帶它,中途被改回 `files_version_mismatch`。便宜(只看 metadata),但只擋「下載中途被改」。
  - **文字檔版本**(`files.text.read`／`write`)是**文字內容的 SHA-256**(十六進位);寫入帶它做 compare-and-swap,內容沒變就算同版本(只改修改時間不會誤判衝突),內容變了就回 `files_version_mismatch` 與目前版本。
  - 兩者是不同種類的字串,**app 不可拿一種去對另一種**(同一個檔案兩種版本的值不同,也不保證格式);app 只把收到的版本原樣帶回它來源的那種訊息。
  - 主機端不保留下載狀態(每塊獨立檢查範圍與開檔),所以取消不留殘餘工作。
- **批次動作**(delete、move、copy)每個項目各自回報成功或失敗與錯誤碼,某項失敗不影響其他項。重新命名、移動、複製遇到同名一律拒絕(`files_already_exists`),上傳維持自動改名、永不覆寫。刪除永久,`dry_run` 回「N 個檔案、M 個資料夾」給 app 做二次確認。
- **寫入類標 `x-write`**:delete、rename、mkdir、move、copy、text.write(`dry_run` 也算);唯讀裝置只能 roots、list、download、text.read。
- **稽核**:`audit.log` 新增 `files_action`(裝置、動作、路徑與目的路徑、結果、時間,不記內容,批次每項一筆)與 `file_roots`(主機上增減根目錄,沒有裝置)。沿用既有輪替與格式。
- **功能旗標**:`welcome.features` 的 `file_management` 在 `files.*` 全部可用後(#303)宣告,主機服務一律宣告;不提高全域最低版本。沒有旗標的主機服務(舊版)不認得 `files.*`,app 自行降級。沒有任何情境會讓已宣告旗標的主機服務關掉整個 files 功能(開關在 app 端),所以 `files_unsupported` 保留在協定的錯誤碼列舉(只增不改),但主機服務目前不會回它。舊版 app(`hello.app_version` 比 0.56.0 舊或沒帶)的 `files_*` 錯誤碼照既有規則降成 `internal_error`。SSH 橋接、HTTPS(WSS)與中繼三種連線都走同一條連線處理(`connection::serve`),行為一致。
- **主機端單檔硬上限**(1 GiB)只為避免被當成無限讀取工具;app 的額度規則(直連 200 MiB、中繼 10／50 MiB)由 app 判斷。單一訊息受中繼 64 MiB 上限,下載以 1 MiB 分塊。

## 為什麼預設關由 app 端負責

主機服務只負責範圍與稽核:每台主機的開關、第一次開啟的同意與降級畫面是 app 端的使用者決定(`purrdr.ios#ADR-編號`),主機端不存開關。主機服務只要 `files.*` 可用,就只在允許根目錄內動作。

## 不做什麼

- **不做垃圾桶或復原刪除**:行為單純可預期,刪除前由 app 以 `dry_run` 的統計請使用者確認兩次。
- **不做合併衝突**:文字檔寫入版本不符就拒絕並回目前版本,不嘗試三方合併。
- 不做跨主機搬移與複製、壓縮、chmod／擁有者、檔案監看與推送。
- 不調整主機取檔與 `directory.list` 既有的範圍規則(舊版 app 照常可用)。

## 後果

- 手機端永遠不能擴大範圍;使用者要在主機上(或 SSH 進主機)執行指令。
- 範圍判斷集中一處,後續票只能透過 `FileScope` 碰檔案,不另寫路徑檢查。
- 符號連結指到根目錄外的一律拒絕,即使使用者本意想連過去(要的話把目標資料夾加成另一個根目錄)。
