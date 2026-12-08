//! 中繼接回與序號補送的測試向量(raychiutw/purrdr.host#220、ADR-0029),寫進 `fixtures/relay-resume/vectors.json`,
//! iOS 端用同一份檔案對拍。`frames` 是傳輸模式明文框(Noise 加密之前)的位元組;`send_buffer`、`receive`、`ack_policy` 是行為案例。
//! 案例的預期值是手寫在這個檔案裡的(規格,不是從實作算出來的):`frames` 的位元組依 ADR-0029 的線格式(種類 1 byte 接內容;
//! 6／7 的內容是 JSON 文字,8／9／10 的序號與 ack 是 8 bytes 大端)在下面逐一手寫,與 `encode()` 逐一比對,向量裡的 `plaintext` 是這份手寫位元組,
//! 不是 `encode()` 的輸出;`send_buffer`、`receive`、`ack_policy` 的預期同樣手寫。實作產生的只有 `framing.multi_part` 的各段摘要(長文字依
//! 每段上限切開,以手寫的切法驗證長度)。測試同時驗證實作符合預期、且向量檔與這裡一致。
//! 重新產生:`PURRDR_REGENERATE_VECTORS=1 cargo test -p purrdr-host-service --test main relay_resume_vectors::`。

use std::path::PathBuf;
use std::time::Duration;

use purrdr_host_service::relay::frame::{Frame, FrameDecoder, encode};
use purrdr_host_service::relay::resume::{Arrival, ReceiveState, ReplaySettings, ResumeRequest, SendBuffer, SessionId};
use serde_json::{Value, json};
use tokio::time::Instant;

const SESSION_ID: &str = "00112233445566778899aabbccddeeff";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

fn kind_name(frame: &Frame) -> &'static str {
    match frame {
        Frame::Resume(_) => "resume_request",
        Frame::ResumeUnsupported => "resume_unsupported_version",
        Frame::ResumeReply(_) => "resume_reply",
        Frame::Sequenced { .. } => "sequenced_text",
        Frame::Ack(_) => "ack",
        _ => "other",
    }
}

/// 一個框的位元組範例:`expected` 是依線格式**手寫**的明文,`encode` 的結果必須逐 byte 相同,解回來要得到同一個框。
fn frame_case(name: &str, frame: &Frame, expected: &[u8]) -> Value {
    let plaintexts = encode(frame);
    assert_eq!(plaintexts.len(), 1, "{name} 應該只有一段");
    assert_eq!(plaintexts[0], expected, "{name} 的位元組與手寫的線格式不同");
    let mut decoder = FrameDecoder::default();
    let decoded = decoder.decode(expected).expect("可解").expect("完整的框");
    assert_eq!(&decoded, frame, "{name} 手寫的位元組解回來要得到同一個框");
    json!({ "name": name, "kind": expected[0], "plaintext": hex(expected), "decodes_to": kind_name(frame) })
}

/// 手寫位元組用:種類加內容。
fn spec(kind: u8, content: &[u8]) -> Vec<u8> {
    [&[kind][..], content].concat()
}

fn frames() -> Value {
    let request = ResumeRequest {
        session_id: SessionId::parse(SESSION_ID).unwrap(),
        last_received_seq: 7,
    };
    json!([
        frame_case(
            "resume_request",
            &Frame::Resume(request),
            &spec(6, br#"{"v":1,"session_id":"00112233445566778899aabbccddeeff","last_received_seq":7}"#)
        ),
        frame_case(
            "resume_reply_resumed",
            &Frame::ResumeReply(br#"{"v":1,"resumed":true,"last_received_seq":7}"#.to_vec()),
            &spec(7, br#"{"v":1,"resumed":true,"last_received_seq":7}"#)
        ),
        frame_case(
            "resume_reply_new_session",
            &Frame::ResumeReply(br#"{"v":1,"resumed":false,"last_received_seq":0}"#.to_vec()),
            &spec(7, br#"{"v":1,"resumed":false,"last_received_seq":0}"#)
        ),
        frame_case(
            "sequenced_text",
            &Frame::Sequenced {
                seq: 258,
                text: "hello".to_owned()
            },
            // 序號 258 = 0x0102,8 bytes 大端,接 UTF-8 文字。
            &spec(9, &[0, 0, 0, 0, 0, 0, 1, 2, b'h', b'e', b'l', b'l', b'o'])
        ),
        frame_case(
            "sequenced_empty_text",
            &Frame::Sequenced { seq: 1, text: String::new() },
            &spec(9, &[0, 0, 0, 0, 0, 0, 0, 1])
        ),
        // ack 300 = 0x012c。
        frame_case("ack", &Frame::Ack(300), &spec(10, &[0, 0, 0, 0, 0, 0, 1, 0x2c])),
    ])
}

/// 解碼一串明文框,回傳每一個的結果。
fn decode_all(plaintexts: &[Vec<u8>]) -> Vec<Value> {
    let mut decoder = FrameDecoder::default();
    plaintexts
        .iter()
        .map(|plaintext| match decoder.decode(plaintext) {
            Ok(Some(frame)) => json!({ "decoded": kind_name(&frame) }),
            Ok(None) => json!({ "decoded": "waiting_for_more_parts" }),
            Err(_) => json!({ "decoded": "rejected" }),
        })
        .collect()
}

fn framing_cases() -> Value {
    let long = "x".repeat(65510 + 10);
    let parts = encode(&Frame::Sequenced { seq: 9, text: long });
    let part_summary: Vec<Value> = parts
        .iter()
        .map(|part| json!({ "kind": part[0], "seq": u64::from_be_bytes(part[1..9].try_into().unwrap()), "content_bytes": part.len() - 9 }))
        .collect();

    // 手寫的切法(ADR-0029):每段內容上限 65510 bytes,第一段種類 8、最後一段種類 9,每段都帶序號 9。
    let expected_parts = [(8u8, 65510usize), (9, 10)];
    assert_eq!(
        part_summary
            .iter()
            .map(|part| (part["kind"].as_u64().unwrap() as u8, part["content_bytes"].as_u64().unwrap() as usize))
            .collect::<Vec<_>>(),
        expected_parts
    );
    assert!(part_summary.iter().all(|part| part["seq"] == 9));

    let malformed = |name: &str, plaintexts: Vec<Vec<u8>>, expect: Vec<&str>| {
        let results: Vec<String> = decode_all(&plaintexts)
            .into_iter()
            .map(|result| result["decoded"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(results, expect, "{name}");
        json!({ "name": name, "plaintexts": plaintexts.iter().map(|plaintext| hex(plaintext)).collect::<Vec<_>>(), "results": expect })
    };
    let seq = |value: u64| value.to_be_bytes().to_vec();
    let with = |kind: u8, mut content: Vec<u8>| {
        content.insert(0, kind);
        content
    };

    json!({
        "multi_part": {
            "description": "超過一段(65510 bytes)的有序號文字:每一段都帶同一個序號,最後一段種類 9,其餘 8",
            "parts": part_summary,
        },
        "malformed": [
            malformed(
                "sequence_changes_in_the_middle_of_a_message",
                vec![with(8, [seq(1), b"a".to_vec()].concat()), with(9, [seq(2), b"b".to_vec()].concat())],
                vec!["waiting_for_more_parts", "rejected"],
            ),
            malformed(
                "a_sequenced_part_after_a_plain_text_part",
                vec![with(0, b"a".to_vec()), with(9, [seq(1), b"b".to_vec()].concat())],
                vec!["waiting_for_more_parts", "rejected"],
            ),
            malformed("a_sequenced_frame_without_the_sequence_number", vec![with(9, vec![1, 2, 3])], vec!["rejected"]),
            malformed("an_ack_with_the_wrong_length", vec![with(10, vec![1, 2, 3])], vec!["rejected"]),
            malformed(
                "a_resume_request_with_an_unknown_version",
                vec![with(6, format!(r#"{{"v":2,"session_id":"{SESSION_ID}","last_received_seq":0}}"#).into_bytes())],
                vec!["resume_unsupported_version"],
            ),
            malformed(
                "a_resume_request_with_an_uppercase_session_id",
                vec![with(6, format!(r#"{{"v":1,"session_id":"{}","last_received_seq":0}}"#, SESSION_ID.to_uppercase()).into_bytes())],
                vec!["rejected"],
            ),
        ],
    })
}

fn settings(case: &Value) -> ReplaySettings {
    ReplaySettings {
        bytes: case["bytes"].as_u64().unwrap() as usize,
        frames: case["frames"].as_u64().unwrap() as usize,
        retention: Duration::from_secs(case["retention_seconds"].as_u64().unwrap()),
    }
}

/// 執行一個重送緩衝案例,回傳每次詢問補送的結果(`null` 是補不回來)。
fn run_send_buffer(case: &Value) -> Vec<Value> {
    let start = Instant::now();
    let mut buffer = SendBuffer::new(settings(&case["settings"]));
    for push in case["pushes"].as_array().unwrap() {
        buffer.push(
            push["text"].as_str().unwrap().to_owned(),
            start + Duration::from_secs(push["at_seconds"].as_u64().unwrap()),
        );
    }
    if let Some(through) = case.get("ack_through") {
        buffer.acknowledge(through.as_u64().unwrap());
    }
    let now = start + Duration::from_secs(case["now_seconds"].as_u64().unwrap());
    buffer.expire(now);
    case["peer_last_received"]
        .as_array()
        .unwrap()
        .iter()
        .map(|last| match buffer.replay_after(last.as_u64().unwrap()) {
            Some(frames) => json!(frames.into_iter().map(|(seq, text)| json!([seq, text])).collect::<Vec<_>>()),
            None => Value::Null,
        })
        .collect()
}

fn send_buffer_cases() -> Value {
    let defaults = json!({ "bytes": 2097152, "frames": 256, "retention_seconds": 30 });
    let at = |text: &str, seconds: u64| json!({ "text": text, "at_seconds": seconds });
    let cases = vec![
        json!({
            "name": "replay_from_the_middle",
            "settings": defaults, "pushes": [at("a", 0), at("b", 0), at("c", 0)], "now_seconds": 1,
            "peer_last_received": [0, 1, 3],
            "expect": [[[1, "a"], [2, "b"], [3, "c"]], [[2, "b"], [3, "c"]], []],
        }),
        json!({
            "name": "the_frame_limit_drops_the_oldest",
            "settings": { "bytes": 2097152, "frames": 2, "retention_seconds": 30 },
            "pushes": [at("a", 0), at("b", 0), at("c", 0)], "now_seconds": 1,
            "peer_last_received": [0, 1],
            "expect": [null, [[2, "b"], [3, "c"]]],
        }),
        json!({
            "name": "the_byte_limit_drops_the_oldest",
            "settings": { "bytes": 10, "frames": 256, "retention_seconds": 30 },
            "pushes": [at("aaaa", 0), at("bbbb", 0), at("cccc", 0)], "now_seconds": 1,
            "peer_last_received": [0, 1],
            "expect": [null, [[2, "bbbb"], [3, "cccc"]]],
        }),
        json!({
            "name": "a_message_larger_than_the_whole_buffer_is_not_kept",
            "settings": { "bytes": 4, "frames": 256, "retention_seconds": 30 },
            "pushes": [at("too long", 0)], "now_seconds": 1,
            "peer_last_received": [0, 1],
            "expect": [null, []],
        }),
        json!({
            "name": "messages_older_than_the_retention_expire",
            "settings": defaults, "pushes": [at("old", 0), at("new", 20)], "now_seconds": 31,
            "peer_last_received": [0, 1],
            "expect": [null, [[2, "new"]]],
        }),
        json!({
            "name": "a_peer_claiming_more_than_was_ever_sent_cannot_be_resumed",
            "settings": defaults, "pushes": [at("a", 0)], "now_seconds": 1,
            "peer_last_received": [2],
            "expect": [null],
        }),
        json!({
            "name": "acknowledged_messages_cannot_be_replayed_again",
            "settings": defaults, "pushes": [at("a", 0), at("b", 0), at("c", 0)], "ack_through": 2, "now_seconds": 1,
            "peer_last_received": [1, 2],
            "expect": [null, [[3, "c"]]],
        }),
    ];
    for case in &cases {
        assert_eq!(Value::Array(run_send_buffer(case)), case["expect"], "{}", case["name"]);
    }
    Value::Array(cases)
}

fn receive_cases() -> Value {
    let cases = vec![
        json!({
            "name": "in_order_duplicates_and_a_gap",
            "arrivals": [1, 2, 2, 1, 4, 3],
            "expect": ["deliver", "deliver", "duplicate", "duplicate", "gap", "deliver"],
            "last_received_after": 3,
        }),
        json!({ "name": "starts_at_one", "arrivals": [2], "expect": ["gap"], "last_received_after": 0 }),
    ];
    for case in &cases {
        let mut state = ReceiveState::new(Instant::now());
        let outcomes: Vec<&str> = case["arrivals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|seq| match state.arrive(seq.as_u64().unwrap()) {
                Arrival::Deliver => "deliver",
                Arrival::Duplicate => "duplicate",
                Arrival::Gap => "gap",
            })
            .collect();
        assert_eq!(json!(outcomes), case["expect"], "{}", case["name"]);
        assert_eq!(json!(state.last_received()), case["last_received_after"], "{}", case["name"]);
    }
    Value::Array(cases)
}

fn ack_policy_cases() -> Value {
    let cases = vec![json!({
        "name": "one_second_after_the_last_ack_or_sixteen_messages",
        "steps": [
            { "check_at_ms": 5000, "ack_due": false },
            { "arrive": 1 },
            { "check_at_ms": 999, "ack_due": false },
            { "check_at_ms": 1000, "ack_due": true },
            { "acked_at_ms": 1000 },
            { "check_at_ms": 5000, "ack_due": false },
            { "arrive": 2 }, { "arrive": 3 }, { "arrive": 4 }, { "arrive": 5 }, { "arrive": 6 }, { "arrive": 7 }, { "arrive": 8 }, { "arrive": 9 },
            { "arrive": 10 }, { "arrive": 11 }, { "arrive": 12 }, { "arrive": 13 }, { "arrive": 14 }, { "arrive": 15 }, { "arrive": 16 },
            { "check_at_ms": 1000, "ack_due": false },
            { "arrive": 17 },
            { "check_at_ms": 1000, "ack_due": true },
        ],
    })];
    for case in &cases {
        let start = Instant::now();
        let mut state = ReceiveState::new(start);
        for step in case["steps"].as_array().unwrap() {
            if let Some(seq) = step.get("arrive") {
                state.arrive(seq.as_u64().unwrap());
            } else if let Some(ms) = step.get("acked_at_ms") {
                state.acknowledged(start + Duration::from_millis(ms.as_u64().unwrap()));
            } else {
                let ms = step["check_at_ms"].as_u64().unwrap();
                assert_eq!(
                    json!(state.ack_due(start + Duration::from_millis(ms))),
                    step["ack_due"],
                    "{} @ {ms}ms",
                    case["name"]
                );
            }
        }
    }
    Value::Array(cases)
}

fn vectors() -> Value {
    json!({
        "description": "中繼接回與序號補送的測試向量(purrdr.host#220、ADR-0029)。frames 與 framing 的位元組是傳輸模式明文框(Noise 加密之前):[種類 1 byte][內容]。",
        "session_id": SESSION_ID,
        "frames": frames(),
        "framing": framing_cases(),
        "send_buffer": send_buffer_cases(),
        "receive": receive_cases(),
        "ack_policy": ack_policy_cases(),
    })
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/relay-resume/vectors.json")
}

#[test]
fn the_vectors_file_matches_what_the_implementation_produces() {
    let computed = vectors();
    if std::env::var_os("PURRDR_REGENERATE_VECTORS").is_some() {
        std::fs::create_dir_all(path().parent().unwrap()).unwrap();
        std::fs::write(path(), serde_json::to_string_pretty(&computed).unwrap() + "\n").unwrap();
    }
    let stored: Value = serde_json::from_slice(&std::fs::read(path()).expect("向量檔不存在:用 PURRDR_REGENERATE_VECTORS=1 產生")).unwrap();
    assert_eq!(computed, stored, "向量檔與實作不一致");
}

#[test]
fn the_frame_vectors_decode_from_the_stored_bytes() {
    let computed = vectors();
    for frame in computed["frames"].as_array().unwrap() {
        let bytes = unhex(frame["plaintext"].as_str().unwrap());
        assert_eq!(u64::from(bytes[0]), frame["kind"].as_u64().unwrap());
        let decoded = FrameDecoder::default().decode(&bytes).unwrap().unwrap();
        assert_eq!(kind_name(&decoded), frame["decodes_to"].as_str().unwrap(), "{}", frame["name"]);
    }
}
