//! WebSocket 壓縮(permessage-deflate,RFC 7692):以原始 TCP 走握手並讀 frame,確認線上真的有壓縮。

mod support;

use std::time::Duration;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress};
use serde_json::{Value, json};
use support::{FakeHerdr, TestHostService, recorded, start_service};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DEFLATE_TAIL: [u8; 4] = [0x00, 0x00, 0xff, 0xff];
const RSV1: u8 = 0x40;
const TEXT_OPCODE: u8 = 0x1;

struct RawFrame {
    compressed: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// 握手後的原始連線：自己組 frame、自己解壓縮。
struct RawClient {
    stream: TcpStream,
    response_headers: Vec<(String, String)>,
}

impl RawClient {
    async fn connect(service: &TestHostService, extensions_offer: Option<&str>) -> RawClient {
        let mut stream = TcpStream::connect(service.local_addr()).await.unwrap();
        let extensions_line = extensions_offer
            .map(|offer| format!("Sec-WebSocket-Extensions: {offer}\r\n"))
            .unwrap_or_default();
        let request = format!(
            "GET /v1/ws HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer {}\r\n{extensions_line}\r\n",
            service.local_addr(),
            service.device_token
        );
        stream.write_all(request.as_bytes()).await.unwrap();

        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap();
        let mut lines = head.split("\r\n");
        assert!(lines.next().unwrap().contains(" 101 "), "{head}");
        let response_headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        RawClient { stream, response_headers }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.response_headers
            .iter()
            .find(|(header_name, _)| header_name == name)
            .map(|(_, value)| value.as_str())
    }

    async fn send_text(&mut self, text: &str, compress: bool) {
        let payload = if compress { deflate(text.as_bytes()) } else { text.as_bytes().to_vec() };
        let first_byte = 0x80 | TEXT_OPCODE | if compress { RSV1 } else { 0 };
        let mut frame = vec![first_byte];
        match payload.len() {
            length if length < 126 => frame.push(0x80 | length as u8),
            length => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(length as u16).to_be_bytes());
            }
        }
        let mask = [0x12, 0x34, 0x56, 0x78];
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(index, byte)| byte ^ mask[index % 4]));
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn receive_frame(&mut self) -> RawFrame {
        tokio::time::timeout(Duration::from_secs(10), async {
            let first_byte = self.stream.read_u8().await.unwrap();
            let length_byte = self.stream.read_u8().await.unwrap() & 0x7f;
            let length = match length_byte {
                126 => usize::from(self.stream.read_u16().await.unwrap()),
                127 => usize::try_from(self.stream.read_u64().await.unwrap()).unwrap(),
                length => usize::from(length),
            };
            let mut payload = vec![0; length];
            self.stream.read_exact(&mut payload).await.unwrap();
            RawFrame {
                compressed: first_byte & RSV1 != 0,
                opcode: first_byte & 0x0f,
                payload,
            }
        })
        .await
        .expect("等 frame 逾時")
    }

    /// 下一個文字訊息與它在線上是否有壓縮。
    async fn receive_message(&mut self) -> (Value, bool) {
        loop {
            let frame = self.receive_frame().await;
            if frame.opcode != TEXT_OPCODE {
                continue;
            }
            let text = if frame.compressed { inflate(&frame.payload) } else { frame.payload };
            return (serde_json::from_slice(&text).unwrap(), frame.compressed);
        }
    }
}

/// RFC 7692 §7.2.1:raw deflate、sync flush 後去掉結尾的 00 00 ff ff。
fn deflate(input: &[u8]) -> Vec<u8> {
    let mut compressor = Compress::new(Compression::default(), false);
    let mut output = Vec::with_capacity(input.len() + 64);
    compressor.compress_vec(input, &mut output, FlushCompress::Sync).unwrap();
    assert!(output.ends_with(&DEFLATE_TAIL));
    output.truncate(output.len() - DEFLATE_TAIL.len());
    output
}

fn inflate(payload: &[u8]) -> Vec<u8> {
    let mut decompressor = Decompress::new(false);
    let mut input = payload.to_vec();
    input.extend_from_slice(&DEFLATE_TAIL);
    let mut output = Vec::with_capacity(payload.len() * 8 + 1024);
    decompressor.decompress_vec(&input, &mut output, FlushDecompress::Sync).unwrap();
    output
}

fn hello() -> String {
    json!({"type": "hello", "request_id": "r1", "protocol_version": 1}).to_string()
}

async fn service() -> (FakeHerdr, TestHostService) {
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    (herdr, service)
}

#[tokio::test]
async fn client_offering_permessage_deflate_gets_compressed_messages() {
    let (_herdr, service) = service().await;
    let mut client = RawClient::connect(&service, Some("permessage-deflate; client_max_window_bits")).await;

    client.send_text(&hello(), false).await;
    let (welcome, compressed) = client.receive_message().await;

    let agreed = client.header("sec-websocket-extensions").expect("應回覆協商結果");
    assert!(agreed.starts_with("permessage-deflate"), "{agreed}");
    assert_eq!(welcome["type"], "welcome");
    assert!(compressed, "welcome 應壓縮傳送");
}

#[tokio::test]
async fn bare_permessage_deflate_offer_is_accepted_without_window_parameters() {
    let (_herdr, service) = service().await;
    let mut client = RawClient::connect(&service, Some("permessage-deflate")).await;

    client.send_text(&hello(), false).await;
    let (welcome, compressed) = client.receive_message().await;

    // RFC 7692 §7.1.2.2:offer 沒帶 client_max_window_bits,回覆就不能帶。
    assert_eq!(client.header("sec-websocket-extensions"), Some("permessage-deflate"));
    assert_eq!(welcome["type"], "welcome");
    assert!(compressed);
}

#[tokio::test]
async fn compressed_client_messages_are_understood() {
    let (_herdr, service) = service().await;
    let mut client = RawClient::connect(&service, Some("permessage-deflate; client_max_window_bits")).await;

    client.send_text(&hello(), true).await;
    let (welcome, _) = client.receive_message().await;

    assert_eq!(welcome["type"], "welcome");
}

#[tokio::test]
async fn requested_server_window_size_is_honored() {
    let (_herdr, service) = service().await;
    let mut client = RawClient::connect(&service, Some("permessage-deflate; server_max_window_bits=10")).await;

    client.send_text(&hello(), false).await;
    let (welcome, compressed) = client.receive_message().await;

    let agreed = client.header("sec-websocket-extensions").expect("應回覆協商結果");
    assert!(agreed.contains("server_max_window_bits=10"), "{agreed}");
    assert_eq!(welcome["type"], "welcome");
    assert!(compressed);
}

#[tokio::test]
async fn client_without_compression_still_connects_uncompressed() {
    let (_herdr, service) = service().await;
    let mut client = RawClient::connect(&service, None).await;

    client.send_text(&hello(), false).await;
    let (welcome, compressed) = client.receive_message().await;

    assert_eq!(client.header("sec-websocket-extensions"), None);
    assert_eq!(welcome["type"], "welcome");
    assert!(!compressed);
}
