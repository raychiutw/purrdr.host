# ADR-0045:中繼 client 以系統的 `ssh` 連線,主機金鑰先確認再登入

日期:2026-12-28
狀態:已決定(raychiutw/purrdr.host#506,規格 #500)。只影響中繼 client;手機 App 的 SSH 不變。

## 背景

中繼 client 要能以 SSH 加入並連上主機,而且和使用者在終端機打 `ssh` 時一樣:同一份設定、金鑰、agent、跳板機。登入之後做的事和「這台電腦」相同:執行主機服務的 `ssh-pair` 換權杖,再以 `bridge` 接到主機服務(purrdr.ios#ADR-0018)。

沒有終端機可以問問題,所以密碼、金鑰的密語與「要不要信任這台主機」都不能交給 `ssh` 自己問。

## 決策

### 執行 `ssh`

- 直接執行系統的 `ssh`,不經本機的 shell。目的地只收主機別名或 `user@host` 加 `-p <埠>`,只允許名稱會用到的字元,不能以 `-` 開頭,並放在 `--` 後面。
- 其餘照使用者的 `ssh` 設定,只蓋掉這些:不問問題(`BatchMode`)、沒有 TTY、不轉送 agent、X11、埠與通道、不執行 `LocalCommand` 與 `RemoteCommand`、不共用別條連線(`ControlPath=none`;共用時不會重新核對主機金鑰,也可能留下背景程序)、不更新使用者的 `known_hosts`(`UpdateHostKeys=no`、`CheckHostIP=no`)、不以 DNS 紀錄或「本機」略過核對。
- 命令列的選項只用在目的地,不用在跳板機(`ssh_config(5)` 的 `ProxyJump`)。跳板機照使用者的設定,它的主機金鑰要先在終端機確認過。
- 遠端指令是固定的字串;裝置名稱與權杖只走標準輸入。先執行 `uname` 分辨作業系統:回得出 Unix 的名稱就用 `"$HOME"/'.purrdr/…'`,其他的當成 Windows,用 `powershell.exe -EncodedCommand`,它在 cmd、PowerShell 與 Git Bash 都原樣執行。結果和憑證一起存。
- 安裝主機服務也是固定的指令:正式 Release 的一行安裝腳本,只多一個檢查過的版本號。這種指令會很久沒有輸出,另外開 `ServerAliveInterval` 才看得出斷線;結果以主機的實際狀態為準。
- 登入 shell 在回答之前印的文字最多略過 64 KiB。

### 主機金鑰

1. **先看使用者的紀錄**:照使用者的設定連線,`StrictHostKeyChecking=ask` 加 `BatchMode=yes`,沒見過的金鑰一律當成回答「不要」,在登入之前結束。指紋從 `ssh` 自己的紀錄(`LogLevel=DEBUG1`)的 `Server host key` 讀出。見過就登入,之後也一直照使用者的紀錄。
2. **使用者的紀錄沒有,再看 Purrdr 自己的檔案**,位置由呼叫端指定。也沒有才交出指紋。
3. **使用者確認之後才記**:再連一次拿完整的金鑰,`StrictHostKeyChecking=accept-new` 寫進空的暫存檔,`PreferredAuthentications=none` 不交出任何登入用的金鑰。算出的指紋和確認過的相同才加進 Purrdr 的檔案,不同就當成金鑰變了。
4. **連線時核對**:`StrictHostKeyChecking=yes`,使用者與系統的 `known_hosts` 都指到 Purrdr 那一份,所以只認確認過的那一把。確認與連線之間被換掉就登入不了。

- 金鑰變了、已作廢,或已知的主機改出示另一種金鑰,一律擋下,沒有略過的選項。主機真的換了金鑰時,使用者在終端機用 `ssh` 處理好自己的 `known_hosts`,再加入一次。
- 憑證記著用哪一份紀錄核對,不會自動換另一份。

### 失敗的原因

- `ssh` 的紀錄以 `-E` 寫進暫存資料夾裡的檔案,和遠端程式與跳板機的輸出分開。固定 `LC_ALL=C`,結束碼是 255 才看這份紀錄,只認已知的訊息;認不出就是一般的連線失敗。內容不外流,用完刪除。
- 其他結束碼是遠端指令的:127 沒安裝、3 沒在執行、2 主機服務太舊。
- 連不到主機會重試;要密碼、金鑰不被接受與主機金鑰的問題不自動重試,免得一直被主機當成登入失敗。

## 理由

- `ssh-keyscan` 不讀使用者的設定,經跳板機的主機連不到,也拿不到「實際連線時」的那一把。
- 指紋的紀錄在核對主機金鑰之前就寫出,`ask` 與 `BatchMode` 一起用時不會新增也不會繼續。這些行為在 OpenSSH 8.1 與 9.9 的原始碼(`sshconnect.c` 的 `check_host_key`、`verify_host_key`)都確認過。
- `ssh` 總是先送一次不帶憑證的 `none` 登入,有些主機(例如 Tailscale SSH)這樣就會放行。所以沒確認之前不能用 `accept-new`,只能用會停在登入之前的做法;完整的金鑰留到確認之後才拿。
- 暫存資料夾是 `ssh` 的工作目錄,檔案以固定的相對名稱交給它,家目錄有空白或特殊字元也不影響。

## 考慮過但不採用

- **自己實作 SSH**:使用者的設定、跳板機、agent、硬體金鑰與 Tailscale SSH 都要重做。
- **`KnownHostsCommand`**:一次就拿得到完整金鑰,但要 OpenSSH 8.5 以上,還要另外給它一個執行檔。
- **以 `SSH_ASKPASS` 回答問題**:同樣要另外的執行檔,也會讓密碼經過 Purrdr。
- **蓋掉使用者的 `UserKnownHostsFile`,把兩份檔案一起列上去**:要先解析使用者的設定,路徑有空白時分不出來。
