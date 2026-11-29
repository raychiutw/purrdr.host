# Windows:確認主機服務有沒有在跑

## 看狀態

在 PowerShell 或 Git Bash 執行:

```
purrdr status
```

會列出是否已安裝、`starts at login`、`auto restart`(看門狗是否在跑)、`logs`(log 資料夾)、`listening on`(服務是否在監聽),以及 `last run`(上一次是否非正常結束)。`listening ... no` 就是服務沒在跑。

## 去哪裡看 log

主機服務資料夾(預設 `%USERPROFILE%\.purrdr\host-service\`)下:

- `logs\host-service.log`:服務自己寫的 log(超過 1 MB 輪替成 `host-service.log.1`)。
- 每次結束都會留一行原因與時間:`stopping: ...`(收到 Ctrl+C／console close／logoff／shutdown 等事件)、`panic: ...`(程式錯誤)。
- 下次啟動時若發現上一次的程序不見了、卻沒有 `stopping:` 紀錄,會記一行 `previous run did not shut down cleanly: process is gone (...)`,附 pid、版本與啟動時間,代表被強制結束或系統終止。

## 自動重新啟動

Windows 安裝後由 HKCU `Run` 機碼(`PurrdrHostService`)在登入時啟動 `purrdr-host-service-background.exe`,它是**看門狗**:服務非正常結束時,以退避(5 秒起、最長 5 分鐘)自動拉起;連續快速失敗 10 次會放棄,並在 `purrdr status` 顯示 `gave up`。`purrdr uninstall`、`purrdr update` 與工作管理員以外的有意停止(收到關閉訊號後以結束碼 0／2 離開)不會被拉起。

## 驗證自動重啟

用工作管理員(或 `taskkill /F /PID <running.json 的 pid>`)結束服務子程序,約 5 秒內會自己回來;再看 log 與 `purrdr status`,應有 `last run` 的非正常結束紀錄。

## 看門狗放棄時

先看 `host-service.log` 找原因,修好後重新登入(或手動啟動 `purrdr-host-service-background.exe`)即可重新開始。
