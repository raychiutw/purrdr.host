# Purrdr 主機服務(purrdr.host)

主機服務這一側的詞彙。每個 repo 各自定義自己用到的詞;app 與推播後台的詞彙見 purrdr.ios、purrdr.server 的 `GLOSSARY.md`。ADR 引用跨 repo 時寫 `purrdr.ios#ADR-編號`,本 repo 的 ADR 不加前綴。

## 發行與更新

**更新頻道**(Update channel):
一台主機的主機服務從哪一種發行版本取得更新，只有 stable 與 beta 兩種，由那台主機自己的設定決定。
_Avoid_: 環境、軌道、track

**stable**:
預設的更新頻道，只收正式版。
_Avoid_: 正式環境、production

**beta**:
自行選擇加入的更新頻道，收尚未正式發行的版本，也收比它新的正式版。
_Avoid_: stage、測試環境、nightly

**強制降版**:
使用者明確要求把主機服務換成比現在舊的正式版;自動更新永遠不做這件事。
_Avoid_: 回退(起不來時自動換回舊版才叫「退回舊版」)

## 主機服務與連線

**主機服務**(Host service):
每台主機都要裝的 Purrdr 常駐程式(HTTPS 直接連,SSH 經主機橋接);只聽本機，直接連 herdr 的本機 socket,只提供已啟用的 Agent 來源裡的操作，不能執行任意指令。app 畫面稱「主機服務」(英文 Host Service),在主機首頁的「主機服務」區顯示版本、更新與已配對裝置。
_Avoid_: Purrdr 連線助理(舊畫面名稱)、Daemon、Agent、Server、主機外掛(主機外掛是推播用的另一個元件)

**ADE**(Agent Development Environment):
使用者在主機上執行 Agent 的工具,目前是 herdr 與 Orca。`ade.status` 回報每個 ADE 有沒有安裝、是否已配對、版本與現在能新增什麼。herdr 指 herdr CLI;herdr 桌面版(herdr-core)不算。
_Avoid_: 對話來源(Agent source,指已經接上、會提供對話的那一邊)、IDE

**herdr 狀態**(herdr readiness):
主機服務對「這台主機的 herdr 能不能用」的判斷:可用、未安裝、沒啟動、無法確定。查不出來就是無法確定,不猜。只給握手時表明看得懂的 app(ADR-0040)。
_Avoid_: 主機狀態、herdr 連線狀態

**連線傳輸**(Connection transport):
主機服務看得到的「這條 app 連線從哪個入口進來」,記在稽核紀錄的 `connected` 與日誌,`devices.list` 也回報裝置目前連著的傳輸(raychiutw/purrdr.host#318)。固定值:`https`(經 HTTPS 位址轉進來,例如 `tailscale serve`)、`ssh`(SSH 登入後經主機橋接)、`relay`(經中繼服務)。HTTPS 與 SSH 橋接在主機看來都是本機連線,靠橋接在第一個請求帶的權杖(`bridge-token`)區分,對不上一律算 `https`。與 app 畫面上的「連線方式」是兩個層次:連線方式是使用者在 app 選的(HTTPS／SSH／中繼),連線傳輸是主機實際收到的。
_Avoid_: 連線方式(那是 app 端的選項)、通道

**授權時的連線傳輸**(Authorized transport):
已配對裝置當初配對用的連線傳輸(`https`、`ssh`、`relay`),配對當下記下、之後不變;與「現在連著的」連線傳輸是兩回事。配對請求證明不了走哪一種時不記,清單上就沒有這一項;本機埠收到的配對只有帶對橋接權杖(SSH)或代理標明原本是 HTTPS(`X-Forwarded-Proto`)才算證明。升級前配對的裝置在啟動時依稽核紀錄補上,只有 app 金鑰不算證明(HTTPS 或 SSH 配對的裝置也能換到)。
_Avoid_: 連線方式(那是 app 端的選項)、目前的傳輸

**主機橋接**(Host bridge):
以 SSH 連線時，在主機上把 SSH 通道接到主機服務的那一段;接上之後與 HTTPS 連線方式沒有差別(purrdr.ios#ADR-0018)。
_Avoid_: Relay、中繼、Tunnel、Proxy

**中繼模式**(Relay mode):
主機服務以設定碼存下的中繼服務網址與主機中繼金鑰連上中繼服務，並在那條單一連線上同時服務最多 3 個 app(raychiutw/purrdr.host#219、ADR-0032)。不經後台、不需要會員。沒有設定中繼就完全不建立對外連線;斷線以退避自動重連(上限 30 秒)。通道上跑與 HTTPS／SSH 同一套主機服務協定。與主機橋接是兩回事。
_Avoid_: Relay(單獨使用)、轉發、代理

**中繼服務**(Relay service):
跑在使用者自己 Cloudflare 帳號裡的 `purrdr-relay` Worker(程式由 purrdr.server 維護),只驗房間金鑰並轉送密文，不連後台、不存會員資料、不暫存訊息(ADR-0032)。主機服務與 app 都連它;主機端對每條 app 連線以 16 bytes 的連線 id 區分資料。
_Avoid_: Relay server、伺服器(會跟推播後台混淆)

**設定碼**(Relay setup code):
app 或中繼 client 產生、讓使用者貼進主機 `purrdr relay set` 的一行字串，帶版本前綴，內容是中繼服務網址加主機中繼金鑰(不含 Cloudflare 權杖)。只用來啟用主機的中繼，不是配對碼;主機只從 stdin 收，不進 log、行程清單與 shell 歷史(ADR-0032)。
_Avoid_: 配對碼(那是裝置配對用的)、中繼配對金鑰(已取代)、token

**房間**(Relay room):
中繼服務裡一台主機的會合點，主機與最多 3 個 app 在裡面交換密文。房間 id 是主機中繼金鑰的雜湊，不需要事先註冊;主機換主機中繼金鑰就是換房間(ADR-0032)。
_Avoid_: 頻道、session、主機 ID(那是主機服務自己的識別碼)

**房間金鑰**(Room key):
連進房間時出示給中繼服務驗證的金鑰的統稱，有主機中繼金鑰、app 金鑰、配對用 app 金鑰三種。只決定能不能進房間;內容的保護與裝置權限仍在端對端層(中繼握手、裝置權杖)(ADR-0032)。
_Avoid_: 中繼憑證(已廢止)、密碼

**主機中繼金鑰**(Host relay key):
主機出示給中繼服務、證明「我是這個房間的主機」的房間金鑰。由 app 或中繼 client 產生、經設定碼交給主機後只存在主機上(只有本人可讀的設定檔),不進 log、稽核與任何回覆。取代舊的中繼配對金鑰(ADR-0032)。
_Avoid_: 中繼配對金鑰(已取代)、推播配對密鑰(那是推播用的另一把)、API key

**app 金鑰**(App relay key):
主機為每台已核准裝置核發、讓它經中繼連進房間的房間金鑰;主機把所有有效 app 金鑰的雜湊交給房間，撤銷裝置時一併從房間移除。存在主機與那台裝置上，不同步。同一把金鑰算同一台裝置(3 個 app 上限以它區分)。只是入場券，裝置權杖仍是權限所在(ADR-0032)。
_Avoid_: 裝置權杖(那是端對端層的權限)、Cloudflare 權杖(那是部署 Worker 用的)

**配對用 app 金鑰**(Pairing app key):
主機顯示配對 QR 時產生、隨 QR 交給新裝置的短效 app 金鑰，跟配對碼一樣 5 分鐘作廢，只能用來經中繼送配對請求、收配對狀態;核准後新裝置改用自己的 app 金鑰(ADR-0032)。
_Avoid_: 配對碼(配對碼另外兌換)、app 金鑰(單說時指長期的那把)

**終端機核准**(Terminal approval):
在主機終端機執行中的 `purrdr pair` 上輸入新裝置顯示的驗證碼來核准它。主機上還沒有已核准裝置時，第一台只能這樣核准(中繼與 HTTPS 都是);效力等同一台已核准且可寫入的裝置核准(ADR-0032、ADR-0043)。
_Avoid_: 自動核准(網路上的配對永遠不自動核准)、本機配對

**中繼配對金鑰**(Relay pairing key):
已由主機中繼金鑰取代(ADR-0032)。曾是主機向後台領中繼憑證用的金鑰。
_Avoid_: 新程式碼與文件不再使用這個詞

**中繼憑證**(Relay ticket):
已廢止(ADR-0032)。曾是後台發給主機與 app、連中繼服務用的 2 分鐘簽名憑證;現在改由中繼服務自己驗房間金鑰。
_Avoid_: 新程式碼與文件不再使用這個詞

**還沒開通**(Relay not provisioned):
已廢止(ADR-0032)。曾指後台沒有給主機中繼網址或會員未綁定 Cloudflare 帳號;主機現在自己存中繼服務網址，沒有設定就是沒有啟用中繼。
_Avoid_: 新程式碼與文件不再使用這個詞

**中繼需要更新**(Relay update required):
中繼服務的版本比 app 或中繼 client 內建的舊，需要由有 Cloudflare 權杖的裝置更新。改由它們判斷(ADR-0032、ADR-0046),主機服務不再回報;連線不受影響。
_Avoid_: 版本不符、連不上(連線不受影響)

**中繼握手**(Relay handshake):
中繼模式下每條 app 連線各自做的端對端握手(raychiutw/purrdr.host#219、ADR-0027):先以明文協商 suite(中繼服務看得到、但改不了——改了握手必失敗),再以 ML-KEM-768 的 shared secret 當 `Noise_NKpsk0_25519_ChaChaPoly_SHA256` 的 PSK、主機身分金鑰當靜態金鑰完成 Noise 握手(混合式後量子,比純 X25519 多 1 個 RTT)。之後通道內才傳裝置權杖與主機服務協定。每條 app 連線獨立,一條失敗不影響其他條。
_Avoid_: TLS、加密通道(太籠統)、配對(配對是裝置權杖的取得)

**Suite**(Suite):
中繼握手協商的密碼組合識別字,目前只有 `mlkem768-nkpsk0-x25519-chachapoly-sha256-v1`。id 與 Noise 協定名稱一一對應;日後新增是加新 id,不改舊 id 的意義。沒有共同 suite 是明確的錯誤,不退回較弱的組合。
_Avoid_: Cipher、演算法

**Prologue**(Prologue):
中繼握手送進 Noise 的綁定資料:版本、app 送出的整份 suites 列表(原樣)、選定的 suite、app 的 ML-KEM 公鑰與主機的 ML-KEM 密文,以長度前綴編碼。兩端算出的位元組不同,Noise 握手就失敗——這是明文協商欄位被中繼服務竄改或降級時的唯一防線。
_Avoid_: Header、AAD

**Session id**(Session id):
中繼模式下 app 自己產生的隨機 128-bit 識別碼(32 位小寫 hex),握手後在種類 6 的接回請求裡帶給主機,讓主機把重連的 app 認成「同一個邏輯連線」(raychiutw/purrdr.host#220、ADR-0029)。只在加密通道裡傳、不進 log;還要裝置權杖相同才接得回。與連線 id(中繼服務給每條 WebSocket 的 16 bytes 識別)是兩回事:連線 id 每次重連都換。
_Avoid_: 連線 id、裝置 ID

**純中繼配對**(Relay-only pairing):
全新裝置不經 HTTPS 或 SSH、只靠中繼完成配對:app 掃配對 QR(帶中繼服務網址、房間 id、配對用 app 金鑰與主機公鑰指紋),在握手前釘住指紋，握手後送加密的配對請求，待核准期間在同一條連線收狀態，核准後拿到裝置權杖與 app 金鑰。不檢查會員;核准規則沿用裝置核准，第一台由終端機核准，永不自動核准(ADR-0030、ADR-0032)。
_Avoid_: 中繼登入、遠端配對

**中繼 client**(Relay client):
不是手機 app、自己連到主機的程式,以及它們共用的連線程式。名稱來自最早只能經中繼的時候,現在也涵蓋 HTTPS 位址、SSH 與「這台電腦」。經中繼時以配對連結完成純中繼配對,再用拿到的裝置權杖與 app 金鑰連線。主機把它當成一台已配對裝置,核准與撤銷的規則相同。
_Avoid_: app(指手機上的 Purrdr)、中繼服務、中繼小工具、連線套件

**這台電腦**(This computer):
client 不經網路,直接連同一台電腦上的主機服務的連線方式。能登入這台電腦的人就能加入,不必另外核准;一樣經主機橋接,所以主機記的連線傳輸是 `ssh`。
_Avoid_: 本機模式、localhost 連線

**重送緩衝**(Replay buffer):
主機為每條中繼 app 連線在記憶體保留的一小段已送出、尚未被 ack 的訊息(加密之前的明文框,不落地),app 接回時依它回報的最後序號補送,重送沿用原序號。預設每條連線 2 MiB 或 256 則、保留 30 秒,超過丟最舊的;補不回來就退回重新同步。
_Avoid_: 事件日誌(已廢止的 ADR-0019)、訊息佇列

**接回**(Resume):
中繼連線斷掉後,app 以同一個 session id 與裝置權杖重連,主機把它接回原本保留的 `serve` 與訂閱,並補送漏掉的訊息(ADR-0029)。接不回時主機回 `resumed:false`,把它當成新 session,由 app 重新同步。
_Avoid_: 重連(那是建立新的中繼連線，不一定接得回)、斷點續傳

**主機 ID**(Host ID):
主機服務給自己的固定識別碼，用來認出「同一台主機」，不論用哪種連線方式。不是憑證(purrdr.ios#ADR-0018)。app 合併時被併入主機的另一種連線方式記在 `alternateConnections`，只記錄、不做備援連線。
_Avoid_: 主機身分(那是 SSH 的主機身分確認)、裝置權杖

**HTTPS 位址**(HTTPS address):
app 以 HTTPS 連線方式連到主機服務的網址(`https://` 加網域或 IP,可帶埠號),存在主機上，配對時放進 QR code 或連結。一台主機可以同時有多個,有順序,手機配對時選其中一個,給電腦的連結帶全部;每個各記由誰提供 TLS(主機服務自己、公共 CA、Tailscale),個別新增與移除,互不影響(ADR-0044)。由使用者設定，不限定由誰提供:Tailscale Serve(`purrdr tailscale set`)是內建支援的一種，使用者自己的反向代理或對外 IP 也可以;不分內網、外網。安裝主機服務不會產生 HTTPS 位址(ADR-0035)。
_Avoid_: Tailscale 位址、Serve 位址、直連位址

**HTTPS 埠**(HTTPS port):
`purrdr tailscale set` 經 Tailscale Serve 對 tailnet 公開的埠，決定該 HTTPS 位址的埠號(443 時位址不帶埠號，其他埠要帶,例如 `https://my-mac.tailnet.ts.net:8443`)。只在用 Tailscale Serve 時存在，與安裝無關(ADR-0035);與主機服務在本機聽的埠是兩回事。
_Avoid_: Serve 埠、本機埠、Port(單獨說 port 指 SSH 的埠)

**TLS 監聽**(TLS listener):
主機服務自己做 TLS、對外(所有網路介面)監聽的埠，只在 `purrdr https set` 之後開啟，只提供 app 連線、配對與撤銷;本機路由不在上面。只有一個埠、一把金鑰,服務所有以 `purrdr https set` 加的位址(ADR-0044)。與 127.0.0.1 的本機監聽是兩回事(ADR-0036)。
_Avoid_: 對外埠、公開埠、HTTPS 埠(那是 Tailscale Serve 的)

**TLS 指紋**(TLS fingerprint):
主機 TLS 公鑰(SPKI)的 SHA-256,由配對 QR 帶給 app 釘選;app 之後只認這把公鑰，不經系統 CA。換位址不變，只有 `purrdr https rotate` 換金鑰才變，變了要重新配對(ADR-0036)。與主機身分指紋(簽章挑戰用)、中繼的主機公鑰指紋都是不同的東西。
_Avoid_: 憑證指紋、主機指紋

**Tailscale 設定**(Tailscale setup):
以 `purrdr tailscale set` 讓主機服務經 Tailscale Serve 取得 HTTPS 位址的設定，可有可無，與安裝主機服務分開;`purrdr tailscale off` 只移除 Purrdr 自己設的 serve。中繼模式與 SSH 都不需要它(ADR-0035)。
_Avoid_: 直連設定、Tailscale 安裝

**Tailscale 登入**(Tailscale sign-in):
主機的 Tailscale SSH 要使用者先在瀏覽器登入 Tailscale,才讓那一次 SSH 繼續(ADR-0045)。使用者打開的那一頁是登入頁。與 Tailscale 設定無關;主機服務不參與。
_Avoid_: Tailscale 驗證、重新授權

**標準安裝／自訂安裝**(Standard install／Custom install):
安裝主機服務的兩種走法。標準安裝直接套用建議的設定(預設值，已安裝過時沿用上次的設定);自訂安裝由使用者逐項調整後才安裝。兩種安裝完成後的主機服務沒有差別。
_Avoid_: 快速安裝／進階安裝、預設安裝

**協定契約**(Protocol contract):
主機服務與 app 之間訊息的相容規則：已發行的 app 認得的欄位、型別、列舉值與訊息種類只增不改。每個 app 版本線的協定凍結在 `protocol/compat/<版本>/`，由相容測試驗證。
_Avoid_: API 版本、協定版本(那是 hello 的 `protocol_version` 欄位)

**功能契約**(Feature contract):
新訊息不靠改協定，而靠主機服務在 `welcome.features` 回報功能名稱:app 只在名稱出現時才用對應的新訊息;沒出現就隱藏功能並提示更新主機服務。早於這個做法、沒有功能名稱的訊息,中繼 client 看 `welcome.host_service_version` 判斷。
_Avoid_: 能力協商、feature flag

**主機檔案管理**(Host file management):
在手機上瀏覽、下載、上傳、刪除、重新命名、新增資料夾、移動、複製與編輯主機檔案(`files.*`,ADR-0031)。範圍是**允許的根目錄**(預設家目錄,只能在主機上以 `purrdr file-roots` 增減,手機不能改),排除清單項目不出現也不可讀寫;與**主機取檔**(`file.stat`／`file.read`,只限 Agent 碰過的路徑)是兩種權限、兩套範圍。詞彙以 purrdr.ios 的 GLOSSARY 為準。
_Avoid_: 檔案同步、SFTP、遠端桌面、主機取檔(那是只限 Agent 碰過檔案的另一個能力)

**允許的根目錄**(Allowed root):
主機檔案管理能動的資料夾;所有 `files.*` 路徑解析 symlink 後都必須在其中一個之內。`files.roots` 唯讀回清單。
_Avoid_: 白名單、掛載點、工作目錄(那是 Agent 的)

**檔案版本**(File version):
`files.*` 用來偵測檔案中途被改的不透明字串,有兩種、互不比對:**下載版本**是「大小-修改時間奈秒」,**文字檔版本**是文字內容的 SHA-256。app 只能把收到的版本原樣帶回同一種訊息(ADR-0031)。
_Avoid_: ETag、revision、hash(兩種不都是雜湊)

## 配對與裝置

**配對碼**(Pairing code):
主機配對指令產生、隨 QR code 顯示的一次性短碼(例如 `K7QM-2XPA`),幾分鐘內有效、用過即作廢;app 用它換裝置權杖。
_Avoid_: PIN、OTP、密碼

**裝置權杖**(Device token):
連線配對後，主機服務發給某支裝置的憑證;每台主機一組，存在該裝置的 Keychain,可撤銷、可設成唯讀，永不同步。
_Avoid_: API key、Session token、Pairing token、APNs token(那是推播用的)

**待核准**(Pending approval):
配對碼兌換後，裝置權杖先不能用，要由一支已核准且非唯讀的裝置核准，或在執行中的主機終端機輸入驗證碼(終端機核准);主機上沒有已核准裝置時(第一台)只能用終端機核准，沒有人能核准就不能配對(ADR-0032、ADR-0043)。已經登入 SSH 的配對不需要核准。待核准的權杖只能查詢自己的核准狀態，其他請求一律被拒;10 分鐘沒核准就作廢，被拒絕或作廢的權杖立即失效。只給認得這個流程、明確帶 `device_approval` 的 app;較舊的 app 沒帶，不能新配對、要先更新 app;已經配對的照常使用(ADR-0043)。
_Avoid_: 審核、授權碼、邀請

**驗證碼**(Verification code):
待核准時的 6 位數，只顯示在待核准的新裝置畫面上。由主機服務與新裝置各自算出、綁定這次連線(純中繼是加密連線，HTTPS 是位址與釘選的公鑰;ADR-0043);舊版裝置的由主機服務隨機產生並告訴它。不送給核准的裝置;核准的人要看著新裝置，把畫面上的 6 位數輸入核准裝置，app 帶回，主機服務核對，錯 5 次這筆作廢。不是配對碼，也不是憑證。
_Avoid_: PIN、OTP、配對碼

**已配對裝置**(Paired device):
和某台主機完成連線配對、持有那台主機已核准裝置權杖的裝置(待核准、被拒絕、作廢的不算);在 app 主機首頁「主機服務」區的「已配對裝置」展開列出(HTTPS 主機)，可撤銷別支裝置;這支裝置沒有撤銷與移除動作,移除主機只有首頁最底一個入口。名稱由 app 在配對時給,之後握手可以更新自己這一筆。每筆另有最後連線時間與「授權時的連線傳輸」。
_Avoid_: 已配對的裝置(畫面一律用「已配對裝置」)、通知裝置(那是推播配對的裝置)、Session、Client

## Agent 與對話

**完整程度**(Approval completeness):
手機與桌面版看得到的核准內容是不是全部:完整、被截短(太長,或 Agent 在畫面上收合)、一部分在終端機畫面外、讀不到。只要有任何一行沒讓使用者看到,或無法確定全部看到,就不是完整。由主機判斷,跟著核准請求送出。
_Avoid_: 可信度、風險等級

**Bot**:
Orca 裡使用者建立、有名字與自己資料夾工作區的 Agent。開在那個工作區的聊天畫面對話都是它的,巡視等背景工作各自一段也算。清單另外回報一段對話是 Bot 的、Bot 群組成員的,還是(不帶)一般聊天;終端機對話與判斷不出來的都不帶。
_Avoid_: 子 Agent、機器人

**Bot 群組**(bot group):
Orca 裡幾個 bot 共用的聊天室,底下可以有討論串。每個成員在群組與每個討論串各有自己的對話。
_Avoid_: 團隊、頻道

**在群組發言**(post to group):
從成員的對話把訊息貼到它的 Bot 群組,整個群組都看得到;沒有指名時由那個成員回答。與只傳給一個 Agent 的送訊息不同。

**項目提問**(Item question):
Bot 放在自己「需要你」項目上、要使用者決定的題目,不在對話裡。掛在擁有那個項目的對話上,和對話中的提問是同一種提問;有還沒回答的,那段對話就是「需要你」。回答是項目上的一則回覆,Orca 再寄給 Bot(raychiutw/purrdr.host#627)。沒有題目與選項的「需要你」項目不算。
_Avoid_: 待辦、工單、Bot 通知

**Agent 訊息**(Agent message):
不是使用者說的話:Agent 之間互相寄的信與交辦、群組裡別的 bot 點名、背景回報,以及來源自己開始的工作(例如 Orca 的巡視)。分成收到與寄出,可能帶對方名稱與主旨。來源有欄位時只看欄位,不從文字猜;沒有欄位時只認來源自己寫的固定開頭。
_Avoid_: 使用者訊息、系統訊息、信封(那是 Orca 包在外面的文字)

**安靜回覆**(Quiet reply):
Agent 表示這一輪沒有要說的話,整則回覆只有 `NO_REPLY`。
_Avoid_: 空白訊息、沒有回應

**建議提示詞**(Suggested prompt):
Agent 回完後建議使用者說的下一句,由 Agent 產生。只供使用者放進輸入框,不會自己送出;換掉或拿掉都由主機回報。
_Avoid_: 自動完成、下一步、草稿

**子 Agent**(Subagent):
Agent 為了一件工作另外啟動的 Agent,有自己的對話,做完把結果交回。主 Agent 可以等它做完,也可以讓它在背景跑。
_Avoid_: 子代理、Bot(Orca 裡使用者自己建立的 Agent)

**背景 Agent**(Background Agent):
主 Agent 不等它做完、還在跑的子 Agent。主回合停下來之後它仍可能繼續,可以全部停止或只停一個。Agent 在背景跑的指令不是背景 Agent。
_Avoid_: 背景子代理、背景工作(包含背景指令)

**背景工作**(Background work):
一段對話裡還在跑的子 Agent、背景指令與其他工作(例如 Workflow)的總稱。數量分成確定沒有、有幾個、不知道三種;不知道不能當成沒有。停止一輪時可能一起停,也可能留著。
_Avoid_: 背景任務、背景 Agent(只有子 Agent)

**Workflow**:
Claude Code 依腳本分階段執行的一件工作,一次可以動用許多子 Agent;有自己的進度與結果,不是一段對話。
_Avoid_: 流程、排程、GitHub Actions 的 workflow

**You Should Know 註記**(You Should Know note):
Claude Code 的 You Should Know 外掛替一個聊天留下、提醒使用者知道或做決定的一句話,可以略過或進一步了解。內容由外掛產生,主機只交出原文與版本。
_Avoid_: 通知、提醒、備註

**Agent 來源**(Agent source):
主機服務取得 Agent 對話的工具:herdr、Orca 等。使用者啟用的來源合成一份 Agent 清單,各來源的狀態(可用、沒有啟動、需要重新連接、版本不支援)分開回報(ADR-0042)。檔案與 Git 變更的資料夾、忙碌檢查、session 清單、通知看的是所有來源,不以 herdr 為前提(#543)。
_Avoid_: Provider、Backend、整合

**專案**(Project):
Orca 裡的一個 repo;新增對話時先選它。只列在這台主機上的。Orca 自己也把幾個 repo 的集合叫 project,建立 Bot 時才用到,這裡不叫專案。
_Avoid_: Workspace(herdr 的)、資料夾

**工作區**(Project workspace):
專案底下一個可以開對話的資料夾,通常是 repo 本身或它的一個 worktree。可以在新增對話時一起建立。
_Avoid_: Workspace(herdr 的一組 Tab)、分支

**專案對話**(Project chat):
在 Orca 某個專案的工作區裡開的對話,打開時是聊天畫面或命令列。與 Bot 的對話、Bot 群組不同。
_Avoid_: Bot、終端機

**一般聊天**(Plain chat):
在 Orca 開、不屬於任何專案與 Bot 的對話,資料夾由使用者在 Orca 設定。在 herdr 是在資料夾或 Workspace 開的新聊天。
_Avoid_: 專案對話、浮動工作區

**對話參照**(Conversation reference):
主機發給一條連線、代表其他 Agent 來源一段對話的不透明值。只在那條連線有效,重連後要從清單重新取得;對話換掉或不在清單上就失效(ADR-0042)。
_Avoid_: Session id、對話路徑

**對話紀錄**(Transcript):
Agent 自己寫在主機上的對話檔，app 從這裡讀出對話內容。格式由各 agent 自訂，不是公開 API。
_Avoid_: Log、History

**來源位置**(Tool output source):
訊息裡被截斷的工具結果帶的不透明字串(`toolResult.source`),app 不解析、原樣帶回 `conversation.tool_output`，主機服務用它回到對話紀錄找回原文(raychiutw/purrdr.host#200)。只能指向該對話紀錄檔內的一行與其中第幾個工具結果，驗證碼是完整性檢查(沒有金鑰的雜湊，不是防偽，授權另在驗證 `path` 的呼叫端):前半綁定路徑、位置、長度、序號，讀檔之前先比對;後半再綁定行內容，欄位被改壞或對話紀錄已被改寫就失效。單行上限 8 MiB，單頁最小 4 KiB。
_Avoid_: 路徑、檔案偏移(app 看不到也不該依賴這些)

**事件日誌**(Event log):
已廢止(ADR-0024 取代 ADR-0019)。曾規劃為主機服務保存的有序號對話事件;現在聊天直接讀對話紀錄，不另存副本。
_Avoid_: 新程式碼與文件不再使用這個詞

**即時層**(Live layer):
對話紀錄之上、只送「正在生成的回覆」草稿與即時狀態的一層(`conversation.live`,raychiutw/purrdr.host#206)。目前只有 Codex:主機服務當 Codex TUI 所用的**共用 daemon** 的另一個 client,只加入 daemon 已載入的 thread,絕不自己啟動 Agent 或 app-server。不保存任何東西;斷了就以對話紀錄為準重新同步。daemon 的核准與提問不屬於即時層:主機服務另以常駐連線把它們轉成 Agent 請求(raychiutw/purrdr.host#211),不必開著對話;daemon 的核准回覆沒有理由欄位,拒絕理由是另以 `turn/steer` 送進同一輪的使用者訊息。
_Avoid_: 串流通道、事件日誌(已廢止)、主機啟動模式

**共用 daemon**(Shared app-server daemon):
Codex 0.157.0 起 TUI 預設連的同一使用者的 `codex app-server` 背景程序,control socket 在 `$CODEX_HOME/app-server-control/app-server-control.sock`;TUI 以 `--no-daemon` 啟動時不用它。由 Codex 自己啟動,主機服務只連、不啟動。daemon 繼承的是「最先啟動它的那個 herdr Pane」的環境,連它的其他 Pane 的 session 會被 herdr 報成那個 Pane(認錯),所以 Codex 啟動器(raychiutw/purrdr.host#147、#165)在 Pane 裡預設加 `--no-daemon`;只有 macOS 且 Codex `config.toml` 的 `[tui] terminal_title` 已含 `thread-id`(Pane 標題對應,ADR-0028)才省略、連 daemon,而且啟動後標題一直沒出現 thread ID 時下次啟動會回到 `--no-daemon`(raychiutw/purrdr.host#230)。不連 daemon 時跑 session 的就是 TUI,Pane 身分本來就在,不需要以 `-c` 注入。
_Avoid_: app server(單說時分不清是 daemon 還是 TUI 內建的)、Codex server

**Pane 標題對應**(Pane title mapping):
主機服務以 Codex 寫在 Pane 終端機標題裡的 thread ID 前綴,判斷「這個 Pane 是 daemon 裡哪一段 thread」;對不上或有歧義就是未綁定,不猜(raychiutw/purrdr.host#217,ADR-0028)。不採用 herdr 回報的 `agent_session`,因為共用 daemon 會讓它認錯。
_Avoid_: Pane 綁定(與 herdr 的 `agent_session` 混淆)、thread 推測

**自訂答案**(Custom answer):
使用者對提問(`agent_request` 的 question)在選項之外自行輸入的答案(`question.answer` 的 `text`)。題目的 `allow_other` 說明這題能不能自訂:`false` 表示不能,省略表示可以;只是給 app 的提示,不能自訂的題目收到自訂答案時主機服務仍然拒絕。
_Avoid_: 其他(Other)、自由輸入

**Agent hook**(Agent hook):
裝在 Agent 設定裡、在特定時刻通知主機服務的掛勾;只對 herdr Pane 內的 session 生效(purrdr.ios#ADR-0020)。
_Avoid_: 主機外掛(那是 herdr 的 plugin)、Watcher

**主機外掛**(Host plugin):
裝在主機 herdr 上的 plugin,在 Agent 狀態改變時通知 Purrdr 後台。是推播的選用元件，聊天與終端機不需要它。
_Avoid_: Watcher、Daemon、Agent(會跟 Agent 混淆)

**登入 Shell**(Login shell):
主機服務以 PTY 持有的主機使用者自己的 Shell(Unix 是 `$SHELL -l`),app 只 attach／detach 並送按鍵 bytes，不能指定要執行的程式(ADR-0010 2026-12-05 更新)。與 Pane 終端機不同:它不經 herdr，由主機服務持有，每支裝置最多 3 個、只有開它的裝置看得到。
_Avoid_: 遠端指令執行(主機服務不執行 app 傳來的指令字串)、SSH session

**Shell 活動**(Shell activity):
純終端機 Pane(沒有 Agent)目前是 `idle`(回到 shell 提示字元)還是 `working`(有指令在前景執行)。主機服務定期問 herdr 前景程序群組判斷，結果只存記憶體;跑了一陣子的指令回到 shell 時沿用 Agent 的 `done` 推播(raychiutw/purrdr.host#203)。靜音清單對 shell 完成推播無效(靜音比對 Agent 的 session，純 shell Pane 沒有),改由每支配對裝置的 `notify_shell_done` 開關控制(配對檔 `shell_done=off` 為關，預設開;`welcome.features` 的 `push_shell_done`;raychiutw/purrdr.host#246);關閉後 `shell_activity` 照常回報，約 10 秒的門檻固定。
_Avoid_: 指令狀態、Agent 狀態(`agent_status` 對純終端機 Pane 固定是 `unknown`，兩者分開)

**終端機 model**(Terminal model):
主機服務替一個 Pane 在記憶體裡維護的 headless 終端機畫面與歷史(ADR-0025),app 以 `pane.terminal.replay` 取回。整台主機最多 16 份，滿了拒絕新增、不淘汰;歷史最多 10,000 行，寬的 Pane 依每份約 20 MiB 的預算縮小。不落地。
_Avoid_: scrollback 快取、終端機紀錄(不是落地的紀錄)

**輸入模式**(Input modes):
終端機裡的程式以控制序列設定、決定按鍵要編成哪種 bytes 的狀態:DECCKM(application cursor)、application keypad、Kitty 鍵盤協定旗標、bracketed paste、滑鼠回報等。主機服務只在**登入 Shell** 解析得到(PTY 原始輸出)，變動時以 `shell.input_modes` 推給 app;herdr Pane 的畫面更新不帶這些序列，拿不到(ADR-0025,raychiutw/purrdr.host#209)。
_Avoid_: 鍵盤模式(會跟 app 的鍵盤 UI 混淆)、終端機設定(不是使用者設定)

**常駐觀察者**(Resident observer):
主機服務替每個 Pane 常駐的一條唯讀 `herdr terminal session observe`,沒有 app 開終端機串流時也把畫面餵進終端機 model(ADR-0025);有串流開著時它的畫面丟棄，以串流為準。隨 Agent 觀察者的 pane 訂閱補起、收掉。
_Avoid_: Agent 觀察者(那是追 Agent 狀態的常駐 task)、watcher
