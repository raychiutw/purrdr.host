# 終端機延遲量測

raychiutw/purrdr.host#198(上層 raychiutw/purrdr.ios#889):量 Pane 終端機「按鍵送出」到「收到回顯畫面」的延遲，HTTPS 與 SSH 各一組，留下現況基準，之後改終端機或上線前重跑比較。

## 用法

```sh
cd host-service && cargo build --release --locked -p purrdr-host-service && cd ..
scripts/terminal-latency.sh                       # HTTPS 與 SSH 各 100 次，印出 p50／p95
scripts/terminal-latency.sh --dry-run             # 只印步驟，不執行
scripts/terminal-latency.sh --binary <執行檔> --samples 200 --output result.jsonl
```

參數見 `scripts/terminal-latency.sh` 開頭說明。需要 `node`、`herdr`、`openssl`、`ssh`、`ssh-keygen`,SSH 那組另需 `sshd`(macOS 的 `/usr/sbin/sshd`,不必開「遠端登入」)。執行檔預設取 `${CARGO_TARGET_DIR:-host-service/target}/release/purrdr-host-service`。腳本測試:`scripts/tests/terminal-latency-test.sh`(不起任何程序，CI 在 Linux 跑)。

每組結果是一行 JSON(`--output` 另存):`echo` 是到「含回顯字元的 frame」的統計，`first_frame` 是到「送出後第一個 frame」的統計(兩者通常相同),單位 ms,`connect_ms` 是連線加 `hello`／`welcome` 握手的時間。

## 量測方式

1. 建暫存資料夾 `/tmp/purrdr-test-198.XXXXXX`,`HOME`、`USERPROFILE`、`XDG_CONFIG_HOME` 都指到裡面;放一個只設提示字元的 `.zshrc`(`SHELL=/bin/zsh`)。
2. 在暫存家目錄下起 herdr 的獨立 session(`herdr --session purrdr-test-198 server`),`workspace create` 得到一個 shell Pane。
3. **複製**主機服務執行檔到暫存資料夾，以 `--port 47901 --session purrdr-test-198 --state-dir <暫存>` 執行;`ssh-pair` 換一個完整權限的裝置權杖。
4. 用戶端 `scripts/terminal-latency-probe.mjs`(只用 Node 內建模組，自己做 WebSocket framing)像 app 一樣 `hello` → `pane.terminal.open`(80×24、`takeover`)→ 等畫面 300 ms 沒有更新後開始。
5. 每次送一個小寫字母(`pane.terminal.input`),記下送出時間;收到這條串流的 `pane.terminal.frame`、去掉 ANSI 控制序列後含這個字母，就是回顯。接著送 backspace 刪掉(不計時)、等畫面安靜、間隔 `--interval-ms`(預設 100)後送下一個。先送 `--warmup`(預設 5)次不計。
6. 統計用 nearest-rank 百分位數(p95 = 排序後第 ⌈0.95·N⌉ 筆)。單次等 3 秒沒等到算逾時，不計入統計。
7. 結束時停 herdr session、結束 pid 與指令列含暫存資料夾路徑或 `--session purrdr-test-198` 的程序，刪除暫存資料夾。

兩組傳輸：

- **HTTPS**:用戶端 → 本機 TLS 終止(暫時自簽憑證，`127.0.0.1:<埠+1>`,Node 的 `tls` 轉送)→ 主機服務。模擬 Tailscale Serve 做 TLS 那一段。
- **SSH**:用戶端執行 `ssh … 127.0.0.1 <複製的執行檔> bridge --port <埠>`,WebSocket 跑在 ssh 的 stdin／stdout(與 app 的 SSH 連線相同，purrdr.ios#ADR-0018)。sshd 是腳本起的暫時 sshd(只聽 `127.0.0.1:<埠+2>`、暫時主機金鑰與用戶端金鑰、`UsePAM no`),不碰系統 sshd 與 `~/.ssh`。

## 限制

- **只量本機迴路**:兩組都在同一台機器上，沒有 tailnet／Wi-Fi／行動網路的往返時間，也沒有 iOS app 的解碼與繪製。量到的是「主機服務＋herdr＋傳輸加密」本身的延遲，用來比較主機端的改動;真實使用者感受還要加上網路 RTT。
- HTTPS 那組的 TLS 終止是 L4 轉送，不是 Tailscale Serve 本身(Serve 是 HTTP 反向代理);要量真的 Serve,得另外給已配對的權杖與 `wss://` 位址，腳本目前不做(避免動到正式服務與 Tailscale 設定)。
- SSH 那組的遠端登入 shell 用的是真正的家目錄(sshd 以登入使用者執行),但 `bridge --port` 只把位元組轉給暫時主機服務，不讀寫 `~/.purrdr`。
- 量的是 zsh 在提示字元下的回顯;全螢幕程式(vim、Agent 的 TUI)的重繪量不同，不在這裡。
- p95 受機器當下負載影響大(見下方三次結果);比較改動前後請在同一台機器、相近負載下各跑數次。

## 改動後重跑比較

1. 在改動前的 commit 建置一份執行檔並複製保存(例如 `cp …/release/purrdr-host-service /tmp/before`),改動後再建一份。
2. 分別以 `scripts/terminal-latency.sh --binary <執行檔> --output <檔>.jsonl` 各跑 3 次以上，比較 `echo.p50_ms`／`echo.p95_ms`;p50 看常態，p95 看尾端。
3. 也可以直接和下面的基準比，但要注意機器與負載不同。

## 現況基準(2026-12-06)

- 機器:Apple M4、16 GB、macOS 27.2.1(26B131)。
- 版本：主機服務 0.22.0(`integration/0.58.0-host` 9429de01,release 建置)、herdr 0.9.5、Node 26.13.0、OpenSSH 10.5p1。
- 條件:`scripts/terminal-latency.sh` 預設值(每組 100 次、warmup 5、間隔 100 ms、80×24、zsh 提示字元),連跑三次;機器上同時有其他開發工作(非閒置)。

| 執行 | HTTPS p50 | HTTPS p95 | SSH p50 | SSH p95 | 逾時 |
| --- | --- | --- | --- | --- | --- |
| 1 | 2.14 ms | 20.27 ms | 2.04 ms | 19.74 ms | 0 |
| 2 | 2.18 ms | 20.27 ms | 1.43 ms | 3.43 ms | 0 |
| 3 | 2.38 ms | 23.22 ms | 2.28 ms | 23.92 ms | 0 |

- p50 兩組都在 1.4–2.4 ms,HTTPS(TLS)與 SSH 差異不明顯。
- p95 多數落在約 20 ms,少數執行(SSH 第 2 次)只有 3.4 ms:尾端是約 20 ms 一階的離散值，不是平滑分佈，推測是主機端某個固定節拍(herdr 的畫面合併或排程)碰上就多等一拍，待之後的改動確認。
- 連線＋握手:HTTPS 約 20–165 ms,SSH 約 185–325 ms(SSH 含 sshd 認證與啟動 `bridge`)。
