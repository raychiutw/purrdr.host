//! 長輸出分頁讀取(raychiutw/purrdr.host#200、父票 raychiutw/purrdr.ios#888):工具結果被截斷時帶 `truncated` 與不透明的
//! 來源位置,app 以 `conversation.tool_output` 分頁讀全文,單頁上限 1 MiB,每頁照樣遮蔽機密。
//! 以真正的 WebSocket client 連主機服務,背後是錄製 snapshot 的假 herdr 與暫存家目錄裡的對話紀錄。

use crate::support;

use std::path::PathBuf;

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, TestHostService, recorded, start_service_with_transcripts};
use tempfile::TempDir;

const CLAUDE_SESSION: &str = "00000000-0000-0000-0000-000000000001";
const CLAUDE_PROJECT_FOLDER: &str = "-Users-demo-Projects-garden-journal";
const MIB: usize = 1 << 20;

struct Fixture {
    home: TempDir,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let herdr = FakeHerdr::start(vec![
            ("ping", recorded("ping.ndjson")),
            ("session.snapshot", recorded("session.snapshot.ndjson")),
        ])
        .await;
        let service = start_service_with_transcripts(
            herdr.socket.clone(),
            TranscriptEnvironment {
                home: Some(home.path().to_owned()),
                ..TranscriptEnvironment::default()
            },
        )
        .await;
        Fixture { home, _herdr: herdr, service }
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = relative.split('/').fold(self.home.path().to_owned(), |path, component| path.join(component));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn transcript(&self, content: &str) -> PathBuf {
        self.write(&format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{CLAUDE_SESSION}.jsonl"), content)
    }

    fn subagent_transcript(&self, name: &str, content: &str) -> PathBuf {
        self.write(
            &format!(".claude/projects/{CLAUDE_PROJECT_FOLDER}/{CLAUDE_SESSION}/subagents/{name}.jsonl"),
            content,
        )
    }

    async fn locate(&self) -> (TestClient, String) {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        let located = client
            .request(json!({"type": "transcript.locate", "request_id": "r1", "session": {"kind": "id", "value": CLAUDE_SESSION}, "header": false}))
            .await;
        let path = located["path"].as_str().unwrap_or_else(|| panic!("{located}")).to_owned();
        (client, path)
    }
}

fn user_line(uuid: &str, text: &str) -> String {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-03T01:00:00.000Z", "message": {"role": "user", "content": text}}).to_string() + "\n"
}

fn tool_result_line(uuid: &str, call_id: &str, output: &str) -> String {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-03T01:00:02.000Z",
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": call_id, "content": output}]}})
    .to_string()
        + "\n"
}

/// 兩個工具結果在同一行(同一則訊息的兩個 toolResult 片段)。
fn two_results_line(uuid: &str, first: &str, second: &str) -> String {
    json!({"type": "user", "uuid": uuid, "timestamp": "2026-12-03T01:00:02.000Z",
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "ta", "content": first},
            {"type": "tool_result", "tool_use_id": "tb", "content": second}]}})
    .to_string()
        + "\n"
}

fn open(request_id: &str, stream_id: &str, path: &str) -> Value {
    json!({"type": "conversation.open", "request_id": request_id, "stream_id": stream_id, "path": path, "limit": 50})
}

fn tool_output(request_id: &str, path: &str, source: &str, offset: Option<u64>, max_bytes: Option<u64>) -> Value {
    let mut request = json!({"type": "conversation.tool_output", "request_id": request_id, "path": path, "source": source});
    if let Some(offset) = offset {
        request["offset"] = json!(offset);
    }
    if let Some(max_bytes) = max_bytes {
        request["max_bytes"] = json!(max_bytes);
    }
    request
}

/// 開啟對話後,頁裡所有 toolResult 片段(依出現順序)。
async fn tool_results(client: &mut TestClient, path: &str) -> Vec<Value> {
    let reply = client.request(open("o1", "s1", path)).await;
    assert_eq!(reply["type"], "conversation.open.result", "{reply}");
    let parts: Vec<Value> = reply["page"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|text| {
            let message: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
            message["parts"].as_array().unwrap().clone()
        })
        .filter(|part| part["type"] == "toolResult")
        .collect();
    client
        .request(json!({"type": "conversation.close", "request_id": "c1", "stream_id": "s1"}))
        .await;
    parts
}

/// 從 `offset` 起依 next_offset 讀完全文;回傳每一頁的文字。
async fn read_all(client: &mut TestClient, path: &str, source: &str, max_bytes: Option<u64>) -> Vec<String> {
    let mut pages = Vec::new();
    let mut offset = 0;
    loop {
        let reply = client.request(tool_output("p", path, source, Some(offset), max_bytes)).await;
        assert_eq!(reply["type"], "conversation.tool_output.result", "{reply}");
        assert_eq!(reply["offset"], offset, "{reply}");
        pages.push(reply["text"].as_str().unwrap().to_owned());
        match reply["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset, "分頁沒有進展:{reply}");
                offset = next;
            }
            None => return pages,
        }
    }
}

fn assert_error(reply: &Value, code: &str) {
    assert_eq!(reply["type"], "error", "{reply}");
    assert_eq!(reply["code"], code, "{reply}");
}

/// 中文與 ASCII 混合的長文字(多位元組字元,測分頁不切在字元中間)。
fn long_text(bytes_at_least: usize) -> String {
    let mut text = String::new();
    let mut index = 0;
    while text.len() < bytes_at_least {
        text.push_str(&format!("第{index}行 output line {index}\n"));
        index += 1;
    }
    text
}

// MARK: - 截斷標記與來源位置

#[tokio::test]
async fn a_truncated_tool_result_carries_truncated_and_an_opaque_source_while_a_short_one_carries_neither() {
    let fixture = Fixture::start().await;
    let long = long_text(20_000);
    fixture.transcript(&(user_line("u1", "跑一下") + &tool_result_line("t1", "ta", &long) + &tool_result_line("t2", "tb", "short output")));
    let (mut client, path) = fixture.locate().await;

    let parts = tool_results(&mut client, &path).await;

    assert_eq!(parts.len(), 2, "{parts:?}");
    assert_eq!(parts[0]["truncated"], true, "{}", parts[0]);
    assert!(parts[0]["source"].as_str().is_some_and(|source| !source.is_empty()), "{}", parts[0]);
    assert!(parts[0]["text"].as_str().unwrap().ends_with('…'));
    assert!(parts[1].get("truncated").is_none() && parts[1].get("source").is_none(), "{}", parts[1]);
}

#[tokio::test]
async fn a_truncated_tool_result_appended_while_following_also_carries_a_source() {
    let fixture = Fixture::start().await;
    let transcript = fixture.transcript(&user_line("u1", "跑一下"));
    let (mut client, path) = fixture.locate().await;
    let opened = client.request(open("o1", "s1", &path)).await;
    assert_eq!(opened["type"], "conversation.open.result", "{opened}");
    let long = long_text(20_000);
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(tool_result_line("t1", "ta", &long).as_bytes()).unwrap();
    }

    let update = client.receive().await;

    assert_eq!(update["type"], "conversation.update", "{update}");
    let message: Value = serde_json::from_str(update["page"]["messages"][0].as_str().unwrap()).unwrap();
    let source = message["parts"][0]["source"].as_str().unwrap_or_else(|| panic!("{message}")).to_owned();
    let pages = read_all(&mut client, &path, &source, None).await;
    assert_eq!(pages.concat(), long);
}

// MARK: - 分頁讀全文

#[tokio::test]
async fn paging_reads_the_whole_text_and_no_page_exceeds_one_mib() {
    let fixture = Fixture::start().await;
    let long = long_text(5 * MIB / 2);
    fixture.transcript(&(user_line("u1", "跑") + &tool_result_line("t1", "ta", &long)));
    let (mut client, path) = fixture.locate().await;
    let source = tool_results(&mut client, &path).await[0]["source"].as_str().unwrap().to_owned();

    let pages = read_all(&mut client, &path, &source, None).await;

    assert!(pages.len() >= 3, "2.5 MiB 至少要 3 頁:{}", pages.len());
    assert!(pages.iter().all(|page| page.len() <= MIB), "有頁超過 1 MiB");
    assert_eq!(pages.concat(), long);
}

#[tokio::test]
async fn max_bytes_above_one_mib_is_clamped_and_small_pages_never_split_a_character() {
    let fixture = Fixture::start().await;
    let long = long_text(3 * MIB / 2);
    fixture.transcript(&tool_result_line("t1", "ta", &long));
    let (mut client, path) = fixture.locate().await;
    let source = tool_results(&mut client, &path).await[0]["source"].as_str().unwrap().to_owned();

    let first = client.request(tool_output("p1", &path, &source, None, Some(64 * MIB as u64))).await;
    assert_eq!(first["type"], "conversation.tool_output.result", "{first}");
    assert!(first["text"].as_str().unwrap().len() <= MIB);
    assert!(first["next_offset"].as_u64().is_some());
    assert_eq!(first["total_bytes"], long.len());

    let small = client.request(tool_output("p2", &path, &source, Some(0), Some(7))).await;
    // 太小的 max_bytes 抬到最小頁 4 KiB(不讓幾個 bytes 的頁面放大 CPU);頁界落在多位元組字元中間時往前退到字元邊界。
    let small_text = small["text"].as_str().unwrap();
    assert!((4093..=4096).contains(&small_text.len()), "{}", small_text.len());
    let next = small["next_offset"].as_u64().unwrap();
    assert_eq!(next as usize, small_text.len());
    let following = client.request(tool_output("p3", &path, &source, Some(next), Some(7))).await;
    assert_eq!(following["type"], "conversation.tool_output.result", "下一頁從字元邊界開始:{following}");
}

#[tokio::test]
async fn the_second_tool_result_in_one_message_is_addressed_by_its_own_source() {
    let fixture = Fixture::start().await;
    let (first, second) = (format!("FIRST {}", long_text(9_000)), format!("SECOND {}", long_text(9_000)));
    fixture.transcript(&two_results_line("t1", &first, &second));
    let (mut client, path) = fixture.locate().await;
    let parts = tool_results(&mut client, &path).await;
    assert_eq!(parts.len(), 2);

    let one = read_all(&mut client, &path, parts[0]["source"].as_str().unwrap(), None).await.concat();
    let two = read_all(&mut client, &path, parts[1]["source"].as_str().unwrap(), None).await.concat();

    assert_eq!((one, two), (first, second));
}

#[tokio::test]
async fn an_offset_that_is_inside_a_character_or_past_the_end_is_refused() {
    let fixture = Fixture::start().await;
    let long = long_text(20_000);
    fixture.transcript(&tool_result_line("t1", "ta", &long));
    let (mut client, path) = fixture.locate().await;
    let source = tool_results(&mut client, &path).await[0]["source"].as_str().unwrap().to_owned();

    // 開頭是「第」(3 bytes),1 在字元中間。
    assert_error(&client.request(tool_output("p1", &path, &source, Some(1), None)).await, "invalid_message");
    assert_error(
        &client.request(tool_output("p2", &path, &source, Some(long.len() as u64 + 1), None)).await,
        "invalid_message",
    );
    let at_end = client.request(tool_output("p3", &path, &source, Some(long.len() as u64), None)).await;
    assert_eq!(at_end["text"], "", "{at_end}");
    assert!(at_end.get("next_offset").is_none());
}

// MARK: - 機密遮蔽

const GITHUB_TOKEN: &str = "ghp_AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
const AWS_KEY: &str = "AKIAABCDEFGHIJKLMNOP";

#[tokio::test]
async fn every_page_is_redacted_including_a_secret_cut_across_two_pages() {
    let fixture = Fixture::start().await;
    // 機密放在第 4000 字之後(摘錄看不到),並讓頁界落在機密中間。
    let head = format!("{}\n", "x".repeat(5_000));
    let text = format!(
        "{head}token={GITHUB_TOKEN}\nkey={AWS_KEY}\n-----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJBAKj34GkxFhD90vcNLYLInFEX6Ppy1tPf9Cnzj4p4WGeKLs1Pt8Qu\n-----END RSA PRIVATE KEY-----\nend\n"
    );
    fixture.transcript(&tool_result_line("t1", "ta", &text));
    let (mut client, path) = fixture.locate().await;
    let source = tool_results(&mut client, &path).await[0]["source"].as_str().unwrap().to_owned();
    let token_at = text.find(GITHUB_TOKEN).unwrap();

    // 每個可能的頁界(含剛好切在機密中間)都要乾淨。
    for page_size in [64_u64, 97, 1_000, (token_at + 10) as u64, MIB as u64] {
        let pages = read_all(&mut client, &path, &source, Some(page_size)).await;
        let joined = pages.concat();
        assert!(
            joined.contains("token=[REDACTED]\nkey=[REDACTED]\n[REDACTED]\nend"),
            "page_size={page_size}:{joined:?}"
        );
        for page in &pages {
            for secret in [GITHUB_TOKEN, AWS_KEY, "MIIBOgIBAAJBAKj34Gkx"] {
                // 任何 8 字元以上的機密片段都不該出現在任何一頁。
                for start in 0..=secret.len() - 8 {
                    assert!(
                        !page.contains(&secret[start..start + 8]),
                        "page_size={page_size} 洩漏 {}",
                        &secret[start..start + 8]
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn the_excerpt_in_the_message_is_redacted_even_when_a_secret_straddles_the_cut() {
    let fixture = Fixture::start().await;
    // 摘錄在第 4000 字截斷,機密剛好從第 3990 字開始(摘錄只剩 10 字元的前綴,短於遮蔽的最小長度)。
    let text = format!("{} {GITHUB_TOKEN} tail {}", "y".repeat(3_989), "z".repeat(500));
    fixture.transcript(&tool_result_line("t1", "ta", &text));
    let (mut client, path) = fixture.locate().await;

    let parts = tool_results(&mut client, &path).await;

    let excerpt = parts[0]["text"].as_str().unwrap();
    assert!(!excerpt.contains("ghp_"), "摘錄洩漏機密前綴:{}", &excerpt[3_980..]);
    assert_eq!(parts[0]["truncated"], true);
}

// MARK: - 權限與防竄改

async fn fixture_with_long_result() -> (Fixture, TestClient, String, String, String) {
    let fixture = Fixture::start().await;
    let long = long_text(20_000);
    fixture.transcript(&(user_line("u1", "跑") + &tool_result_line("t1", "ta", &long) + &user_line("u2", "SECRET-NEIGHBOR-LINE")));
    let (mut client, path) = fixture.locate().await;
    let source = tool_results(&mut client, &path).await[0]["source"].as_str().unwrap().to_owned();
    (fixture, client, path, source, long)
}

#[tokio::test]
async fn a_path_this_connection_did_not_locate_is_refused() {
    let (fixture, mut client, _path, source, _) = fixture_with_long_result().await;
    let other = fixture.write("other.jsonl", &tool_result_line("t9", "tz", &long_text(20_000)));

    let reply = client.request(tool_output("p1", other.to_str().unwrap(), &source, None, None)).await;
    assert_error(&reply, "transcript_not_allowed");
    let escaped = client
        .request(tool_output(
            "p2",
            &format!("{}/../other.jsonl", fixture.home.path().join(".claude").display()),
            &source,
            None,
            None,
        ))
        .await;
    assert_error(&escaped, "transcript_not_allowed");
}

#[tokio::test]
async fn another_connection_that_never_located_the_transcript_is_refused() {
    let (fixture, _client, path, source, _) = fixture_with_long_result().await;
    let mut stranger = TestClient::connect(&fixture.service).await;
    stranger.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    let reply = stranger.request(tool_output("p1", &path, &source, None, None)).await;

    assert_error(&reply, "transcript_not_allowed");
}

#[tokio::test]
async fn a_source_from_one_transcript_does_not_work_on_another_readable_one() {
    let (fixture, mut client, _path, source, long) = fixture_with_long_result().await;
    // 同一段資料,但在 subagents/ 底下(這條連線可讀)。
    let sub = fixture.subagent_transcript("agent-x", &(user_line("u1", "跑") + &tool_result_line("t1", "ta", &long)));

    let reply = client.request(tool_output("p1", sub.to_str().unwrap(), &source, None, None)).await;

    assert_error(&reply, "invalid_message");
}

#[tokio::test]
async fn forged_or_tampered_sources_are_refused_and_never_return_other_content() {
    let (_fixture, mut client, path, source, _) = fixture_with_long_result().await;
    let fields: Vec<&str> = source.split('.').collect();
    assert!(fields.len() >= 4, "來源位置至少含 版本、位置、長度、序號、驗證碼:{source}");
    let swap = |index: usize, value: &str| -> String {
        let mut changed = fields.clone();
        changed[index] = value;
        changed.join(".")
    };
    let number = |index: usize| fields[index].parse::<u64>().unwrap_or(0);
    let forged = [
        String::new(),
        "x".repeat(10_000),
        "../../etc/passwd".to_owned(),
        "/etc/passwd".to_owned(),
        swap(1, &(number(1) + 1).to_string()),
        swap(1, &number(1).saturating_sub(1).to_string()),
        swap(2, &(number(2) + 500).to_string()),
        swap(2, "18446744073709551615"),
        swap(2, "99999999999"),
        swap(1, "18446744073709551615"),
        swap(1, "-1"),
        swap(1, "0"),
        format!("{source}.extra"),
        source.replace(fields.last().unwrap(), &"0".repeat(fields.last().unwrap().len())),
    ];
    for candidate in forged {
        let reply = client.request(tool_output("p", &path, &candidate, None, None)).await;
        assert_error(&reply, "invalid_message");
        assert!(!reply.to_string().contains("SECRET-NEIGHBOR-LINE"), "{reply}");
    }
}

#[tokio::test]
async fn a_source_goes_stale_when_the_line_it_points_to_was_rewritten() {
    let (fixture, mut client, path, source, long) = fixture_with_long_result().await;
    // 同位置換成長度相同、內容不同的一行。
    let rewritten = long.replace('第', "弟");
    fixture.transcript(&(user_line("u1", "跑") + &tool_result_line("t1", "ta", &rewritten) + &user_line("u2", "SECRET-NEIGHBOR-LINE")));

    let reply = client.request(tool_output("p1", &path, &source, None, None)).await;

    assert_error(&reply, "invalid_message");
}

#[tokio::test]
async fn a_source_keeps_working_after_more_lines_are_appended() {
    let (fixture, mut client, path, source, long) = fixture_with_long_result().await;
    let transcript = fixture.transcript(&(user_line("u1", "跑") + &tool_result_line("t1", "ta", &long) + &user_line("u2", "SECRET-NEIGHBOR-LINE")));
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(user_line("u3", "後來的").as_bytes()).unwrap();
    }

    assert_eq!(read_all(&mut client, &path, &source, None).await.concat(), long);
}

// MARK: - 功能旗標

#[tokio::test]
async fn welcome_announces_the_paged_tool_output_feature() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;

    let welcome = client.request(json!({"type": "hello", "request_id": "r0", "protocol_version": 1})).await;

    assert!(welcome["features"].as_array().unwrap().contains(&json!("paged_tool_output")), "{welcome}");
}
