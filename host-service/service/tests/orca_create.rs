use std::path::PathBuf;

use serde_json::{Value, json};

use crate::support::fake_orca::FakeOrca;
use crate::support::{HANG_LIMIT, TestClient, TestHostService, start_service_paired_with_orca, unique_socket};

const REPO: &str = "00000000-0000-4000-8000-0000000000aa";
const WORKSPACE: &str = "00000000-0000-4000-8000-0000000000aa::/Users/demo/Projects/seed-list";
const NEW_WORKSPACE: &str = "00000000-0000-4000-8000-0000000000aa::/Users/demo/Projects/seed-list-fix";

async fn orca() -> FakeOrca {
    let orca = FakeOrca::start().await;
    orca.answers(
        "repo.list",
        json!({"repos": [
            {"id": REPO, "path": "/Users/demo/Projects/seed-list", "displayName": "seed-list", "kind": "git"},
            {"id": "notes", "path": "/Users/demo/notes", "displayName": "notes", "kind": "folder", "executionHostId": "local"},
            {"id": "far", "path": "/srv/far", "displayName": "far", "kind": "git", "connectionId": "ssh-1"},
            {"id": "farther", "path": "/srv/farther", "displayName": "farther", "kind": "git", "executionHostId": "ssh:2"},
        ]}),
    );
    orca.answers(
        "worktree.list",
        json!({"worktrees": [
            {"id": WORKSPACE, "repoId": REPO, "hostId": "local", "path": "/Users/demo/Projects/seed-list", "displayName": "main", "branch": "refs/heads/main"},
            {"id": "archived", "repoId": REPO, "hostId": "local", "path": "/a", "displayName": "old", "branch": "refs/heads/old", "isArchived": true},
            {"id": "elsewhere", "repoId": REPO, "hostId": "ssh:2", "path": "/b", "displayName": "far", "branch": "refs/heads/far"},
        ], "totalCount": 3, "truncated": false}),
    );
    orca.answers(
        "preflight.installedAgents",
        json!({"agents": ["claude", "codex", "gemini", "amp"], "settings": {"disabledTuiAgents": ["amp"], "defaultTuiAgent": "codex"}}),
    );
    orca.answers(
        "bots.agentChoices",
        json!({"agents": ["claude", "codex"], "defaultAgent": "claude", "unavailable": {"codex": "signedOut"},
            "newChatAgents": [{"agent": "claude"}, {"agent": "codex", "unavailable": "signedOut"}]}),
    );
    orca.answers(
        "agentSession.modelCatalog",
        json!({"origin": "account", "listingNamesConfiguredModel": true, "models": [
            {"id": "opus", "label": "Opus 5.5", "isDefault": true, "supportsAutoMode": true, "defaultEffort": "high",
                "efforts": [{"value": "low", "label": "Low"}, {"value": "high", "label": "High"}], "chatEfforts": [{"value": "ultra", "label": "Ultra"}]},
            {"id": "haiku", "label": "Haiku 5.5", "isDefault": false, "efforts": []},
            {"id": "secret", "label": "Secret", "hidden": true, "efforts": []},
        ]}),
    );
    orca.answers("worktree.create", json!({"worktree": {"id": NEW_WORKSPACE}}));
    orca.answers("agent.launchReplay", launched("journaled"));
    orca.answers(
        "project.list",
        json!({"projects": [{"id": "project-1", "sourceRepoIds": [REPO], "members": []}]}),
    );
    orca.answers("bots.create", json!({"bot": {"id": "bot-new", "name": "小幫手"}}));
    orca.answers("bots.chat.open", json!({"sessionId": "session-new"}));
    orca.answers(
        "bots.groups.create",
        json!({"group": {"id": "group-1", "members": [{"botId": "bot-a", "sessionId": "session-new"}, {"botId": "bot-b", "sessionId": "session-b"}]}}),
    );
    orca.open_chat("chat-new", "session-new");
    orca
}

fn launched(prompt: &str) -> Value {
    json!({"operationId": "x", "outcome": {"kind": "structured", "sessionId": "session-new"}, "prompt": {"outcome": prompt}})
}

fn hello() -> Value {
    json!({"type": "hello", "request_id": "hello", "protocol_version": 1, "app_version": "0.63.0", "accepts_agent_sources": true, "accepts_herdr_state": true})
}

async fn app(orca: &FakeOrca, home: Option<PathBuf>) -> (TestHostService, TestClient) {
    let service = start_service_paired_with_orca(unique_socket(), orca, home, None).await;
    let mut client = TestClient::connect(&service).await;
    let welcome = client.request(hello()).await;
    assert!(welcome["features"].as_array().unwrap().contains(&json!("agent_source_create")), "{welcome}");
    until_listed(&mut client).await;
    (service, client)
}

async fn until_listed(client: &mut TestClient) {
    let deadline = tokio::time::Instant::now() + HANG_LIMIT;
    while tokio::time::Instant::now() < deadline {
        let list = client.request(json!({"type": "agents.list", "request_id": "list"})).await;
        if list["agents"].as_array().is_some_and(|agents| !agents.is_empty()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("Orca 的對話沒有出現在清單上");
}

async fn ask(client: &mut TestClient, mut message: Value) -> Value {
    message["request_id"] = json!("r");
    message["source"] = json!("orca");
    client.send(message).await;
    loop {
        let reply = client.receive_within(HANG_LIMIT).await;
        if reply["type"] != "request.accepted" {
            return reply;
        }
    }
}

fn chat(fields: Value) -> Value {
    let mut project = json!({"project_id": REPO, "agent": "claude", "opening": "chat"});
    for (field, value) in fields.as_object().unwrap() {
        project[field] = value.clone();
    }
    json!({"type": "agent_source.create", "idempotency_key": "key-1", "project": project})
}

fn plain_chat(fields: Value) -> Value {
    let mut chat = json!({"agent": "claude", "opening": "chat"});
    for (field, value) in fields.as_object().unwrap() {
        chat[field] = value.clone();
    }
    json!({"type": "agent_source.create", "idempotency_key": "key-1", "chat": chat})
}

fn bot(fields: Value) -> Value {
    let mut bot = json!({"name": "小幫手", "agent": "claude"});
    for (field, value) in fields.as_object().unwrap() {
        bot[field] = value.clone();
    }
    json!({"type": "agent_source.create", "idempotency_key": "key-1", "bot": bot})
}

fn group(name: &str, bots: Value) -> Value {
    json!({"type": "agent_source.create", "idempotency_key": "key-1", "bot_group": {"name": name, "bot_ids": bots}})
}

fn refusal(reply: &Value) -> &str {
    assert_eq!(reply["outcome"], "refused", "{reply}");
    reply["reason"].as_str().unwrap()
}

#[tokio::test]
async fn projects_on_this_computer_are_listed_with_their_workspaces() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(&mut client, json!({"type": "agent_source.projects"})).await;

    assert_eq!(reply["type"], "agent_source.projects.result", "{reply}");
    assert_eq!(
        reply["projects"],
        json!([
            {"id": REPO, "name": "seed-list", "path": "/Users/demo/Projects/seed-list", "can_add_workspace": true,
                "workspaces": [{"id": WORKSPACE, "name": "main", "path": "/Users/demo/Projects/seed-list", "branch": "main"}]},
            {"id": "notes", "name": "notes", "path": "/Users/demo/notes", "can_add_workspace": false, "workspaces": []},
        ])
    );
}

#[tokio::test]
async fn a_chat_offers_the_installed_agents_and_how_each_can_be_opened() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let options = json!({"type": "agent_source.create_options", "kind": "project", "agent": "claude", "workspace_id": WORKSPACE});
    let reply = ask(&mut client, options).await;

    assert_eq!(
        reply["agents"],
        json!([
            {"agent": "claude", "opens": ["chat", "terminal"]},
            {"agent": "codex", "opens": ["terminal"]},
            {"agent": "gemini", "opens": ["terminal"]},
        ]),
        "{reply}"
    );
    assert_eq!(reply["default_agent"], "codex");
    assert_eq!(
        reply["choices"],
        json!({"permission_modes": [], "models": [
            {"value": "opus", "display": "Opus 5.5", "is_default": true, "default_effort": "high", "effort_options": ["low", "high"], "chat_effort_options": ["ultra"]},
            {"value": "haiku", "display": "Haiku 5.5", "is_default": false, "effort_options": [], "unavailable_permission_modes": ["auto"]},
        ]})
    );
    assert_eq!(orca.requests("preflight.installedAgents")[0]["params"]["worktreeId"], WORKSPACE);
    assert_eq!(orca.requests("agentSession.modelCatalog")[0]["params"]["worktree"], format!("id:{WORKSPACE}"));
}

#[tokio::test]
async fn a_model_list_orca_cannot_give_is_left_out() {
    let orca = orca().await;
    orca.answers("agentSession.modelCatalog", json!({"origin": "unknown"}));
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(
        &mut client,
        json!({"type": "agent_source.create_options", "kind": "project", "agent": "gemini"}),
    )
    .await;

    assert_eq!(reply["choices"], json!({"permission_modes": []}), "{reply}");
}

#[tokio::test]
async fn a_bot_offers_the_agents_that_can_be_one_and_permission_modes_the_host_allows() {
    let orca = orca().await;
    let (service, mut client) = app(&orca, None).await;
    let options = json!({"type": "agent_source.create_options", "kind": "bot", "agent": "claude"});

    let reply = ask(&mut client, options.clone()).await;
    assert_eq!(reply["agents"], json!([{"agent": "claude", "opens": ["chat"]}]), "{reply}");
    assert_eq!(reply["default_agent"], "claude");
    assert_eq!(
        reply["choices"]["permission_modes"],
        json!(["normal", "acceptEdits", "bypassPermissions", "auto"])
    );

    std::fs::write(service.state_path.join("host-policy.json"), r#"{"allow_bypass_permissions": false}"#).unwrap();
    let reply = ask(&mut client, options).await;
    assert_eq!(reply["choices"]["permission_modes"], json!(["normal", "acceptEdits", "auto"]));
    let refused = ask(&mut client, bot(json!({"permission_mode": "bypassPermissions"}))).await;
    assert_eq!(refusal(&refused), "option_unavailable");
    assert!(orca.requests("bots.create").is_empty());
}

#[tokio::test]
async fn a_group_offers_the_existing_bots() {
    let orca = orca().await;
    orca.answers(
        "bots.list",
        json!({"bots": [{"id": "bot-a", "name": "甲", "agent": "claude"}, {"id": "bot-b", "name": "乙"}], "botsEnabled": true}),
    );
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(&mut client, json!({"type": "agent_source.create_options", "kind": "bot_group"})).await;

    assert_eq!(
        reply["bots"],
        json!([{"id": "bot-a", "name": "甲", "agent": "claude"}, {"id": "bot-b", "name": "乙"}]),
        "{reply}"
    );
    assert_eq!(reply["agents"], Value::Null);
}

#[tokio::test]
async fn a_bot_is_listed_with_its_project_only_when_orca_is_sure() {
    let orca = orca().await;
    orca.answers(
        "bots.list",
        json!({"botsEnabled": true, "bots": [
            {"id": "bot-a", "name": "甲", "agent": "claude", "projectId": "project-1"},
            {"id": "bot-b", "name": "乙"},
            {"id": "bot-c", "name": "丙", "projectId": "gone"},
            {"id": "bot-d", "name": "丁", "projectId": "nameless"},
            {"id": "bot-e", "name": "戊", "projectId": "twice"},
        ]}),
    );
    let project = |id: &str, name: Value| json!({"id": id, "displayName": name, "sourceRepoIds": [], "members": []});
    let projects = [
        project("project-1", json!("seed-list")),
        project("nameless", Value::Null),
        project("twice", json!("one")),
        project("twice", json!("two")),
    ];
    orca.answers("project.list", json!({ "projects": projects }));
    let (_service, mut client) = app(&orca, None).await;
    let options = json!({"type": "agent_source.create_options", "kind": "bot_group"});
    let listed = |project: Value| {
        let mut bots = json!([{"id": "bot-a", "name": "甲", "agent": "claude"}, {"id": "bot-b", "name": "乙"}, {"id": "bot-c", "name": "丙"},
            {"id": "bot-d", "name": "丁"}, {"id": "bot-e", "name": "戊"}]);
        if !project.is_null() {
            bots[0]["project"] = project;
        }
        bots
    };

    let reply = ask(&mut client, options.clone()).await;
    assert_eq!(reply["bots"], listed(json!("seed-list")), "{reply}");

    orca.refuse_with("project.list", "runtime_error");
    let reply = ask(&mut client, options).await;
    assert_eq!(reply["bots"], listed(Value::Null), "問不到專案時 Bot 照樣列出:{reply}");
}

#[tokio::test]
async fn a_chat_in_an_existing_workspace_can_be_opened_right_away() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let new = chat(json!({"workspace_id": WORKSPACE, "model": "opus", "effort": "high", "first_message": "修好登入"}));
    let reply = ask(&mut client, new).await;

    assert_eq!(
        reply,
        json!({"type": "agent_source.create.result", "request_id": "r", "outcome": "created", "conversation": "orca:chat-new",
            "workspace_id": WORKSPACE, "first_message": "delivered"})
    );
    assert!(orca.requests("worktree.create").is_empty());
    let mut asked = orca.requests("agent.launchReplay")[0]["params"].clone();
    assert!(asked.as_object_mut().unwrap().remove("operationId").is_some_and(|id| id.is_string()));
    assert_eq!(
        asked,
        json!({"agent": "claude", "surface": "chat", "presentation": "background", "target": {"kind": "existing", "worktree": format!("id:{WORKSPACE}")},
            "sessionOptions": {"model": "opus", "effort": "high"}, "prompt": {"text": "修好登入", "delivery": "submit"}})
    );
}

#[tokio::test]
async fn a_command_line_chat_is_found_by_its_terminal() {
    let orca = orca().await;
    let pane = "5b0c6f7e-1d2a-4c3b-8e4f-a0b1c2d3e4f5:00000000-0000-4000-8000-0000000000cc";
    orca.open_agent_terminal(pane, "root-t", "codex", "");
    orca.answers("agent.launchReplay", json!({"outcome": {"kind": "terminal", "paneKey": pane}}));
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(&mut client, chat(json!({"workspace_id": WORKSPACE, "agent": "codex", "opening": "terminal"}))).await;

    assert_eq!(reply["conversation"], "orca:terminal:1b1bd240d639ca8ec48f39207f4a47da", "{reply}");
    assert_eq!(reply["first_message"], Value::Null);
    assert_eq!(orca.requests("agent.launchReplay")[0]["params"]["surface"], "terminal");
}

#[tokio::test]
async fn a_first_message_that_was_not_delivered_is_told_apart() {
    for (theirs, ours) in [
        ("handed-to-terminal", "delivered"),
        ("not-delivered", "not_delivered"),
        ("unconfirmed", "unknown"),
    ] {
        let orca = orca().await;
        orca.answers("agent.launchReplay", launched(theirs));
        let (_service, mut client) = app(&orca, None).await;

        let reply = ask(&mut client, chat(json!({"workspace_id": WORKSPACE, "first_message": "修好登入"}))).await;

        assert_eq!((&reply["outcome"], &reply["first_message"]), (&json!("created"), &json!(ours)), "{reply}");
    }
}

#[tokio::test]
async fn sending_the_same_creation_again_does_not_create_another() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    let new = chat(json!({"new_workspace_name": " fix "}));

    let first = ask(&mut client, new.clone()).await;
    let again = ask(&mut client, new).await;

    assert_eq!(
        (&first["outcome"], &first["workspace_id"]),
        (&json!("created"), &json!(NEW_WORKSPACE)),
        "{first}"
    );
    assert_eq!(again, first);
    let made = orca.requests("worktree.create");
    assert_eq!(made.len(), 1);
    assert_eq!(
        (&made[0]["params"]["repo"], &made[0]["params"]["name"]),
        (&json!(format!("id:{REPO}")), &json!("fix"))
    );
    assert!(made[0]["params"]["clientMutationId"].is_string());
    assert_eq!(orca.requests("agent.launchReplay").len(), 1);
}

#[tokio::test]
async fn a_new_workspace_whose_agent_did_not_start_is_reported_and_not_made_again() {
    let orca = orca().await;
    orca.refuse_with("agent.launchReplay", "agent_launch_surface_unavailable");
    let (_service, mut client) = app(&orca, None).await;
    let new = chat(json!({"new_workspace_name": "fix"}));

    let first = ask(&mut client, new.clone()).await;
    let again = ask(&mut client, new).await;

    assert_eq!(
        first,
        json!({"type": "agent_source.create.result", "request_id": "r", "outcome": "workspace_only", "workspace_id": NEW_WORKSPACE, "reason": "chat_unavailable"})
    );
    assert_eq!(again, first);
    assert_eq!(orca.requests("worktree.create").len(), 1);
}

#[tokio::test]
async fn a_start_with_an_unknown_result_is_unconfirmed_and_not_tried_again() {
    let orca = orca().await;
    orca.refuse_with("agent.launchReplay", "agent_session_operation_unknown");
    let (_service, mut client) = app(&orca, None).await;
    let new = chat(json!({"new_workspace_name": "fix"}));

    let first = ask(&mut client, new.clone()).await;
    let again = ask(&mut client, new).await;

    assert_eq!(
        (&first["outcome"], &first["workspace_id"]),
        (&json!("unconfirmed"), &json!(NEW_WORKSPACE)),
        "{first}"
    );
    assert_eq!(again, first);
    assert_eq!(orca.requests("agent.launchReplay").len(), 1);
}

#[tokio::test]
async fn a_workspace_orca_did_not_make_starts_no_agent() {
    for (code, outcome, reason) in [
        ("worktree_create_collision", "refused", json!("workspace_name_taken")),
        ("repo_not_found", "refused", json!("project_not_found")),
        ("runtime_error", "unconfirmed", Value::Null),
    ] {
        let orca = orca().await;
        orca.refuse_with("worktree.create", code);
        let (_service, mut client) = app(&orca, None).await;

        let reply = ask(&mut client, chat(json!({"new_workspace_name": "fix"}))).await;

        assert_eq!((&reply["outcome"], &reply["reason"]), (&json!(outcome), &reason), "{code}:{reply}");
        assert!(orca.requests("agent.launchReplay").is_empty());
    }
}

#[tokio::test]
async fn an_agent_that_is_missing_or_cannot_chat_is_refused_before_a_workspace_is_made() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    for (number, (agent, reason)) in [("cursor", "agent_not_installed"), ("amp", "agent_not_installed"), ("codex", "chat_unavailable")]
        .into_iter()
        .enumerate()
    {
        let mut new = chat(json!({"new_workspace_name": "fix", "agent": agent}));
        new["idempotency_key"] = json!(format!("key-{number}"));
        assert_eq!(refusal(&ask(&mut client, new).await), reason, "{agent}");
    }

    assert!(orca.requests("worktree.create").is_empty());
}

#[tokio::test]
async fn an_option_that_is_not_offered_is_refused_before_a_workspace_is_made() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    for (number, (options, outcome)) in [
        (json!({"model": "gone"}), "refused"),
        (json!({"effort": "max"}), "refused"),
        (json!({"effort": "ultra", "opening": "terminal"}), "refused"),
        (json!({"effort": "ultra"}), "created"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut new = chat(options.clone());
        new["project"]["new_workspace_name"] = json!("fix");
        new["idempotency_key"] = json!(format!("key-{number}"));
        let reply = ask(&mut client, new).await;
        assert_eq!(reply["outcome"], outcome, "{options}:{reply}");
        if outcome == "refused" {
            assert_eq!(reply["reason"], "option_unavailable");
            assert!(orca.requests("worktree.create").is_empty());
        }
    }
}

#[tokio::test]
async fn a_project_that_asks_about_its_setup_gets_no_new_workspace_from_here() {
    let orca = orca().await;
    let hooks = |policy: &str| json!({"hasHooksFile": true, "hooks": {"scripts": {"setup": "npm ci"}}, "setupRunPolicy": policy, "source": "orca.yaml"});
    orca.answers("repo.hooks", hooks("ask"));
    let (_service, mut client) = app(&orca, None).await;

    let refused = ask(&mut client, chat(json!({"new_workspace_name": "fix"}))).await;
    assert_eq!(refusal(&refused), "setup_choice_required");
    assert!(orca.requests("worktree.create").is_empty());

    orca.answers("repo.hooks", hooks("run-by-default"));
    let mut new = chat(json!({"new_workspace_name": "fix"}));
    new["idempotency_key"] = json!("key-2");
    assert_eq!(ask(&mut client, new).await["outcome"], "created");
}

#[tokio::test]
async fn a_bot_opens_a_chat_with_what_was_picked() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let new = bot(json!({"name": " 小幫手 ", "project_id": REPO, "model": "opus", "effort": "high", "permission_mode": "acceptEdits"}));
    let reply = ask(&mut client, new).await;

    assert_eq!(
        reply,
        json!({"type": "agent_source.create.result", "request_id": "r", "outcome": "created", "conversation": "orca:chat-new"})
    );
    let mut asked = orca.requests("bots.create")[0]["params"].clone();
    assert!(asked.as_object_mut().unwrap().remove("clientWriteId").is_some_and(|id| id.is_string()));
    assert_eq!(
        asked,
        json!({"name": "小幫手", "agent": "claude", "projectId": "project-1", "permissionMode": "accept-edits",
            "launch": {"model": "opus", "options": {"effort": "high"}}})
    );
    assert_eq!(orca.requests("bots.chat.open")[0]["params"]["botId"], "bot-new");
}

#[tokio::test]
async fn a_bot_whose_chat_did_not_open_was_still_created() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    for (code, not_opened) in [("bot_not_found", json!(true)), ("runtime_error", Value::Null)] {
        orca.refuse_with("bots.chat.open", code);
        let mut new = bot(json!({}));
        new["idempotency_key"] = json!(code);

        let reply = ask(&mut client, new).await;

        assert_eq!((&reply["outcome"], &reply["conversation"]), (&json!("created"), &Value::Null), "{reply}");
        assert_eq!(reply["chat_not_opened"], not_opened, "沒有打開就不用等;不知道時照舊等清單:{reply}");
    }
}

#[tokio::test]
async fn every_reason_a_bot_cannot_be_made_is_told_apart() {
    for (code, outcome, reason) in [
        ("bot_name_taken", "refused", json!("name_taken")),
        ("bots_disabled", "refused", json!("turned_off")),
        ("runtime_error", "unconfirmed", Value::Null),
    ] {
        let orca = orca().await;
        orca.refuse_with("bots.create", code);
        let (_service, mut client) = app(&orca, None).await;
        let reply = ask(&mut client, bot(json!({}))).await;
        assert_eq!((&reply["outcome"], &reply["reason"]), (&json!(outcome), &reason), "{code}:{reply}");
        assert!(orca.requests("bots.chat.open").is_empty());
    }

    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    for (number, (fields, reason)) in [
        (json!({"name": "  "}), "invalid_name"),
        (json!({"name": "字".repeat(65)}), "invalid_name"),
        (json!({"name": "a\nb"}), "invalid_name"),
        (json!({"agent": "codex"}), "agent_not_installed"),
        (json!({"permission_mode": "whatever"}), "option_unavailable"),
        (json!({"project_id": "gone"}), "project_not_found"),
        (json!({"model": "gone"}), "option_unavailable"),
        (json!({"model": "haiku", "effort": "high"}), "option_unavailable"),
        (json!({"model": "haiku", "permission_mode": "auto"}), "option_unavailable"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut new = bot(fields.clone());
        new["idempotency_key"] = json!(format!("key-{number}"));
        assert_eq!(refusal(&ask(&mut client, new).await), reason, "{fields}");
    }
    assert!(orca.requests("bots.create").is_empty());
}

#[tokio::test]
async fn a_group_is_made_from_existing_bots() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(&mut client, group("審查", json!(["bot-a", "bot-b"]))).await;

    assert_eq!(
        (&reply["outcome"], &reply["conversation"]),
        (&json!("created"), &json!("orca:chat-new")),
        "{reply}"
    );
    let asked = &orca.requests("bots.groups.create")[0]["params"];
    assert_eq!((&asked["name"], &asked["botIds"]), (&json!("審查"), &json!(["bot-a", "bot-b"])));
    assert!(asked["clientWriteId"].is_string());

    orca.refuse_with("bots.groups.create", "groupBotGone");
    let mut gone = group("審查", json!(["bot-z"]));
    gone["idempotency_key"] = json!("key-2");
    assert_eq!(refusal(&ask(&mut client, gone).await), "bot_not_found");
    let mut nameless = group("", json!(["bot-a"]));
    nameless["idempotency_key"] = json!("key-3");
    assert_eq!(refusal(&ask(&mut client, nameless).await), "invalid_name");
}

#[tokio::test]
async fn a_group_nobody_has_spoken_in_yet_can_be_opened_right_away() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    orca.open_group("審查", &[("甲", "bot-group-member-a"), ("乙", "bot-group-member-b")]);
    orca.answers(
        "bots.groups.create",
        json!({"group": {"id": "group-1", "name": "審查", "members": [{"botId": "bot-甲", "sessionId": "bot-group-member-a"}]}}),
    );

    let reply = ask(&mut client, group("審查", json!(["bot-甲", "bot-乙"]))).await;

    assert_eq!(
        (&reply["outcome"], &reply["conversation"]),
        (&json!("created"), &json!("orca:bot-group-member-a")),
        "{reply}"
    );
}

#[tokio::test]
async fn only_a_folder_in_the_allowed_range_becomes_a_project() {
    let orca = orca().await;
    orca.answers("repo.add", json!({"repo": {"id": "added"}}));
    let home = tempfile::tempdir().unwrap();
    let repository = home.path().join("app");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    std::fs::create_dir(home.path().join("notes")).unwrap();
    std::fs::write(home.path().join("a.txt"), "").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (_service, mut client) = app(&orca, Some(home.path().to_owned())).await;
    let add = |path: PathBuf| json!({"type": "agent_source.add_project", "path": path});

    let added = ask(&mut client, add(repository.clone())).await;
    assert_eq!((&added["outcome"], &added["project_id"]), (&json!("created"), &json!("added")), "{added}");
    ask(&mut client, add(home.path().join("notes"))).await;
    let asked: Vec<Value> = orca.requests("repo.add").iter().map(|request| request["params"].clone()).collect();
    let asked: Vec<_> = asked
        .iter()
        .map(|asked| (PathBuf::from(asked["path"].as_str().unwrap()), asked["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(asked.len(), 2);
    assert!(asked[0].0.ends_with("app") && asked[0].1 == "git", "{asked:?}");
    assert!(asked[1].0.ends_with("notes") && asked[1].1 == "folder", "{asked:?}");

    for (path, reason) in [
        (elsewhere.path().to_owned(), "folder_not_allowed"),
        (home.path().join("missing"), "folder_not_found"),
        (home.path().join("a.txt"), "folder_not_found"),
    ] {
        assert_eq!(refusal(&ask(&mut client, add(path)).await), reason);
    }
    assert_eq!(orca.requests("repo.add").len(), 2);
}

#[tokio::test]
async fn a_read_only_device_can_look_but_not_create() {
    let orca = orca().await;
    let (service, _client) = app(&orca, None).await;
    let token = service.pair_device("唯讀", true).device_token;
    let mut reader = TestClient::connect_with_token(&service, Some(&token)).await;
    reader.request(hello()).await;

    assert_eq!(
        ask(&mut reader, json!({"type": "agent_source.projects"})).await["type"],
        "agent_source.projects.result"
    );
    assert_eq!(ask(&mut reader, bot(json!({}))).await["code"], "read_only_device");
    let add = json!({"type": "agent_source.add_project", "path": "/tmp"});
    assert_eq!(ask(&mut reader, add).await["code"], "read_only_device");
    assert!(orca.requests("bots.create").is_empty());
}

#[tokio::test]
async fn a_request_names_exactly_one_thing_and_one_workspace() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    let mut both = chat(json!({"workspace_id": WORKSPACE}));
    both["bot"] = json!({"name": "a", "agent": "claude"});

    for wrong in [
        json!({"type": "agent_source.create", "idempotency_key": "k"}),
        both,
        chat(json!({})),
        {
            let mut both = plain_chat(json!({}));
            both["bot"] = json!({"name": "a", "agent": "claude"});
            both
        },
        chat(json!({"workspace_id": WORKSPACE, "new_workspace_name": "fix"})),
    ] {
        assert_eq!(ask(&mut client, wrong.clone()).await["code"], "invalid_message", "{wrong}");
    }
    let unknown = json!({"type": "agent_source.projects", "request_id": "r", "source": "t3"});
    assert_eq!(client.request(unknown).await["code"], "agent_action_unsupported");
}

#[tokio::test]
async fn an_orca_that_cannot_create_is_not_asked_to() {
    let orca = orca().await;
    orca.set_status(|status| {
        let capabilities = status["capabilities"].as_array_mut().unwrap();
        capabilities.retain(|capability| {
            !["bots.create", "agent.launch."]
                .iter()
                .any(|prefix| capability.as_str().unwrap().starts_with(prefix))
        });
    });
    let (_service, mut client) = app(&orca, None).await;

    assert_eq!(
        ask(&mut client, chat(json!({"workspace_id": WORKSPACE}))).await["code"],
        "agent_action_unsupported"
    );
    assert_eq!(ask(&mut client, bot(json!({}))).await["code"], "agent_action_unsupported");
    assert!(orca.requests("agent.launchReplay").is_empty() && orca.requests("bots.create").is_empty());
}

#[tokio::test]
async fn a_plain_chat_opens_in_the_folder_orca_picks_and_only_once() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    let new = plain_chat(json!({"model": "opus", "effort": "ultra", "first_message": "幫我想晚餐"}));

    let first = ask(&mut client, new.clone()).await;
    let again = ask(&mut client, new).await;

    assert_eq!(
        first,
        json!({"type": "agent_source.create.result", "request_id": "r", "outcome": "created", "conversation": "orca:chat-new", "first_message": "delivered"})
    );
    assert_eq!(again, first);
    let launched = orca.requests("agent.launchReplay");
    assert_eq!(launched.len(), 1);
    let sent = &launched[0]["params"];
    assert_eq!(sent["target"], json!({"kind": "existing", "worktree": "id:global-floating-terminal"}));
    assert_eq!((&sent["agent"], &sent["surface"]), (&json!("claude"), &json!("chat")));
    assert!(orca.requests("worktree.create").is_empty());
}

#[tokio::test]
async fn a_plain_chat_says_what_to_fill_in() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(&mut client, json!({"type": "agent_source.create_options", "kind": "chat", "agent": "claude"})).await;

    assert_eq!(
        reply["fields"],
        json!([
            {"name": "agent", "is_required": true},
            {"name": "opening", "is_required": true},
            {"name": "model", "is_required": false},
            {"name": "effort", "is_required": false},
            {"name": "first_message", "is_required": false},
        ]),
        "{reply}"
    );
    assert_eq!(reply["agents"][0], json!({"agent": "claude", "opens": ["chat", "terminal"]}));
    assert_eq!(reply["choices"]["models"][0]["value"], "opus");
    let project = ask(&mut client, json!({"type": "agent_source.create_options", "kind": "project"})).await;
    assert_eq!(project.get("fields"), None, "{project}");
}

#[tokio::test]
async fn a_plain_chat_with_an_unknown_result_is_unconfirmed_and_not_tried_again() {
    let orca = orca().await;
    orca.refuse_with("agent.launchReplay", "agent_session_operation_unknown");
    let (_service, mut client) = app(&orca, None).await;

    let first = ask(&mut client, plain_chat(json!({}))).await;
    let again = ask(&mut client, plain_chat(json!({}))).await;

    assert_eq!(
        first,
        json!({"type": "agent_source.create.result", "request_id": "r", "outcome": "unconfirmed"})
    );
    assert_eq!(again, first);
    assert_eq!(orca.requests("agent.launchReplay").len(), 1);
}

#[tokio::test]
async fn a_plain_chat_that_cannot_open_is_refused_with_the_reason() {
    for (fields, reason) in [
        (json!({"agent": "amp"}), "agent_not_installed"),
        (json!({"agent": "codex"}), "chat_unavailable"),
        (json!({"model": "gone"}), "option_unavailable"),
    ] {
        let orca = orca().await;
        let (_service, mut client) = app(&orca, None).await;
        assert_eq!(refusal(&ask(&mut client, plain_chat(fields)).await), reason);
        assert!(orca.requests("agent.launchReplay").is_empty());
    }
    let orca = orca().await;
    orca.refuse_with("agent.launchReplay", "agent_launch_surface_unavailable");
    let (_service, mut client) = app(&orca, None).await;
    assert_eq!(refusal(&ask(&mut client, plain_chat(json!({}))).await), "chat_unavailable");
}

#[tokio::test]
async fn an_orca_without_a_place_for_plain_chats_is_not_asked_to_open_one() {
    for is_enabled in [json!(false), Value::Null] {
        let orca = orca().await;
        let (_service, mut client) = app(&orca, None).await;
        orca.set_status(|status| status["floatingWorkspaceEnabled"] = is_enabled);

        assert_eq!(ask(&mut client, plain_chat(json!({}))).await["code"], "agent_action_unsupported");
        let options = json!({"type": "agent_source.create_options", "kind": "chat"});
        assert_eq!(ask(&mut client, options).await["code"], "agent_action_unsupported");
        assert!(orca.requests("agent.launchReplay").is_empty());
    }
}

#[tokio::test]
async fn a_plain_chat_is_not_opened_when_orca_does_not_say_whether_it_can() {
    let orca = orca().await;
    let (_service, mut client) = app(&orca, None).await;
    orca.refuse(Some("status.get"));

    let status = client.request(json!({"type": "ade.status", "request_id": "ade"})).await;

    let ades = status["ades"].as_array().unwrap();
    let ade = ades.iter().find(|ade| ade["id"] == "orca").unwrap();
    assert_eq!(ade["creates"], json!(["project", "bot", "bot_group"]), "{ade}");
    assert_eq!(ade["cannot_create"], json!([{"kind": "chat", "reason": "unknown"}]));
    let reply = ask(&mut client, plain_chat(json!({}))).await;
    assert_eq!(reply["type"], "error", "{reply}");
    assert!(orca.requests("agent.launchReplay").is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_folder_whose_name_is_not_text_is_refused_and_does_not_stop_the_request() {
    use std::os::unix::ffi::OsStrExt;
    let orca = orca().await;
    let home = tempfile::tempdir().unwrap();
    let real = home.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, home.path().join("link")).unwrap();
    let (_service, mut client) = app(&orca, Some(home.path().to_owned())).await;

    let reply = ask(&mut client, json!({"type": "agent_source.add_project", "path": home.path().join("link")})).await;

    assert_eq!(refusal(&reply), "refused");
    assert!(orca.requests("repo.add").is_empty());
}

/// 模型的形狀照 Orca 1.4.329:`effortsKnown: false` 是推理強度還不知道,不是沒有(#631)。
fn unsure_catalog(unsure: Value) -> Value {
    json!({"origin": "probe", "listingNamesConfiguredModel": true, "models": [
        {"id": "known", "label": "Known", "isDefault": true, "efforts": [{"value": "low"}]},
        unsure,
        {"id": "none", "label": "None", "isDefault": false, "efforts": []},
    ]})
}

fn unsure_model() -> Value {
    json!({"id": "unsure", "label": "Unsure", "isDefault": false, "efforts": [], "effortsKnown": false})
}

/// 帶著 `unsure` 再問時 Orca 查到了它的推理強度。
fn probed_model() -> Value {
    json!({"id": "unsure", "label": "Unsure", "isDefault": false, "efforts": [{"value": "high"}]})
}

async fn asking_orca() -> FakeOrca {
    let orca = orca().await;
    orca.answers("agentSession.modelCatalog", unsure_catalog(unsure_model()));
    orca.answers_for_model("unsure", unsure_catalog(probed_model()));
    orca
}

async fn offered_models(client: &mut TestClient, mut request: Value) -> Value {
    request["type"] = json!("agent_source.create_options");
    request["agent"] = json!("claude");
    let reply = ask(client, request).await;
    reply["choices"]["models"].clone()
}

#[tokio::test]
async fn unknown_effort_levels_are_not_reported_as_none() {
    for kind in ["project", "bot"] {
        let orca = asking_orca().await;
        let (_service, mut client) = app(&orca, None).await;

        let models = offered_models(&mut client, json!({"kind": kind})).await;

        assert_eq!(models[1]["effort_options_unknown"], true, "{kind}: {models}");
        assert_eq!(
            (&models[0]["effort_options_unknown"], &models[2]["effort_options_unknown"]),
            (&Value::Null, &Value::Null)
        );
        assert!(orca.requests("agentSession.modelCatalog")[0]["params"]["selectedModel"].is_null());
    }
}

#[tokio::test]
async fn the_picked_model_is_asked_about_again() {
    let orca = asking_orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let models = offered_models(&mut client, json!({"kind": "bot", "model": "unsure"})).await;

    assert_eq!(orca.requests("agentSession.modelCatalog")[0]["params"]["selectedModel"], "unsure");
    assert_eq!(models[1]["effort_options"], json!(["high"]), "{models}");
    assert_eq!(models[1]["effort_options_unknown"], Value::Null, "{models}");
}

#[tokio::test]
async fn levels_still_unknown_after_asking_again_are_reported_as_unknown() {
    let orca = asking_orca().await;
    orca.answers_for_model("unsure", unsure_catalog(unsure_model()));
    let (_service, mut client) = app(&orca, None).await;

    let models = offered_models(&mut client, json!({"kind": "bot", "model": "unsure"})).await;

    assert_eq!(models[1]["effort_options_unknown"], true, "{models}");
}

#[tokio::test]
async fn an_orca_that_does_not_take_a_picked_model_still_lists_the_models() {
    let orca = asking_orca().await;
    orca.refuse_selected_model();
    let (_service, mut client) = app(&orca, None).await;

    let models = offered_models(&mut client, json!({"kind": "bot", "model": "unsure"})).await;

    assert_eq!(models[1]["effort_options_unknown"], true, "{models}");
}

#[tokio::test]
async fn a_level_found_by_asking_again_is_accepted() {
    for request in [
        bot(json!({"model": "unsure", "effort": "high"})),
        chat(json!({"workspace_id": WORKSPACE, "model": "unsure", "effort": "high"})),
    ] {
        let orca = asking_orca().await;
        let (_service, mut client) = app(&orca, None).await;

        let reply = ask(&mut client, request).await;

        assert_eq!(reply["outcome"], "created", "{reply}");
        assert_eq!(orca.requests("agentSession.modelCatalog")[0]["params"]["selectedModel"], "unsure");
    }
}

/// Orca 自己的檢查也不收確認不了的推理強度;app 這時本來就沒有選項可選。
#[tokio::test]
async fn a_level_that_cannot_be_confirmed_is_still_refused() {
    let orca = asking_orca().await;
    orca.answers_for_model("unsure", unsure_catalog(unsure_model()));
    let (_service, mut client) = app(&orca, None).await;

    let refused = ask(&mut client, bot(json!({"model": "unsure", "effort": "high"}))).await;

    assert_eq!(refusal(&refused), "option_unavailable");
    assert!(orca.requests("bots.create").is_empty());
}

/// 帶模型的查詢沒給清單時(例如逐模型查詢失敗),不能比沒選模型時拿到的少。
#[tokio::test]
async fn a_picked_model_query_without_a_list_falls_back_to_the_plain_one() {
    let orca = asking_orca().await;
    orca.answers_for_model("unsure", json!({"origin": "unknown"}));
    let (_service, mut client) = app(&orca, None).await;

    let models = offered_models(&mut client, json!({"kind": "bot", "model": "unsure"})).await;

    assert_eq!(models[1]["effort_options_unknown"], true, "{models}");
}

/// 沒選推理強度就沒有要逐模型查的,不讓建立多等一次查詢。
#[tokio::test]
async fn creating_without_a_level_does_not_ask_about_the_model() {
    let orca = asking_orca().await;
    let (_service, mut client) = app(&orca, None).await;

    let reply = ask(&mut client, bot(json!({"model": "unsure"}))).await;

    assert_eq!(reply["outcome"], "created", "{reply}");
    assert!(orca.requests("agentSession.modelCatalog")[0]["params"]["selectedModel"].is_null());
}
