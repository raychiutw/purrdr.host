//! 假的 Purrdr 後台(本機 HTTP):記下 `POST /v1/push` 的本文，依密鑰回指定的狀態碼與本文(預設 200)。
//! 錯誤本文的形狀同 raychiutw/purrdr.server:`{"error": {"code", "message"}}`。

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

type Received = Arc<Mutex<Vec<(String, Value)>>>;
type StatusByKey = Arc<Mutex<BTreeMap<String, (u16, Option<String>)>>>;

/// 測試結束(drop)時停止的假後台。
pub struct FakePushBackend {
    address: String,
    received: Received,
    status_by_key: StatusByKey,
    stopped: Arc<AtomicBool>,
    legacy: Arc<AtomicBool>,
    rejected: Received,
    rejected_agents: Arc<Mutex<Vec<String>>>,
    rejected_fields: Arc<Mutex<Vec<String>>>,
}

impl FakePushBackend {
    pub fn start() -> FakePushBackend {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let received: Received = Arc::default();
        let status_by_key: StatusByKey = Arc::default();
        let stopped = Arc::new(AtomicBool::new(false));
        let legacy = Arc::new(AtomicBool::new(false));
        let rejected: Received = Arc::default();
        let rejected_agents: Arc<Mutex<Vec<String>>> = Arc::default();
        let rejected_fields: Arc<Mutex<Vec<String>>> = Arc::default();
        let thread_context = Context {
            received: received.clone(),
            status_by_key: status_by_key.clone(),
            legacy: legacy.clone(),
            rejected: rejected.clone(),
            rejected_agents: rejected_agents.clone(),
            rejected_fields: rejected_fields.clone(),
        };
        let thread_stopped = stopped.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_stopped.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    respond(stream, &thread_context);
                }
            }
        });
        FakePushBackend {
            address,
            received,
            status_by_key,
            stopped,
            legacy,
            rejected,
            rejected_agents,
            rejected_fields,
        }
    }

    /// 模擬舊後台:不認得這個欄位(例如 `preview`),帶它的請求回 400 `invalid_request`，不算收到。
    pub fn reject_field(&self, field: &str) {
        self.rejected_fields.lock().unwrap().push(field.to_owned());
    }

    /// 模擬舊後台:不認得 `expiresAt`(未知欄位)，帶它的請求回 400 `invalid_request`，不算收到。
    pub fn reject_expires_at(&self) {
        self.legacy.store(true, Ordering::SeqCst);
    }

    /// 模擬舊後台:不認得這個 Agent 代號(例如 `agy`),帶它的請求回 400 `invalid_request`，不算收到。
    pub fn reject_agent(&self, agent: &str) {
        self.rejected_agents.lock().unwrap().push(agent.to_owned());
    }

    /// 被舊後台模式擋下(400)的請求本文。
    pub fn rejected_bodies(&self) -> Vec<Value> {
        self.rejected.lock().unwrap().iter().map(|(_, body)| body.clone()).collect()
    }

    /// 配對檔的 `endpoint=`。
    pub fn endpoint(&self) -> String {
        format!("{}/v1/push", self.address)
    }

    /// 帶這把密鑰的請求回 `status`(本文是預設的)。
    pub fn respond_to_key(&self, key: &str, status: u16) {
        self.status_by_key.lock().unwrap().insert(key.to_owned(), (status, None));
    }

    /// 帶這把密鑰的請求回 `status` 與 `body`。
    pub fn respond_to_key_with(&self, key: &str, status: u16, body: &str) {
        self.status_by_key.lock().unwrap().insert(key.to_owned(), (status, Some(body.to_owned())));
    }

    /// 收到的請求(路徑、JSON 本文;本文不含 `expiresAt`,到期時間用 `bodies_with_expiry` 看)。
    pub fn received(&self) -> Vec<(String, Value)> {
        self.received_with_expiry()
            .into_iter()
            .map(|(path, mut body)| {
                if let Some(fields) = body.as_object_mut() {
                    fields.remove("expiresAt");
                }
                (path, body)
            })
            .collect()
    }

    /// 收到的請求(含 `expiresAt`)。
    pub fn received_with_expiry(&self) -> Vec<(String, Value)> {
        self.received.lock().unwrap().clone()
    }

    /// 收到的本文(不含 `expiresAt`)。
    pub fn bodies(&self) -> Vec<Value> {
        self.received().into_iter().map(|(_, body)| body).collect()
    }

    /// 收到的本文(含 `expiresAt`)。
    pub fn bodies_with_expiry(&self) -> Vec<Value> {
        self.received_with_expiry().into_iter().map(|(_, body)| body).collect()
    }
}

impl Drop for FakePushBackend {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.address.trim_start_matches("http://"));
    }
}

struct Context {
    received: Received,
    status_by_key: StatusByKey,
    legacy: Arc<AtomicBool>,
    rejected: Received,
    rejected_agents: Arc<Mutex<Vec<String>>>,
    rejected_fields: Arc<Mutex<Vec<String>>>,
}

fn respond(mut stream: TcpStream, context: &Context) {
    let (received, status_by_key) = (&context.received, &context.status_by_key);
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.is_empty() {
        return;
    }
    let mut content_length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; content_length];
    let _ = reader.read_exact(&mut body);
    let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    // 主機心跳(/v1/heartbeat,#99)與推播無關:不記入、不套用依密鑰設定的狀態，一律回「還需要」。
    if path == "/v1/heartbeat" {
        let response_body = r#"{"needed":true}"#;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response_body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(response_body.as_bytes());
        return;
    }
    let unknown_agent = json["agent"]
        .as_str()
        .is_some_and(|agent| context.rejected_agents.lock().unwrap().iter().any(|rejected| rejected == agent));
    let unknown_field = context.rejected_fields.lock().unwrap().iter().any(|field| json.get(field.as_str()).is_some());
    if unknown_agent || unknown_field || context.legacy.load(Ordering::SeqCst) && json.get("expiresAt").is_some() {
        let response_body = r#"{"error":{"code":"invalid_request","message":"Unknown field: expiresAt."}}"#;
        let head = format!(
            "HTTP/1.1 400 X

Content-Type: application/json

Content-Length: {}

Connection: close



",
            response_body.len()
        );
        context.rejected.lock().unwrap().push((path, json));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(response_body.as_bytes());
        return;
    }
    let (status, configured_body) = json["key"]
        .as_str()
        .and_then(|key| status_by_key.lock().unwrap().get(key).cloned())
        .unwrap_or((200, None));
    received.lock().unwrap().push((path, json));
    let response_body = configured_body.unwrap_or_else(|| {
        if status == 200 {
            r#"{"delivered":true}"#.to_owned()
        } else {
            r#"{"error":{"code":"pairing_revoked","message":"This pairing was revoked."}}"#.to_owned()
        }
    });
    // 3xx 時轉址回同一個路徑(測試主機服務不跟隨轉址)。
    let location = if (300..400).contains(&status) { "Location: /v1/push\r\n" } else { "" };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n",
        response_body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(response_body.as_bytes());
}

/// 在 `home` 寫一組推播配對(`~/.purrdr/push-<device>/pairing`)。
pub fn pair_home(home: &std::path::Path, device: &str, endpoint: &str, key: &str) {
    let directory = home.join(".purrdr").join(format!("push-{device}"));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("pairing"),
        format!(
            "purrdr-push 1
endpoint={endpoint}
key={key}
"
        ),
    )
    .unwrap();
}

impl FakePushBackend {
    /// 等到至少收到 `count` 則(卡死的保險給 120 秒,負載下不會誤判);回目前收到的本文(不含 `expiresAt`)。
    pub fn wait_for_bodies(&self, count: usize) -> Vec<Value> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while self.bodies().len() < count && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        self.bodies()
    }

    /// 給還在送的推播一點時間落地之後，回收到的本文。只給「由 herdr 事件驅動、沒有可觀察的完成訊號」的測試用
    /// (做完一輪才查用量);請求驅動的測試用 `bodies_settled`(#354)。
    pub fn bodies_after_settling(&self) -> Vec<Value> {
        std::thread::sleep(std::time::Duration::from_millis(600));
        self.bodies()
    }

    /// 回收到的本文(用來斷言「沒有再送」)。呼叫前要先等主機服務的背景送出做完(`support::blocking_work_settled`),
    /// 不再靠 sleep 給推播落地的時間(#354)。
    pub fn bodies_settled(&self) -> Vec<Value> {
        self.bodies()
    }
}
