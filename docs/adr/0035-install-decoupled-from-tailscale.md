# 安裝與 Tailscale 脫鉤；HTTPS 位址由使用者另外設定

狀態：採用（使用者 2026-12-21 決定）。更新 ADR-0010 的「由 `tailscale serve` 公開」與安裝流程。

## 決定

- **安裝不碰 Tailscale。** `purrdr install`（標準安裝、自訂安裝、`--yes`、`--json`）不找 `tailscale` 指令，不檢查連線、MagicDNS 和 HTTPS 憑證，不設定 serve，不顯示 Certificate Transparency 的說明，也不產生 HTTPS 位址。
- **Tailscale 改成另外設定的選項。** 這一步叫 Tailscale 設定，用 `purrdr tailscale set [--https-port <埠>]`、`off`、`status`。原本安裝時的檢查、CT 同意和埠占用處理都搬到 `set`。`set` 成功後寫入 HTTPS 位址；`off` 只移除 Purrdr 自己設的 serve，HTTPS 位址仍是當初寫入的那個時才清除。預設埠沿用「上次設定的埠，沒有就用 443」。
- **HTTPS 連線方式不綁 Tailscale。** HTTPS 位址可以是任何 `https://` 網域或 IP，不分內網、外網，Tailscale Serve 只是內建支援的一種來源。只有 Tailscale SSH 這個連線方式需要 Tailscale。
- **已安裝的主機不受影響。** 安裝紀錄記著 Purrdr 設了 serve 的主機，升版或重跑安裝時不動既有的 serve 和 HTTPS 位址；serve 的紀錄改由 Tailscale 設定接手。解除安裝照舊會移除 Purrdr 自己設的 serve。
- **舊選項照樣接受，但不作用。** `--tailscale`、`--no-tailscale`、`--https-port`、`PURRDR_TAILSCALE`、`PURRDR_HTTPS_PORT` 不會讓安裝失敗，安裝完成後提示改用 `purrdr tailscale set`；帶了 `--https-port` 時，提示也帶上那個埠號。
- **安裝完成的訊息改列連線的下一步。** 中繼用 `purrdr relay set`，Tailscale 用 `purrdr tailscale set`，最後用 `purrdr pair` 配對。
- **app 的新增主機引導。** 先選 HTTPS、SSH、中繼三種；選 SSH 再分 Tailscale SSH 或 SSH。HTTPS 只要一個「IP 或網址」欄位，不提示內網或外網，也不再要求先準備 Tailscale。

## 理由

- 中繼模式（ADR-0032）不需要 Tailscale，但安裝時 Tailscale 沒連線就整個中止，只用中繼的主機因此裝不起來。
- 不能改成「有中繼就不檢查」：新電腦安裝時還沒有任何連線設定，`purrdr relay set` 要等主機服務裝好之後才執行，沒有東西可以判斷要不要檢查。
- 錯誤應該出現在真正要用 Tailscale 的那一步，也就是 `purrdr tailscale set`，而不是擋住安裝。

## 考慮過但不採用

- **Tailscale 沒連線時只警告，安裝繼續。** 安裝仍然會碰 Tailscale，沒裝 Tailscale 的人每次都會看到無關的警告；而且安裝要記「下次再試」的狀態，行為更難預測。
- **有中繼設定才略過檢查。** 新電腦第一次安裝時一定沒有中繼設定，這個判斷正好失效。

## 之後

主機服務自己做 TLS 另開一份 spec，內容包括：
- 對外監聽另開一個埠，預設關閉。
- 自簽憑證，QR 帶公鑰指紋讓 app 釘選。
- `purrdr https set/off/status/rotate`。
- 對外開放時的防護。

那份 spec 會再更新 ADR-0010「只聽本機、不做 TLS」的決定。
