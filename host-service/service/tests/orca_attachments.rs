//! Orca 的聊天附加圖片與檔案(raychiutw/purrdr.host#626):圖片經 Orca 的附件介面送,其他檔案把主機上傳路徑寫進文字。

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::orca_actions::{SESSION, agent_until, greet, orca_with_a_chat, send};
use crate::support::fake_orca::{Answer, FakeOrca};
use crate::support::{self, TestClient, TestHostService, start_service_paired_with_orca_taking_uploads, unique_socket};

const CHAT: &str = "orca:chat-a";
const GROUP_SESSION: &str = "bot-group-member-a";

struct App {
    temporary: TempDir,
    service: TestHostService,
    client: TestClient,
}

impl App {
    async fn connect(orca: &FakeOrca) -> App {
        let temporary = tempfile::tempdir_in(support::test_files_directory()).unwrap();
        let service = start_service_paired_with_orca_taking_uploads(unique_socket(), orca, temporary.path().to_owned()).await;
        let client = greet(&service).await;
        App { temporary, service, client }
    }

    /// 走 app 的上傳流程,回主機上的路徑。
    async fn upload(&mut self, extension: &str, bytes: &[u8]) -> String {
        let started = json!({"type": "file.upload.start", "request_id": "u", "size": bytes.len(), "extension": extension});
        assert_eq!(self.client.request(started).await["type"], "file.upload.start.result");
        let mut sent = 0;
        loop {
            let end = bytes.len().min(sent + 512 * 1024);
            let chunk = json!({"type": "file.upload.chunk", "request_id": "c", "upload_id": "u", "offset": sent, "bytes": STANDARD.encode(&bytes[sent..end])});
            let reply = self.client.request(chunk).await;
            if let Some(path) = reply["path"].as_str() {
                return path.to_owned();
            }
            assert!(end < bytes.len(), "{reply}");
            sent = end;
        }
    }

    async fn attach(&mut self, session: &str, text: &str, attachments: &[&str]) -> Value {
        let prompt =
            json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": CHAT, "text": text, "expected_session": session, "attachments": attachments});
        self.client.request(prompt).await
    }

    /// 直接放進上傳資料夾,不必傳整個檔案。
    async fn large_images(&mut self, count: usize, size: u64) -> Vec<String> {
        let first = PathBuf::from(self.upload("png", b"x").await);
        let paths = (0..count).map(|number| first.with_file_name(format!("large-{number}.png")));
        paths
            .map(|path| {
                std::fs::File::create(&path).unwrap().set_len(size).unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect()
    }
}

async fn capabilities(app: &mut App) -> Value {
    agent_until(&mut app.client, |agent| agent["conversation"].is_string()).await["capabilities"].take()
}

fn sent_blocks(orca: &FakeOrca) -> Value {
    orca.requests("agentSession.send")[0]["params"]["body"]["blocks"].clone()
}

fn uploads_started(orca: &FakeOrca) -> usize {
    orca.requests("agentSessionAttachment.uploadStart").len()
}

#[tokio::test]
async fn a_chat_on_this_computer_takes_attachments() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;

    assert_eq!(capabilities(&mut app).await, json!(["read", "send", "stop", "answer", "attach"]));
}

#[tokio::test]
async fn a_bot_chat_takes_attachments() {
    let orca = FakeOrca::start().await;
    orca.add_bot("Rose", "workspace-rose");
    orca.open_folder_chat("chat-a", SESSION, "workspace-rose");
    let mut app = App::connect(&orca).await;

    let agent = agent_until(&mut app.client, |agent| agent["chat_kind"] == "bot").await;

    assert_eq!(agent["capabilities"], json!(["read", "send", "stop", "answer", "attach"]));
}

#[tokio::test]
async fn a_chat_whose_agent_runs_elsewhere_takes_none() {
    let orca = orca_with_a_chat().await;
    orca.change_row("chat-a", json!({"hostId": "ssh:box"}));
    let mut app = App::connect(&orca).await;

    assert_eq!(capabilities(&mut app).await, json!(["read", "send", "stop", "answer"]));
    let path = app.upload("png", b"image").await;
    let reply = app.attach(SESSION, "看一下", &[&path]).await;

    assert_eq!(reply["code"], "agent_action_unsupported", "{reply}");
    assert_eq!((uploads_started(&orca), orca.requests("agentSession.send").len()), (0, 0));
}

#[tokio::test]
async fn an_orca_without_the_phone_attachment_interface_takes_none() {
    let orca = orca_with_a_chat().await;
    orca.forget("agent-session.attachments.phone.v1");
    let mut app = App::connect(&orca).await;

    assert_eq!(capabilities(&mut app).await, json!(["read", "send", "stop", "answer"]));
    let path = app.upload("png", b"image").await;
    let reply = app.attach(SESSION, "看一下", &[&path]).await;

    assert_eq!(reply["code"], "agent_action_unsupported", "{reply}");
    assert_eq!(uploads_started(&orca), 0);
}

#[tokio::test]
async fn images_go_through_orcas_attachments_and_other_files_are_named_in_the_text() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let picture: Vec<u8> = (0..900 * 1024).map(|byte| (byte % 251) as u8).collect();
    let image = app.upload("PNG", &picture).await;
    let file = app.upload("pdf", b"report").await;

    let reply = app.attach(SESSION, "看一下\n", &[&image, &file]).await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
    let stored = orca.attachments();
    assert_eq!(stored.len(), 1, "只有圖片進 Orca 的附件庫");
    assert_eq!((stored[0].session.as_str(), stored[0].is_committed), (SESSION, true));
    assert!(image.ends_with(&stored[0].name), "{}", stored[0].name);
    assert!(stored[0].bytes == picture, "分塊組回來要和原檔一樣");
    assert_eq!(
        sent_blocks(&orca),
        json!([{"type": "text", "text": format!("看一下\n{file}")}, {"type": "image-ref", "path": stored[0].path()}])
    );
}

#[tokio::test]
async fn an_image_can_be_sent_without_words() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let image = app.upload("jpg", b"image").await;

    let reply = app.attach(SESSION, "", &[&image]).await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
    assert_eq!(sent_blocks(&orca), json!([{"type": "image-ref", "path": orca.attachments()[0].path()}]));
}

#[tokio::test]
async fn a_group_post_carries_its_images() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", GROUP_SESSION);
    orca.open_group("種子小組", &[("Fern", "bot-group-member-b"), ("Rose", GROUP_SESSION)]);
    let mut app = App::connect(&orca).await;
    let agent = agent_until(&mut app.client, |agent| agent["group_name"] == "種子小組").await;
    assert_eq!(agent["capabilities"], json!(["read", "post_to_group", "stop", "answer", "attach"]));
    let image = app.upload("webp", b"image").await;
    let file = app.upload("txt", b"notes").await;

    let reply = app.attach(GROUP_SESSION, "請看", &[&image, &file]).await;

    assert_eq!(reply["outcome"], "accepted", "{reply}");
    let post = &orca.requests("bots.groups.send")[0]["params"];
    assert_eq!(post["text"], json!(format!("@Rose \n請看\n{file}")));
    assert_eq!(post["images"], json!([orca.attachments()[0].path()]));
    assert_eq!(orca.attachments()[0].session, GROUP_SESSION);
}

#[tokio::test]
async fn a_group_takes_none_when_orca_cannot_post_images() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", GROUP_SESSION);
    orca.open_group("種子小組", &[("Fern", "bot-group-member-b"), ("Rose", GROUP_SESSION)]);
    orca.forget("bots.group-attachments.v1");
    let mut app = App::connect(&orca).await;

    let agent = agent_until(&mut app.client, |agent| agent["group_name"] == "種子小組").await;

    assert_eq!(agent["capabilities"], json!(["read", "post_to_group", "stop", "answer"]));
}

#[tokio::test]
async fn a_group_with_a_member_on_another_host_takes_none() {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", GROUP_SESSION);
    orca.open_chat("chat-b", "bot-group-member-b");
    orca.change_row("chat-b", json!({"hostId": "ssh:box"}));
    orca.open_group("種子小組", &[("Fern", "bot-group-member-b"), ("Rose", GROUP_SESSION)]);
    let mut app = App::connect(&orca).await;

    let agent = agent_until(&mut app.client, |agent| agent["group_name"] == "種子小組").await;

    assert_eq!(agent["capabilities"], json!(["read", "post_to_group", "stop", "answer"]));
}

#[tokio::test]
async fn more_images_than_orca_takes_are_refused_before_anything_is_sent() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let images = app.large_images(21, 1).await;
    let images: Vec<&str> = images.iter().map(String::as_str).collect();

    let reply = app.attach(SESSION, "看一下", &images).await;

    assert_eq!(reply["code"], "agent_action_refused", "{reply}");
    assert_eq!(reply["message"], "Orca takes up to 20 images in one message");
    assert_eq!((uploads_started(&orca), orca.requests("agentSession.send").len()), (0, 0));
}

#[tokio::test]
async fn images_larger_in_total_than_orca_takes_are_refused() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let images = app.large_images(3, 23 * 1024 * 1024).await;
    let images: Vec<&str> = images.iter().map(String::as_str).collect();

    let reply = app.attach(SESSION, "看一下", &images).await;

    assert_eq!(reply["message"], "the images in one message can add up to 64 MiB at most", "{reply}");
    assert_eq!(uploads_started(&orca), 0);
}

#[tokio::test]
async fn an_upload_orca_does_not_finish_sends_no_message() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let image = app.upload("png", b"image").await;
    orca.refuse_with("agentSessionAttachment.uploadCommit", "runtime_error");

    let reply = app.attach(SESSION, "看一下", &[&image]).await;

    assert_eq!(reply["code"], "agent_action_refused", "{reply}");
    assert_eq!(reply["message"], "the attachment could not be handed to Orca, so the message was not sent");
    assert_eq!((uploads_started(&orca), orca.requests("agentSession.send").len()), (1, 0));
    assert_eq!(orca.requests("agentSessionAttachment.uploadAbort").len(), 1);
}

#[tokio::test]
async fn a_send_with_attachments_whose_result_is_unknown_is_not_repeated() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let image = app.upload("png", b"image").await;
    orca.answer_actions(Some(Answer::Result(json!({"ok": true, "value": {}}))));

    let reply = app.attach(SESSION, "看一下", &[&image]).await;

    assert_eq!(reply["outcome"], "unproven", "{reply}");
    assert_eq!((uploads_started(&orca), orca.requests("agentSession.send").len()), (1, 1));
}

#[tokio::test]
async fn only_files_the_app_uploaded_can_be_attached() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let uploaded = PathBuf::from(app.upload("png", b"image").await);
    let outside = app.temporary.path().join("secret.png");
    std::fs::write(&outside, b"secret").unwrap();
    let folder = uploaded.parent().unwrap();
    let escaping = format!("{}/../secret.png", folder.display());
    let refused = vec![
        outside.to_string_lossy().into_owned(),
        escaping,
        folder.join("missing.png").to_string_lossy().into_owned(),
    ];
    // Windows 建 symlink 要另外的權限,只在 Unix 驗。
    #[cfg(unix)]
    let refused = {
        let link = folder.join("link.png");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        [refused, vec![link.to_string_lossy().into_owned()]].concat()
    };

    for path in refused {
        let reply = app.attach(SESSION, "看一下", &[&path]).await;
        assert_eq!(reply["code"], "invalid_message", "{path}: {reply}");
    }
    assert_eq!((uploads_started(&orca), orca.requests("agentSession.send").len()), (0, 0));
}

#[tokio::test]
async fn a_read_only_device_cannot_attach() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let image = app.upload("png", b"image").await;
    let read_only = app.service.pair_device("唯讀", true);
    let mut client = TestClient::connect_with_token(&app.service, Some(&read_only.device_token)).await;
    client
        .request(json!({"type": "hello", "request_id": "h", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true}))
        .await;

    let prompt = json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": CHAT, "text": "看", "attachments": [image]});
    let reply = client.request(prompt).await;

    assert_eq!(reply["code"], "read_only_device", "{reply}");
    assert_eq!(uploads_started(&orca), 0);
}

#[tokio::test]
async fn a_message_without_attachments_is_sent_as_before() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;

    assert_eq!(send(&mut app.client, "繼續", "key").await["outcome"], "accepted");

    assert_eq!(sent_blocks(&orca), json!([{"type": "text", "text": "繼續"}]));
    assert_eq!(uploads_started(&orca), 0);
}

#[tokio::test]
async fn the_sent_files_read_back_as_uploads() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let image = app.upload("png", b"image").await;
    let file = app.upload("pdf", b"report").await;
    assert_eq!(app.attach(SESSION, "看一下", &[&image, &file]).await["outcome"], "accepted");
    // Orca 把收到的訊息原樣記進對話。
    let body = orca.requests("agentSession.send")[0]["params"]["body"].clone();
    orca.write_item(SESSION, json!({"itemId": "orca:sent", "observedAt": 1, "body": body}));
    let agent = agent_until(&mut app.client, |agent| agent["conversation"].is_string()).await;

    let open = json!({"type": "conversation.open", "request_id": "open", "stream_id": "s", "conversation": agent["conversation"], "limit": 20});
    let opened = app.client.request(open).await;

    let messages = opened["page"]["messages"].as_array().unwrap();
    let last: Value = serde_json::from_str(messages.last().unwrap().as_str().unwrap()).unwrap();
    let uploads = &last["uploads"];
    assert_eq!(
        (&uploads["text"], &uploads["image_count"], &uploads["items"]),
        (&json!("看一下"), &json!(1), &json!([{"kind": "file", "path": file}])),
        "{opened}"
    );
}

#[tokio::test]
async fn a_herdr_agent_takes_no_attachments() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;

    let prompt = json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": "w1:p1", "text": "看", "attachments": ["/tmp/a.png"]});
    let reply = app.client.request(prompt).await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
    assert_eq!(reply["message"], "attachments does not apply to this agent");
}

async fn orca_with_a_group() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.open_chat("chat-a", GROUP_SESSION);
    orca.open_group("種子小組", &[("Fern", "bot-group-member-b"), ("Rose", GROUP_SESSION)]);
    orca
}

#[tokio::test]
async fn a_group_post_of_images_alone_reads_back_without_the_added_mention() {
    let orca = orca_with_a_group().await;
    let mut app = App::connect(&orca).await;
    agent_until(&mut app.client, |agent| agent["group_name"] == "種子小組").await;
    let image = app.upload("png", b"image").await;
    assert_eq!(app.attach(GROUP_SESSION, "", &[&image]).await["outcome"], "accepted");
    // Orca 存下去掉頭尾空白的貼文,交給成員時放在群組紀錄之後,圖片是另外的區塊。
    let posted = orca.posts()[0]["text"].as_str().unwrap().to_owned();
    let told = format!(
        "You are responding in the shared group \"種子小組\" as \"Rose\".\n\n<quoted_room_history>\n[]\n</quoted_room_history>\n\nOriginal human instruction (room message x):\n{posted}"
    );
    let blocks = json!([{"type": "text", "text": told}, {"type": "image-ref", "path": orca.attachments()[0].path()}]);
    orca.write_item(
        GROUP_SESSION,
        json!({"itemId": "orca:sent", "observedAt": 1, "body": {"kind": "message", "role": "user", "blocks": blocks}}),
    );
    let agent = agent_until(&mut app.client, |agent| agent["conversation"].is_string()).await;

    let open = json!({"type": "conversation.open", "request_id": "open", "stream_id": "s", "conversation": agent["conversation"], "limit": 20});
    let opened = app.client.request(open).await;

    let messages = opened["page"]["messages"].as_array().unwrap();
    let last: Value = serde_json::from_str(messages.last().unwrap().as_str().unwrap()).unwrap();
    assert_eq!(last["parts"], json!([{"type": "images", "count": 1}]), "{opened}");
}

#[tokio::test]
async fn an_attachment_orca_refuses_to_post_is_refused_not_unknown() {
    let orca = orca_with_a_group().await;
    let mut app = App::connect(&orca).await;
    agent_until(&mut app.client, |agent| agent["group_name"] == "種子小組").await;
    let image = app.upload("png", b"image").await;
    orca.answer_actions(Some(Answer::Error(
        json!({"code": "runtime_error", "message": "", "data": {"botFailure": {"code": "attachmentExpired"}}}),
    )));

    let reply = app.attach(GROUP_SESSION, "請看", &[&image]).await;

    assert_eq!(reply["code"], "agent_action_refused", "{reply}");
}

#[tokio::test]
async fn an_agent_that_starts_asking_during_the_upload_is_not_sent_the_message() {
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let mut watching = greet(&app.service).await;
    let image = app.upload("png", b"image").await;
    orca.hold_replies("agentSessionAttachment.uploadCommit");

    let prompt = json!({"type": "agent.prompt", "request_id": "prompt", "pane_id": CHAT, "text": "看", "expected_session": SESSION, "attachments": [image]});
    app.client.send(prompt).await;
    while orca.requests("agentSessionAttachment.uploadCommit").is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    orca.change_summary(SESSION, json!({"awaitsAnswer": true}));
    agent_until(&mut watching, |agent| agent["status"] == "blocked").await;
    orca.release_held_replies();
    let reply = app.client.receive().await;

    assert_eq!(reply["code"], "agent_action_refused", "{reply}");
    assert_eq!(orca.requests("agentSession.send").len(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn an_upload_folder_others_can_enter_is_not_read_from() {
    use std::os::unix::fs::PermissionsExt;
    let orca = orca_with_a_chat().await;
    let mut app = App::connect(&orca).await;
    let image = app.upload("png", b"image").await;
    let folder = PathBuf::from(&image).parent().unwrap().to_owned();
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();

    let reply = app.attach(SESSION, "看", &[&image]).await;

    assert_eq!(reply["code"], "invalid_message", "{reply}");
}
