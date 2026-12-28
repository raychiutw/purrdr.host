# ADR-0044:主機可以同時有多個 HTTPS 位址

日期:2026-12-28
狀態:已決定(raychiutw/purrdr.host#501,規格 #500)。更新 ADR-0035、ADR-0036 的「一個 HTTPS 位址」,與 ADR-0043 揭露時接受哪些位址。

## 背景

主機原本只記一個 HTTPS 位址:`purrdr https set` 與 `purrdr tailscale set` 互相蓋掉,在家用區網、外出用 Tailscale 的人只能留一個。

## 決策

- **一份有順序的清單**,每一項記位址與提供者:主機服務自己的 TLS、公共 CA(`--public-ca`)、Tailscale,以及直接寫在 `config.json` 的。新的排在最後;同一個位址(大小寫、寫不寫埠 443 都算同一個)原地更新。`purrdr pair` 沒帶 `--address` 時用第一個。
- **各指令只動自己的項目**:`https set` 新增或更新一個;`https remove` 移除一個;`https off` 移除所有 `https set` 加的;`tailscale set`／`off` 只動 Tailscale 那一項。Tailscale 提供的位址不能用 `https set`／`remove` 改,會說明改用 `purrdr tailscale off`。
- **自己的 TLS 監聽仍只有一個埠、一把金鑰**,服務清單裡所有自己的位址,指紋相同。再加位址時沒寫 `--listen-port` 就沿用目前的埠;寫了就是換掉這個共用的埠。
- **增減位址不重開監聽**:app 只認公鑰,不看憑證上的名稱,所以既有連線不中斷。換埠、換金鑰、最後一個自己的位址移除時才關閉。
- **揭露時接受清單裡的每一個位址**(ADR-0043),移除後就不算。
- **存放與相容**:清單放在 `config.json` 的 `https_addresses`,第一個同時寫進原本的 `https_address`;`https.json` 照原格式記第一個自己的位址與監聽埠,`tailscale.json` 不變。
  - 沒有清單(舊版留下的設定)就由原本的欄位推出:`https_address`,加上還開著的 TLS 監聽。之前已經被蓋掉的 Tailscale 位址不會自己回來,重新執行 `purrdr tailscale set` 即可加回。
  - 降回舊版時讀得到第一個位址。舊版不會更新清單,所以再升版時逐項核對:提供者的設定檔已經不在的項目不算;第一項和 `https_address` 不同,代表舊版改過,以舊欄位為準。

## 理由

- 已配對的裝置連的是各自配對時的位址,新增一個位址不該影響它們。
- 清單放在 `config.json`,舊版改寫這個檔案時會保留不認得的欄位,不需要轉換步驟,也能降版。

## 考慮過但不採用

- **每個位址各自一個監聽埠或金鑰**:要多開防火牆的埠,配對連結也要分辨指紋,換來的好處很少。
- **新增的位址排第一**:`purrdr pair` 的預設會在使用者沒注意時換掉,降版後用的位址也跟著變。
