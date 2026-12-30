//! 在場回報(raychiutw/purrdr.host#174):`pane.report_presence` 轉成 herdr 的 `pane.report_metadata`。
//! 回應來自 herdr 0.9.5 實測(`fixtures/herdr-0.9.5/pane.report-metadata*.ndjson`),不依賴真 herdr。

use crate::support;

use serde_json::{Value, json};
use support::{FakeHerdr, TestClient, recorded, start_service};

fn hello() -> Value {
    json!({"type": "hello", "request_id": "h", "protocol_version": 1})
}

fn presence(pane_id: &str, model: Option<&str>, seq: i64) -> Value {
    let mut message = json!({"type": "pane.report_presence", "request_id": "p1", "pane_id": pane_id, "seq": seq});
    if let Some(model) = model {
        message["model"] = json!(model);
    }
    message
}

async fn herdr_with(reply: Value) -> FakeHerdr {
    FakeHerdr::start(vec![("ping", recorded("ping.ndjson")), ("pane.report_metadata", reply)]).await
}

/// 實測錄下的 exchange 檔:第一行是請求，第二行是回應。
fn recorded_exchange(name: &str) -> (Value, Value) {
    let path = support::package_directory().join("../../fixtures/herdr-0.9.5").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut lines = text.lines();
    (
        serde_json::from_str(lines.next().unwrap()).unwrap(),
        serde_json::from_str(lines.next().unwrap()).unwrap(),
    )
}

fn reported(herdr: &FakeHerdr) -> Vec<Value> {
    herdr
        .requests()
        .into_iter()
        .filter(|request| request["method"] == "pane.report_metadata")
        .collect()
}

#[tokio::test]
async fn presence_is_forwarded_as_report_metadata_with_the_wire_shape_the_app_used_over_herdr() {
    let (recorded_request, reply) = recorded_exchange("pane.report-metadata.exchange.accepted-with-model.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    let result = client.request(presence("w1:p1", Some("Opus 4.7"), 1000)).await;

    assert_eq!(result, json!({"type": "pane.report_presence.result", "request_id": "p1"}));
    let sent = reported(&herdr);
    assert_eq!(sent.len(), 1);
    // 與實測 herdr 接受的請求相同(id 除外)。
    assert_eq!(sent[0]["params"], recorded_request["params"]);
    assert_eq!(
        sent[0]["params"],
        json!({"pane_id": "w1:p1", "source": "purrdr:presence", "tokens": {"phone": "on", "model": "Opus 4.7"}, "ttl_ms": 45000, "seq": 1000})
    );
}

#[tokio::test]
async fn unknown_or_empty_model_omits_the_model_token() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.accepted-without-ttl.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    client.request(presence("w1:p1", None, 1)).await;
    client.request(presence("w1:p1", Some(""), 2)).await;

    let sent = reported(&herdr);
    assert_eq!(sent.len(), 2);
    for request in sent {
        assert_eq!(request["params"]["tokens"], json!({"phone": "on"}));
    }
}

#[tokio::test]
async fn long_model_is_cut_to_80_characters() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.accepted-with-model.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;
    let model = "模".repeat(100);

    client.request(presence("w1:p1", Some(&model), 1)).await;

    assert_eq!(reported(&herdr)[0]["params"]["tokens"]["model"], json!("模".repeat(80)));
}

#[tokio::test]
async fn read_only_devices_can_report_presence() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.accepted-with-model.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let read_only = service.pair_device("借出的 iPad", true);
    let mut client = TestClient::connect_with_token(&service, Some(&read_only.device_token)).await;
    client.request(hello()).await;

    let result = client.request(presence("w1:p1", None, 1)).await;

    assert_eq!(result["type"], "pane.report_presence.result", "{result}");
}

#[tokio::test]
async fn presence_requires_the_handshake() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.accepted-with-model.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;

    let result = client.request(presence("w1:p1", None, 1)).await;

    assert_eq!(result["code"], "handshake_required");
    assert!(reported(&herdr).is_empty());
}

#[tokio::test]
async fn invalid_pane_ids_and_negative_seq_never_reach_herdr() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.accepted-with-model.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    for pane_id in ["", "w1:p1 --force", "../x", "a\nb"] {
        let result = client.request(presence(pane_id, None, 1)).await;
        assert_eq!(result["code"], "invalid_message", "{pane_id:?}: {result}");
    }
    let negative = client.request(presence("w1:p1", None, -5)).await;

    assert_eq!(negative["code"], "invalid_message", "{negative}");
    assert!(reported(&herdr).is_empty());
}

#[tokio::test]
async fn herdr_pane_not_found_is_a_classified_herdr_error() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.error.pane-not-found.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    let result = client.request(presence("w9:p9", None, 1)).await;

    assert_eq!(result["type"], "error");
    assert_eq!(result["code"], "herdr_error");
    assert_eq!(result["herdr_code"], "pane_not_found");
}

#[tokio::test]
async fn herdr_without_the_method_reports_herdr_capability_missing() {
    let (_, mut reply) = recorded_exchange("pane.report-metadata.exchange.error.unknown-method.ndjson");
    // 實測是對不存在的 pane.report_nonexistent;herdr 對不認得的 method 回同一種 invalid_request,只換 method 名稱。
    let message = reply["error"]["message"]
        .as_str()
        .unwrap()
        .replace("pane.report_nonexistent", "pane.report_metadata");
    reply["error"]["message"] = json!(message);
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    let result = client.request(presence("w1:p1", None, 1)).await;

    assert_eq!(result["code"], "herdr_capability_missing", "{result}");
    assert_eq!(result["minimum_herdr_version"], "0.7.4", "{result}");
}

#[tokio::test]
async fn herdr_not_running_reports_herdr_unavailable() {
    // 沒列出 pane.report_metadata:假 herdr 直接關閉連線。
    let herdr = FakeHerdr::start(vec![("ping", recorded("ping.ndjson"))]).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    let result = client.request(presence("w1:p1", None, 1)).await;

    assert_eq!(result["code"], "herdr_unavailable", "{result}");
}

#[tokio::test]
async fn a_stale_seq_is_accepted_by_herdr_so_the_host_service_does_not_second_guess_it() {
    let (_, reply) = recorded_exchange("pane.report-metadata.exchange.stale-seq-accepted-silently.ndjson");
    let herdr = herdr_with(reply).await;
    let service = start_service(herdr.socket.clone()).await;
    let mut client = TestClient::connect(&service).await;
    client.request(hello()).await;

    let result = client.request(presence("w1:p1", None, 999)).await;

    assert_eq!(result["type"], "pane.report_presence.result");
    assert_eq!(reported(&herdr)[0]["params"]["seq"], 999);
}
