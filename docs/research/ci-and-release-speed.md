# CI 與發行流程加速研究(purrdr.host + purrdr.ios)

調查日期：2026-12-09。耗時數字取自 GitHub Actions API(`gh run list`、`gh api .../runs/<id>/jobs`、job log),每個數字附 run id 或 job id;文件結論附官方網址。**沒有改任何程式或 workflow。**

標示：**事實** = 從 run 資料或原始碼直接看到;**推測** = 依事實推論、還沒實測;**未驗證** = 沒找到第一手證據。

> 注意：本機 `purrdr.host` 的 master(e7559364,#287)落後 origin。origin/master 已合併 #288(整合測試合成一個執行檔)、#293、#304,`ci.yml` 的 `timeout-minutes` 已從 30 改成 25。下面的現況都以 origin/master 為準。

## 結論摘要

- **host 的 PR CI 在 #288 之後已經從約 24 分降到約 15 分**(macOS 14.6、Windows 13.6、Ubuntu 7.2 分的中位數)。剩下的時間**約八成是「跑測試」而不是編譯**,其中「協定測試走主機橋接」那一步把**整個 workspace 的測試重跑一次**(macOS 5.5 分、Windows 4.5 分)。
- **iOS 的正式 build 每次都會重跑整套 CI(約 13～15 分)**:`testflight-production.yml` 的「確認這個 commit 的 CI 已通過」用 master 上的 merge commit SHA 查 `ci.yml` 的成功 run,但 CI 只在 `pull_request` 上跑、記的是 PR head 的 SHA,所以永遠查不到。12-08 兩次正式 build 失敗，都是重跑 CI 時 `xcode-27` preview runner 搶不到機器。
- **macOS runner 同時只能跑 5 個 job(Free 方案，整個帳號共用)**。一個 iOS PR 就佔滿 5 個(CI 4 個 + E2E 1 個),host 的 CI 與 Release 要跟著排隊，實測排隊最久 8.7 分(host CI)、25.3 分(host Release)、17 分(iOS CI)。
- 最划算的改動：修 iOS 正式 build 的 CI 判斷(省約 13 分，風險低);host 的橋接測試改成平行 job 或縮小範圍(省約 5 分);修掉兩個語言各一個的「長尾測試」;減少每個 iOS PR 佔用的 macOS job 數。

## 1. 現況耗時

統計範圍:host CI 30 次 run(2026-12-07～12-08)、host Release 24 次;iOS CI 30 次、E2E 30 次、TestFlight beta 3 次、正式 3 次(另 1 次執行中)。只計 `success` 的 job。時間單位為分鐘，「排隊」= job 建立到開始執行。

### 1.1 purrdr.host — CI(`ci.yml`,`pull_request`)

| job | #288 之前(n≈22,中位數) | #288 之後(4 次 run,中位數) | 排隊(最大) |
| --- | --- | --- | --- |
| macOS(`macos-26`) | 19.6(最大 24.1,run 47830668717) | **14.6** | 8.7(run 47987737405) |
| Windows(`windows-2025`) | 26.0(最大 31.0,run 47791393397) | **13.6** | 0.1 |
| Ubuntu(`ubuntu-24.04`) | 12.4 | **7.2** | 0.1 |

#288 之後的 run:47985552800、47987737405、47998097934、48179244465。整個 PR 的等待時間 = 最慢的 macOS ≈ 15 分。

**單一 job 內部拆解**(run 48179244465,job 147877444104／147877443939／147877443568,從 log 時間戳記算):

| 階段 | macOS | Windows | Ubuntu |
| --- | --- | --- | --- |
| checkout + 安裝 Rust | 0.1 | 0.2 | 0.2 |
| fmt + clippy(只有 Linux) | — | — | 0.95(含相依套件 check 約 0.5) |
| 編譯相依套件(第三方 crate) | 1.25 | 1.9 | 0.5 |
| 編譯 workspace(service、codegen、plugin-tests 與測試執行檔) | 1.85 | 2.3 | 1.0 |
| 跑測試(`cargo test` 那一步扣掉編譯) | 5.7 | 5.3 | 2.4 |
| 　其中 `tests/main.rs`(1,519～1,614 個測試) | **4.45**(267 秒) | **3.5**(208 秒) | 1.3(79 秒) |
| 　其中 `update`(46 個測試) | 0.33 | 0.30 | 0.30 |
| 協定測試走主機橋接(整個 workspace 再跑一次，不重編) | **5.5** | **4.5** | 2.1 |
| **job 合計** | **14.6** | **14.3** | **7.2** |

事實:
- 「cargo test」那一步 macOS 中位數 8.8 分、Windows 8.5 分;「走主機橋接」macOS 5.5 分、Windows 4.5 分(4 次 run 的中位數)。
- **CI 沒有任何快取**(`ci.yml` 沒有 `actions/cache` 或 `Swatinem/rust-cache`),每次都從零編譯相依套件。
- macOS log 有警告 `codex_launcher::launcher_script::on_macos_only_the_interactive_entry_points_start_the_title_watcher has been running for over 60 seconds`(job 147877444104)。原始碼:25 組參數**依序**跑，其中 17 組預期「不寫標記」,每組都用 `wait_for_marker(5)` 等滿 5 秒(`tests/codex_launcher.rs` 第 612、875 行),所以這一個測試至少 85 秒，只在 macOS 跑。
- runner 規格:public repo 的 macOS arm64 是 **3 核 M1、7 GB**;Linux／Windows 是 4 核、16 GB([GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners))。macOS 的 `main` 跑 267 秒，是 Linux 的 3.4 倍。

### 1.2 purrdr.host — 主機服務 Release(`host-service-release.yml`,push 到 master)

| job | 中位數 | 範圍 | 排隊最大 |
| --- | --- | --- | --- |
| 判斷發行頻道 | 0.1 | | |
| 建置 aarch64-apple-darwin | 4.9(cargo build 4.6) | 3.3～7.7 | **25.3**(run 47682012585 一帶) |
| 建置 x86_64-apple-darwin | 4.8(cargo build 4.4) | 3.0～7.4 | 19.7 |
| 建置 x86_64-pc-windows-msvc | 6.1(cargo build 5.7) | 4.1～7.8 | 0.1 |
| 建置 x86_64／aarch64 linux-musl | 3.2／2.9 | | 0.2 |
| macOS 簽章 + 公證 | 1.0(兩個檔案各公證約 25 秒) | 0.9～1.1 | **15.9**(run 47796774198) |
| 發行 GitHub Release | 0.3 | | |
| **整條 run** | **約 7.5～9** | 5.7～28.3 | |

事實:
- 24 次 run 裡有 9 次因為 macOS job 排隊多了 2～16 分(47990747864、47959419156、47815705018、47796774198、47778837394、47770265279、47624640846、47614446298、47513190059)。不排隊時約 7.5 分。
- 公證很快：一個檔案 `notarytool submit --wait` 約 25 秒就 `Accepted`(job log of run 48004631077)。**公證不是瓶頸。**
- Release 的建置也沒有快取。

### 1.3 purrdr.ios — CI(`ci.yml`,只有往 master 的 PR)

| job(runner) | 中位數 | 範圍 | 排隊最大 |
| --- | --- | --- | --- |
| Package 測試 `swift test`(xcode-27) | **12.0** | 6.2～14.2 | 10.5 |
| 依賴方向 import check(xcode-27) | 8.8 | 5.8～11.1 | 10.5 |
| App 編譯 `xcodebuild build`(xcode-27) | 7.1 | 3.6～10.3 | **17.0** |
| Package iOS 編譯與字串表(xcode-27) | 6.7 | 3.4～8.4 | 7.5 |
| 4 個 ubuntu 檢查 | 各 0.1～0.2 | | |
| **整條 run(wall)** | 約 13～14 | 12.2～24.6 | |

`swift test` 內部拆解:
- 快取沒命中(run 48065664385,job 147474902425):`Build complete! (554.62 sec)` = **9.2 分編譯**,測試 122 秒 + 31 秒。
- 快取命中(run 48049895452,job 147420610019,還原 671 MB 約 18 秒):`Build complete! (412.15 sec)` = **6.9 分編譯**,測試 157 秒 + 34 秒。命中只省約 2.4 分，因為大部分時間在編譯自己的模組(PurrdrCore／PurrdrFeatures),3 核 M1 是限制(推測，依 runner 規格與命中時仍要 412 秒)。
- 快取命中率：用「還原步驟 ≥ 5 秒」當命中，四個 job 約 13/14～20/21 次命中(幾乎都在同一個長命 PR `integration/0.58.0` 上)。
- **長尾測試(事實):** Swift Testing 那一輪的總時間等於單一測試 `唯讀裝置被主機拒絕:連線中斷並附原因`(`tests/PurrdrFeaturesTests/LoginShellServiceModelTests.swift:430`)的時間:122.03 秒／整輪 122.06 秒(job 147474902425)、157.05／157.09 秒(job 147420610019)。log 顯示它在第 0 秒就開始、最後才結束。下一個最慢的約 85 秒。它在等 `eventually { model.status == .disconnected }`,推測是在等某個逾時，不是真的需要算這麼久(未驗證)。

### 1.4 purrdr.ios — E2E 主機服務(`e2e-host-service.yml`)

| job | 中位數 | 範圍 |
| --- | --- | --- |
| 端到端(固定版本，xcode-27) | **10.7** | 6.4～13.0 |
| 　其中「建置測試」`swift build --build-tests` | 10.0 | 6.0～12.3 |
| 　其中「端到端測試」 | **0.4** | 0.2～0.4 |
| 端到端(主線，只回報，schedule) | 18.4(建主線主機服務 5.9 + 建置測試 11.7) | run 48007823668 |

事實:
- **沒有快取**,每次從零編譯;真正的測試只有 0.4 分。
- 觸發是 `pull_request`(**不限目標分支**),而 CI 只跑往 master 的 PR。最近 100 次 iOS run 裡 E2E 有 73 次、CI 只有 22 次。12-08 10:24～10:28 一口氣開了 9 個 ticket PR(run 48039370048～48042322779),每個都佔一個 macOS runner。
- 它建的東西跟 CI 的 `swift test` 幾乎一樣(都是 `swift build` 的 debug + tests),但兩邊各自編譯一次。

### 1.5 purrdr.ios — TestFlight

**beta**(push 到 master,run 47601870920,job 145931724160):整條 28.6 分。

| 階段(從 log 算) | 分 |
| --- | --- |
| 排隊等 macOS | 5.1 |
| Resolve Package Graph | 0.9 |
| `xcodebuild archive`(冷編譯，沒有快取) | **8.4** |
| 第一次 `-exportArchive`(只為檢查 entitlements) | **2.3** |
| 第二次 `-exportArchive`(上傳;實際上傳只花 3 秒，其餘是重新簽章與描述檔) | **2.5** |
| `wait-for-testflight.rb` 等 Apple 處理到 `VALID` | **9.6** |

**正式**(manual,run 47614440630):整條 29.9 分。

| 階段 | 分 |
| --- | --- |
| 「確認這個 commit 的 CI 已通過」→ 查不到 → **重跑整套 CI** | **12.4**(最慢的 Package iOS 8.9 + 排隊 3.4) |
| archive | 8.4 |
| export(檢查) | 2.5 |
| export(上傳) | 2.9 |
| 等 TestFlight 處理 | 2.5 |

事實:
- **正式 build 4 次(含執行中的 48177359418)全部都重跑了 CI**:`check` 用 `head_sha=$SHA`(master 的 merge commit)查 `ci.yml` 的成功 run,但 `ci.yml` 只在 `pull_request` 觸發，記的 `head_sha` 是 PR head;被 `workflow_call` 呼叫的 run 屬於呼叫端 workflow,不算 `ci.yml`。所以這個判斷永遠是 false。beta 那支用 `parents[1]`(PR head)查，才查得到。
- 12-08 的兩次正式 build 失敗(48076745635 跑了 25.3 分、48081897945 跑了 15.3 分),都是重跑 CI 時某個 xcode-27 job 等了 15 分後被取消，annotation 是「The job was not acquired by Runner of type hosted even after multiple attempts」(check run 147513882426、147532087064)。`ci.yml` 的註解也記了 preview 映像不穩、可退回 `macos-26`。
- 12-08 的兩次 beta 失敗(48064943044、48068317345)是 `PURRDR_STAGE_BACKEND_URL` 變數沒設，在 macOS job 跑到 archive 那一步才擋下(第二次還先排隊 5.1 分)。這是設定問題，不是速度問題，但檢查可以提早到 ubuntu job。
- Apple 處理時間差很多:beta 9.6 分、正式 2.5 分。

### 1.6 跨 repo:macOS 同時執行上限

- Free 方案:標準 runner 同時 20 個 job,**macOS 同時 5 個**([Actions limits](https://docs.github.com/en/actions/reference/limits))。兩個 repo 屬於同一個帳號，推測共用這 5 個(上限依帳號方案計算;未在 run 資料直接驗證是否跨 repo 互擋，但 host Release 的 macOS 排隊時段與 iOS 大量 PR 時段重疊)。
- 一個 iOS PR 同時要 5 個 macOS job(CI 4 + E2E 1),一個 host PR 要 1 個,host Release 要 2～3 個。

## 2. 瓶頸分析

依「對整體等待時間的影響」排序:

1. **iOS 正式 build 重跑 CI(事實):** 每次多 12～15 分，而且多一次碰上 preview runner 搶不到機器的機會(12-08 兩次失敗都是這個)。
2. **macOS runner 不夠用(事實 + 推測):** 5 個上限被 iOS PR 佔滿，host CI／Release、iOS 發行都會排隊(最多 8.7～25 分)。iOS 的 E2E 對每個 PR(含往整合分支的 ticket PR)都跑，是最大宗。
3. **host:橋接那一步把全部測試再跑一次(事實):** `PURRDR_TEST_TRANSPORT=bridge` 只影響用 `support::TestClient` 連線的協定測試(`tests/support/mod.rs` 的 `connects_through_bridge`),但 `cargo test --workspace --locked --tests` 連 plugin-tests、codegen、lib 單元測試、`harness = false` 的執行檔都重跑。這一步在 macOS 是 5.5 分，佔 job 的 38%。
4. **host:macOS／Windows 跑測試本身慢(事實):** `main` 在 3 核 macOS 上 267 秒、Windows 208 秒;Linux 79 秒。單一長尾測試 `on_macos_only_..._title_watcher` 固定至少 85 秒(只在 macOS,而且直連與橋接兩步各跑一次)。
5. **iOS:自己的模組在 3 核 M1 上編譯就要 6～9 分(事實)**,而且 CI 4 個 job + E2E + TestFlight archive 各自從頭編譯同一份程式碼(推測：重複的 CPU 時間約 4～5 倍)。
6. **iOS:Swift Testing 長尾測試(事實)** 讓測試那一輪多 40～70 秒。
7. **TestFlight:匯出兩次(事實)** 多 2.3～2.5 分;`wait-for-testflight` 佔著 macOS runner 2.5～9.6 分。
8. **沒有快取(事實):** host CI／Release、iOS E2E、TestFlight archive 都沒有;但 host 相依套件編譯只佔 0.5～1.9 分，iOS 快取命中也只省約 2.4 分，所以快取是「次要」項目。
9. **GitHub Actions 快取的範圍限制(事實):** PR 存的快取只屬於 `refs/pull/N/merge`,其他 PR 讀不到;只有預設分支(或 PR 的 base 分支)存的快取大家都讀得到([Dependency caching](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching))。host 與 iOS 的 CI 都只在 PR 上跑，所以**新開的 PR 永遠是冷快取**(iOS 冷 13.1 vs 熱 10.9 分)。

不是瓶頸的：公證(每檔約 25 秒)、上傳 IPA(3 秒)、host 的 ubuntu 檢查與 iOS 的 ubuntu 檢查(各 < 1 分)、runner 的 checkout／安裝 Rust(< 0.3 分)、Metal Toolchain(映像已內建，略過下載)。

## 3. 加速方案

「省多少」指對使用者等待時間(wall clock)的影響;「風險」指改壞了或漏測的可能性。依「省的時間 ÷ 風險」排序。

### A. iOS 正式 build 不再重跑 CI(修判斷)

- **省:** 每次正式 build 約 12～15 分(run 47614440630 的 test 段 12.4 分),並少一次 preview runner 的失敗機會(48076745635、48081897945)。
- **風險:低。** beta workflow 已經用同樣的做法。已知限制與 beta 相同：沒測過「合併後」的組合(兩個 PR 接連合併時)。
- **改法:** `purrdr.ios/.github/workflows/testflight-production.yml` 的 `check` 改成跟 `testflight-beta.yml` 一樣：取 `parents[1]`(PR head)查 `ci.yml` 的成功 run;或改查「這個 master SHA 的 `testflight-beta.yml` 的 deploy 是否成功」(beta 已經對同一個 commit 跑過 CI 或確認過)。加一個守門測試(那支 repo 已經有 `scripts/check-production-workflow.sh` 與 `production-workflow-test.sh`)。
- **使用者要決定:** 能否接受「正式 build 只認 PR 的 CI」(與 beta 一致)。

### B. host:橋接測試改成平行 job,或縮小範圍

三個做法，省的時間與覆蓋率不同:

| 做法 | macOS job | 整個 PR(wall) | 覆蓋率變化 | 成本 |
| --- | --- | --- | --- | --- |
| B1. matrix 多一個維度 `transport: [direct, bridge]`,橋接在自己的 job 跑 | 約 9～10(編譯 3.1 + 跑 5.7) | **約 15 → 10** | 不變 | 每個 PR 多 3 個 job(多 1 個 macOS 名額);重複編譯 |
| B2. 橋接只在 Linux(或 Linux + Windows)跑 | 約 9.1 | Windows 不動時仍約 14;Linux + Windows 都拿掉時約 9 | macOS(／Windows)不再測橋接 | 無 |
| B3. 橋接那一步只跑整合測試(`--test '*'`,跳過 lib 單元測試與 doc test),或再排除不用 `TestClient` 的 binary | 實測約 0(#308:ubuntu 2.1→2.2、macOS 5.5→5.6、Windows 4.5→3.9 分) | 約 0 | 不變 | 無 |

- **風險:** B1 低(多了 macOS 名額的競爭，見方案 D);B2 中(橋接是 stdio + 子行程，Windows 的行為最可能不同，正是它要測的);B3 低，但要注意 #269 的教訓:改用 `-p` 或 `--exclude` 會改變 feature 組合(`serde_json` 的 `preserve_order` 由 codegen 開),整個主機服務重編、反而多 7～8 分。`--workspace --test '*'` 不改 package 選擇;已於 #308 驗證不重編(`Finished` 三平台都在 2 秒內)。但實測幾乎沒省時間:lib 單元測試只佔約 2 秒,舊的 `--tests` 本來就不含 doc test,橋接那一步的時間幾乎全在 `tests/main.rs`。要明顯變快只能靠 B1。
- **要改的檔案:** `purrdr.host/.github/workflows/ci.yml`。
- **使用者要決定:** 要不要用 runner 數換時間(B1),或接受某平台不測橋接(B2)。

### C. 修掉長尾測試(兩邊各一個)

- **host:** `tests/codex_launcher.rs` 的 `on_macos_only_the_interactive_entry_points_start_the_title_watcher` 依序跑 25 組，17 組等滿 5 秒 → 至少 85 秒，在 macOS 跑兩次(直連 + 橋接)。改成每組各自一個測試(讓 libtest 平行)、或各組並行等待、或「預期不寫標記」改用較短的等待(要確認啟動器的計時參數 `PURRDR_CODEX_TITLE_WAIT` 能縮短)。**省:** 推測 0～1.5 分(要看它是不是 `main` 的最後一個;3 條執行緒下不一定是長尾)。**風險:低。**
- **iOS:** `LoginShellServiceModelTests.readOnlyDeviceRejected` 一個測試 122～157 秒，就是 Swift Testing 整輪的時間;下一名約 85 秒。查它在等什麼(推測是某個重連或逾時沒有注入假的 sleep)。**省:** 約 40～70 秒(整輪從 122～157 秒降到下一名的約 85 秒)。**風險:低。**
- **要改的檔案:** `purrdr.host/host-service/service/tests/codex_launcher.rs`、`purrdr.ios/tests/PurrdrFeaturesTests/LoginShellServiceModelTests.swift`(與它用的假物件)。
- **建議順手做:** 讓 CI 能看到每個測試的時間，之後才找得到下一個長尾。host 可以在本機或某次 CI 用 [cargo-nextest](https://nexte.st/docs/design/how-it-works/) 跑一次取得逐一測試的時間(nextest 每個測試一個行程，**`harness = false` 的 9 個執行檔不相容**,所以只建議當診斷工具，不建議直接換掉 `cargo test`)。

### D. 減少每個 iOS PR 佔用的 macOS 名額

- **D1. E2E 固定版本 job 不要對每個 PR 都跑:** 加 `branches: [master]`(與 CI 一致)或 `paths`(只在 `src/`、`tests/`、`Package.*`、`vendor/purrdr-host/`、`scripts/e2e/` 變動時跑)。**省:** 每個往整合分支的 ticket PR 少 10.7 分的 macOS 名額;12-07 19:04 到 12-08 22:56 約 28 小時內 E2E 跑了 73 次(含取消與失敗),同期 CI 22 次。**風險:低～中**:ticket PR 失去 E2E 早期回饋(整合分支往 master 的 PR 仍會跑)。注意:**E2E 不是 iOS master 的 required check**(required 只有 CI 的 6 個),所以加 path filter 不會卡住合併;若之後要設成 required,被 path filter 跳過的 workflow 會讓 check 一直 Pending、擋住合併([Troubleshooting required status checks](https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/collaborating-on-repositories-with-code-quality-features/troubleshooting-required-status-checks))。
- **D2. E2E 併進 CI 的 `package` job:** 先下載固定版本主機服務，`swift test` 跑完後再 `swift test --skip-build --filter RealHostServiceEndToEndTests`(同一份 `.build`,不重編)。**省:** 每個 master PR 少一個 10.7 分的 macOS job;package job 多約 0.5 分。**風險:中**:E2E 失敗會讓 required 的 `Package 測試` 變紅(目前 E2E 本來就該過);要保留看門狗腳本。
- **D3. 把 `Package iOS 編譯與字串表` 與 `App 編譯` 合成一個 job:** 兩個都是 iOS Simulator 的 `xcodebuild build`。**省:** 每個 PR 少 1 個 macOS 名額;wall time 可能多 3～6 分(推測，若共用 DerivedData 可能少於此;未驗證)。**風險:中**,而且兩個都是 required check,要同步改 branch protection。只有在排隊真的嚴重時才值得。
- **使用者要決定:** ticket PR 要不要跑 E2E;是否接受把 E2E 合進 required 的 job。

### E. TestFlight:只匯出一次、等待移到 ubuntu、提早檢查設定

- **E1. 只簽一次章:** 現在先 `-exportArchive`(destination export)檢查 entitlements,再 `-exportArchive`(destination upload)重新簽章並上傳。改成只匯出一次 IPA,檢查後用 `xcrun altool --upload-app`(或 Transporter)以 API key 上傳那份 IPA。**省:** 約 2.3～2.9 分。**風險:中**:換上傳工具;要確認 altool 的上傳在目前 Xcode 27 仍支援(未驗證)。
- **E2. `wait-for-testflight.rb` 移到 ubuntu job:** 它只打 App Store Connect API(Ruby 標準函式庫 + JWT),不需要 macOS。**省:** wall time 不變，但 macOS 名額少佔 2.5～9.6 分(緩解方案 D 的排隊)。**風險:低。** beta 甚至可以不等(使用者決定)。
- **E3. 設定檢查提早:** `PURRDR_STAGE_BACKEND_URL` 等環境檢查放到 ubuntu 的 `check` job,不必先排 macOS(12-08 的 48068317345 排隊 5.1 分後才失敗)。**風險:低。**
- **要改的檔案:** `purrdr.ios/.github/workflows/testflight-beta.yml`、`testflight-production.yml`(兩支 deploy 步驟幾乎一樣，可考慮抽成 composite action 或 reusable workflow,避免兩邊漂移)。

### F. 快取(次要)

- **F1. host Release 加 [`Swatinem/rust-cache`](https://github.com/Swatinem/rust-cache):** Release 在 master 的 push 上跑，存的快取屬於 master,下一次 Release 讀得到。它只快取第三方相依(不快取 workspace crate),自動設 `CARGO_INCREMENTAL=0`、清掉一週沒用的產物。**省:** 每個 target 推測 1～2 分(相依套件編譯的部分)。**風險:低**;要注意快取內容會進正式執行檔的建置(只讀 master 自己存的，PR 存的讀不到)。總容量 10 GB,超過會淘汰最舊的([Dependency caching](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching))。五個 target + CI 三平台的 `target/` 加起來可能逼近 10 GB(未驗證)。
- **F2. host CI 加 rust-cache:** CI 只跑 PR,快取只對同一個 PR 的後續 push 有效(例如 `integration/review-master-0824` 有 8 次 run)。若要讓新 PR 也命中，要在 master push 時跑一份「暖快取」(多花 runner 時間)。**省:** macOS 約 1.25、Windows 約 1.9 分的相依套件編譯，扣掉還原時間(Windows 解壓較慢)推測淨省 0.5～1.5 分。**風險:低。**
- **F3. iOS:** 快取已經有，但只有 PR 存;新 PR 冷啟動多約 2.2 分(13.1 vs 10.9)。可在 master push 時存一份(需要一個在 master 上跑的 job)。TestFlight archive 不用 PR 快取是刻意的(註解 #702),維持。
- **F4. iOS E2E 加 SwiftPM 快取**(若不採 D2):約省 2～3 分(推測，依 CI 命中時省的比例)。

### G. 編譯設定(小、要實驗)

- host 的 `test` profile 預設 `debug = true`(完整 debug info),macOS 預設 `split-debuginfo = "unpacked"`([Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html))。可在 workspace 根 `Cargo.toml` 設 `[profile.dev] debug = "line-tables-only"` 或只對相依 `[profile.dev.package."*"] debug = false`,減少要產生與連結的 debug info。**省:** 推測 workspace 編譯的 10～20%(macOS／Windows 約 0.2～0.5 分),**未驗證**;**風險:低**(backtrace 仍有檔名與行號)。
- linker(lld／mold)主要幫 Linux,而 Linux 不在關鍵路徑上，不建議優先做。

### H. 花錢的選項

- macOS larger runner:`xcode-27-xlarge`／`macos-26-xlarge` 是 M2 Pro 5 核、14 GB,$0.102／分;Windows 8 核 $0.042／分([Larger runners](https://docs.github.com/en/actions/reference/runners/larger-runners)、[Runner pricing](https://docs.github.com/en/billing/reference/actions-runner-pricing))。要綁信用卡;public repo 是否仍收費，文件沒寫清楚(未驗證)。
- **省:** iOS 的編譯是 CPU 密集(3 核 → 5 核),推測 `swift test`、archive 各省 30～40%;host 的 macOS 測試大多在等子行程，效益較不確定。也不受「macOS 同時 5 個」限制(larger runner 的上限另計，未驗證)。
- **使用者要決定:** 預算。

### 不建議 / 不適用

- **整個換成 cargo-nextest:** `harness = false` 的 9 個執行檔要改成 nextest 相容的 list 協定，而且每測試一個行程在 macOS／Windows 上有額外成本;只建議當診斷工具(見 C)。
- **`xcodebuild -parallel-testing-enabled`:** CI 不跑 `xcodebuild test`(UI 測試只在本機),不適用。Swift Testing 已經預設平行。
- **公證改非同步:** 公證每檔約 25 秒，沒有可省的空間。

## 4. 建議的執行順序

| 順序 | 方案 | 預估節省 | 風險 | 改哪裡 |
| --- | --- | --- | --- | --- |
| 1 | A. 正式 build 不重跑 CI | 每次正式 build 12～15 分，少一半失敗機會 | 低 | ios `testflight-production.yml` |
| 2 | C. 修兩個長尾測試(並取得逐一測試的時間) | iOS 約 1 分;host 0～1.5 分 | 低 | 兩邊各一個測試檔 |
| 3 | E3 + E2. 設定檢查提早、TestFlight 等待移到 ubuntu | 失敗時省 5 分;macOS 名額少佔 2.5～9.6 分 | 低 | ios 兩支 testflight workflow |
| 4 | D1. E2E 不對 ticket PR 跑(或加 paths) | 減少 macOS 排隊(最多 8.7～25 分的排隊) | 低～中 | ios `e2e-host-service.yml` |
| 5 | B. host 橋接測試(B3 已做、實測約 0 分;再選 B1 或 B2) | B3 約 0 分(實測);B1／B2 約 5 分 | B3 低;B1 低;B2 中 | host `ci.yml` |
| 6 | F1 + F2. host Release／CI 加 rust-cache | Release 每 target 1～2 分;CI 0.5～1.5 分 | 低 | host 兩支 workflow |
| 7 | E1. TestFlight 只匯出一次 | 2.3～2.9 分 | 中 | ios 兩支 testflight workflow |
| 8 | D2／D3、G、H | 視情況 | 中 ／ 要預算 | — |

做完 1～6,預估:host PR 從約 15 分降到約 9～10 分(採 B1 或 B2 時);iOS 正式 build 從約 30 分降到約 15～17 分;排隊時間明顯減少(推測，取決於同時開的 PR 數)。

每一項改完都要用同樣的方法量一次(`gh run view <id> --json jobs` 算 job／step 時間),並在 PR 的 Evidence 附 run id 比對。

## 資料來源

- run 與 job 資料:`gh run list -R raychiutw/purrdr.host|purrdr.ios -w <workflow> -L 30`、`gh api repos/raychiutw/<repo>/actions/runs/<id>/jobs?filter=all`、`gh api repos/raychiutw/<repo>/actions/jobs/<job id>/logs`(2026-12-09 取得)。
- 原始碼(origin/master):`purrdr.host` 的 `.github/workflows/ci.yml`、`host-service-release.yml`、`host-service/service/Cargo.toml`、`host-service/service/tests/support/mod.rs`、`tests/codex_launcher.rs`;`purrdr.ios` 的 `.github/workflows/*.yml`、`scripts/wait-for-testflight.rb`、`tests/PurrdrFeaturesTests/LoginShellServiceModelTests.swift`;PR raychiutw/purrdr.host#288、issue #286。
- [GitHub Actions — Dependency caching](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching):10 GB 上限、7 天沒用淘汰、PR 快取只屬於 merge ref。
- [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners):runner 規格。
- [Actions limits](https://docs.github.com/en/actions/reference/limits):Free 方案同時 20 個 job、macOS 5 個。
- [Larger runners](https://docs.github.com/en/actions/reference/runners/larger-runners)、[Actions runner pricing](https://docs.github.com/en/billing/reference/actions-runner-pricing)。
- [Workflow syntax — paths／concurrency](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)。
- [Troubleshooting required status checks](https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/collaborating-on-repositories-with-code-quality-features/troubleshooting-required-status-checks):被 path filter 跳過的 workflow 讓 required check 停在 Pending;job 層 `if` 跳過算成功。
- [Swatinem/rust-cache](https://github.com/Swatinem/rust-cache):快取內容、key、`save-if`、`CARGO_INCREMENTAL=0`。
- [cargo-nextest — How it works](https://nexte.st/docs/design/how-it-works/):每測試一個行程、對自訂 harness 需要配合。
- [Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html):dev／test 預設 `debug = true`、`line-tables-only`、macOS 的 `split-debuginfo`、`[profile.dev.package."*"]`。
