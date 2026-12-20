//! Claude 的 slash 清單(raychiutw/purrdr.host#106):`slash.list`。
//! 只讀家目錄(`files.home`)底下的 `.claude`;以真正的 WebSocket client 連上主機服務，
//! 測試資料放在暫存家目錄(不碰真正的 ~/.claude)。

use crate::support;

use std::path::{Path, PathBuf};

use purrdr_host_service::transcript::TranscriptEnvironment;
use serde_json::{Value, json};
use support::{FakeHerdr, FileServiceOptions, TestClient, TestHostService, recorded, start_file_service};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    base: PathBuf,
    home: PathBuf,
    /// Claude 設定目錄(相對家目錄):預設 `.claude`,測試可指定 `CLAUDE_CONFIG_DIR` 的替身。
    config: String,
    _herdr: FakeHerdr,
    service: TestHostService,
}

impl Fixture {
    async fn start() -> Fixture {
        Fixture::start_with_config(None).await
    }

    /// herdr 回報一個 pane `w1:p1` 的 agent(種類為 `agent`):工作資料夾是 `base/project`,session 是 `session-1`。
    async fn start_with_agent(agent: &str) -> Fixture {
        Fixture::start_inner(None, Some(agent.to_owned())).await
    }

    /// `config_dir` 是相對家目錄的設定目錄(等同環境變數 `CLAUDE_CONFIG_DIR`);用注入的 `TranscriptEnvironment`,不動全域環境變數。
    async fn start_with_config(config_dir: Option<&str>) -> Fixture {
        Fixture::start_inner(config_dir, None).await
    }

    async fn start_with_agent_and_config(agent: &str, config_dir: &str) -> Fixture {
        Fixture::start_inner(Some(config_dir), Some(agent.to_owned())).await
    }

    async fn start_inner(config_dir: Option<&str>, agent: Option<String>) -> Fixture {
        let root = tempfile::tempdir_in(support::test_files_directory()).unwrap();
        let canonical = std::fs::canonicalize(root.path()).unwrap().to_string_lossy().into_owned();
        let base = PathBuf::from(canonical.strip_prefix(r"\\?\").unwrap_or(&canonical));
        let home = base.join("home");
        let state = home.join("host-state");
        std::fs::create_dir_all(&state).unwrap();
        let mut replies = vec![("ping", recorded("ping.ndjson"))];
        if let Some(agent) = agent {
            let project = base.join("project");
            std::fs::create_dir_all(&project).unwrap();
            replies.push(("session.snapshot", snapshot_with_agent(&agent, &project)));
        }
        let herdr = FakeHerdr::start(replies).await;
        let service = start_file_service(
            herdr.socket.clone(),
            FileServiceOptions {
                transcripts: TranscriptEnvironment {
                    home: Some(home.clone()),
                    claude_config_dir: config_dir.map(|relative| home.join(relative)),
                    ..TranscriptEnvironment::default()
                },
                temporary_directory: None,
                state_directory: Some(state),
            },
        )
        .await;
        Fixture {
            _root: root,
            base,
            home,
            config: config_dir.unwrap_or(".claude").to_owned(),
            _herdr: herdr,
            service,
        }
    }

    /// 寫檔(相對家目錄),必要時建立資料夾。
    fn write(&self, relative: &str, contents: &str) {
        write_at(&self.home.join(relative), contents);
    }

    /// 寫檔(相對 `project` 資料夾,也就是 herdr 回報的工作資料夾)。
    fn write_project(&self, relative: &str, contents: &str) {
        write_at(&self.base.join("project").join(relative), contents);
    }

    /// 寫 session-1 的對話紀錄(在 Claude 設定目錄的 projects 底下)。
    fn write_transcript(&self, lines: &[Value]) {
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        write_at(&self.home.join(&self.config).join("projects/some-folder/session-1.jsonl"), &text);
    }

    async fn slash_list_for(&self, pane_id: &str) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        let reply = client.request(json!({"type": "slash.list", "request_id": "s1", "pane_id": pane_id})).await;
        assert_eq!(reply["type"], "slash.list.result", "{reply}");
        reply
    }

    /// 新版 app 的請求:帶 `per_agent: true`,依 Pane 的 Agent 回自己的清單。
    async fn slash_list_per_agent_for(&self, pane_id: &str) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        let reply = client
            .request(json!({"type": "slash.list", "request_id": "s1", "pane_id": pane_id, "per_agent": true}))
            .await;
        assert_eq!(reply["type"], "slash.list.result", "{reply}");
        reply
    }

    async fn slash_list(&self) -> Value {
        let mut client = TestClient::connect(&self.service).await;
        let welcome = client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
        assert_eq!(welcome["type"], "welcome");
        let reply = client.request(json!({"type": "slash.list", "request_id": "s1"})).await;
        assert_eq!(reply["type"], "slash.list.result", "{reply}");
        assert_eq!(reply["request_id"], "s1");
        reply
    }
}

fn write_at(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn names(reply: &Value) -> Vec<String> {
    reply["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["name"].as_str().unwrap().to_owned())
        .collect()
}

fn command<'a>(reply: &'a Value, name: &str) -> &'a Value {
    reply["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == name)
        .unwrap_or_else(|| panic!("沒有 {name}:{reply}"))
}

/// 安裝一個 plugin:installed_plugins.json 的一筆(`user` 層)與它的 plugin.json。
fn install_plugin(fixture: &Fixture, key: &str, install: &str, manifest: &str) {
    let path = fixture.home.join(install);
    let entry = json!({"scope": "user", "installPath": path.to_string_lossy(), "version": "1.0.0"});
    let installed = fixture.home.join(&fixture.config).join("plugins/installed_plugins.json");
    let mut document: Value = std::fs::read_to_string(&installed)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(json!({"version": 2, "plugins": {}}));
    document["plugins"][key] = json!([entry]);
    write_at(&installed, &document.to_string());
    write_at(&path.join(".claude-plugin/plugin.json"), manifest);
}

#[tokio::test]
async fn without_a_claude_folder_the_list_is_empty() {
    let fixture = Fixture::start().await;

    let reply = fixture.slash_list().await;

    assert_eq!(reply["commands"], json!([]));
    assert_eq!(reply["disabled_plugins"], json!([]));
    assert_eq!(reply["truncated"], false);
}

#[tokio::test]
async fn user_skills_and_commands_use_frontmatter_names_hints_and_summaries() {
    let fixture = Fixture::start().await;
    fixture.write(
        ".claude/skills/release/SKILL.md",
        "---\nname: release\ndescription: >-\n  Cut a release\n  for the ledger app\nargument-hint: <version>\n---\nbody that must never be returned\n",
    );
    fixture.write(".claude/skills/folder-name/SKILL.md", "---\ndescription: 'It''s quoted'\n---\n");
    fixture.write(
        ".claude/skills/hidden/SKILL.md",
        "---\nname: hidden\nuser-invocable: false\ndescription: nope\n---\n",
    );
    fixture.write(".claude/commands/deploy.md", "---\r\ndescription: \"Deploy\\tit\"\r\n---\r\n");
    fixture.write(".claude/commands/db/migrate.md", "---\ndescription: Run the migrations\n---\n");
    fixture.write(".claude/commands/not-markdown.txt", "---\ndescription: ignored\n---\n");

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["db:migrate", "deploy", "folder-name", "release"]);
    assert_eq!(command(&reply, "release")["summary"], "Cut a release for the ledger app");
    assert_eq!(command(&reply, "release")["argument_hint"], "<version>");
    assert_eq!(command(&reply, "release")["source"], "user");
    assert!(command(&reply, "release").get("plugin").is_none());
    assert_eq!(command(&reply, "folder-name")["summary"], "It's quoted");
    assert_eq!(command(&reply, "deploy")["summary"], "Deploy\tit");
    assert_eq!(command(&reply, "db:migrate")["summary"], "Run the migrations");
    assert!(command(&reply, "db:migrate").get("argument_hint").is_none());
    assert!(!reply.to_string().contains("must never be returned"), "{reply}");
}

#[tokio::test]
async fn plugin_skills_follow_declared_nested_paths_and_default_commands() {
    let fixture = Fixture::start().await;
    install_plugin(
        &fixture,
        "mattpocock-skills@mattpocock",
        ".claude/plugins/cache/mattpocock/mattpocock-skills/1.0.0",
        r#"{"name":"mattpocock-skills","skills":["./skills/engineering/tdd","./skills/productivity/"]}"#,
    );
    let root = ".claude/plugins/cache/mattpocock/mattpocock-skills/1.0.0";
    fixture.write(
        &format!("{root}/skills/engineering/tdd/SKILL.md"),
        "---\nname: tdd\ndescription: Test-driven development.\n---\n",
    );
    fixture.write(&format!("{root}/skills/engineering/undeclared/SKILL.md"), "---\nname: undeclared\n---\n");
    fixture.write(
        &format!("{root}/skills/productivity/handoff/SKILL.md"),
        "---\nname: handoff\nargument-hint: What next?\n---\n",
    );
    // 宣告了 skills 路徑，預設的 skills/ 就不再掃;commands 沒宣告，用預設 commands/。
    fixture.write(&format!("{root}/skills/stray/SKILL.md"), "---\nname: stray\n---\n");
    fixture.write(&format!("{root}/commands/review.md"), "---\ndescription: Review it\n---\n");
    fixture.write(&format!("{root}/commands/git/commit.md"), "---\ndescription: Commit\n---\n");
    fixture.write(".claude/skills/mine/SKILL.md", "---\nname: mine\n---\n");

    let reply = fixture.slash_list().await;

    assert_eq!(
        names(&reply),
        [
            "mine",
            "mattpocock-skills:git:commit",
            "mattpocock-skills:handoff",
            "mattpocock-skills:review",
            "mattpocock-skills:tdd"
        ]
    );
    let tdd = command(&reply, "mattpocock-skills:tdd");
    assert_eq!(tdd["source"], "plugin");
    assert_eq!(tdd["plugin"], "mattpocock-skills");
    assert_eq!(tdd["summary"], "Test-driven development.");
    assert_eq!(command(&reply, "mattpocock-skills:handoff")["argument_hint"], "What next?");
    assert_eq!(reply["disabled_plugins"], json!([]));
}

#[tokio::test]
async fn disabled_plugins_are_reported_without_their_commands() {
    let fixture = Fixture::start().await;
    install_plugin(
        &fixture,
        "frontend-design@official",
        ".claude/plugins/cache/official/frontend-design/1",
        r#"{"name":"frontend-design"}"#,
    );
    fixture.write(
        ".claude/plugins/cache/official/frontend-design/1/skills/frontend-design/SKILL.md",
        "---\nname: frontend-design\n---\n",
    );
    install_plugin(
        &fixture,
        "superpowers@official",
        ".claude/plugins/cache/official/superpowers/1",
        r#"{"name":"superpowers"}"#,
    );
    fixture.write(
        ".claude/plugins/cache/official/superpowers/1/skills/brainstorming/SKILL.md",
        "---\nname: brainstorming\n---\n",
    );
    fixture.write(
        ".claude/settings.json",
        r#"{"enabledPlugins":{"frontend-design@official":false,"superpowers@official":true}}"#,
    );

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["superpowers:brainstorming"]);
    assert_eq!(reply["disabled_plugins"], json!(["frontend-design"]));
}

#[tokio::test]
async fn entries_that_escape_through_dotdot_or_symlinks_are_not_listed() {
    let fixture = Fixture::start().await;
    let outside = fixture.base.join("outside");
    write_at(&outside.join("stolen/SKILL.md"), "---\nname: stolen\n---\n");
    write_at(&outside.join("plugin/skills/leaked/SKILL.md"), "---\nname: leaked\n---\n");
    write_at(&outside.join("cmds/leaked-command.md"), "---\ndescription: x\n---\n");
    #[cfg(unix)]
    {
        std::fs::create_dir_all(fixture.home.join(".claude/skills")).unwrap();
        std::os::unix::fs::symlink(outside.join("stolen"), fixture.home.join(".claude/skills/stolen")).unwrap();
        std::fs::create_dir_all(fixture.home.join(".claude/commands")).unwrap();
        std::os::unix::fs::symlink(outside.join("cmds"), fixture.home.join(".claude/commands/linked")).unwrap();
    }
    // plugin 安裝在家目錄之外。
    let installed = json!({"version": 2, "plugins": {"leaky@m": [{"scope": "user", "installPath": outside.join("plugin").to_string_lossy()}]}});
    write_at(&fixture.home.join(".claude/plugins/installed_plugins.json"), &installed.to_string());
    // plugin 在家目錄內，但宣告的路徑用 .. 跳出去。
    install_plugin(
        &fixture,
        "dotdot@m",
        ".claude/plugins/cache/dotdot",
        &json!({"name": "dotdot", "skills": ["../../../../../outside"], "commands": ["./../../../../../outside/cmds"]}).to_string(),
    );
    fixture.write(".claude/skills/safe/SKILL.md", "---\nname: safe\n---\n");

    let reply = fixture.slash_list().await;

    let listed = names(&reply);
    assert!(listed.contains(&"safe".to_owned()), "{reply}");
    for leaked in [
        "stolen",
        "leaked",
        "leaked-command",
        "linked:leaked-command",
        "leaky:leaked",
        "dotdot:leaked",
        "dotdot:stolen",
    ] {
        assert!(!listed.contains(&leaked.to_owned()), "{leaked}: {reply}");
    }
    assert_eq!(listed, ["safe"], "{reply}");
}

#[tokio::test]
async fn malformed_json_files_give_an_empty_plugin_part_not_an_error() {
    let fixture = Fixture::start().await;
    fixture.write(".claude/plugins/installed_plugins.json", "{ not json");
    fixture.write(".claude/settings.json", "[1,2");
    fixture.write(".claude/skills/ok/SKILL.md", "---\nname: ok\n---\n");

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["ok"]);
}

#[tokio::test]
async fn the_claude_config_dir_replaces_the_default_claude_folder() {
    let fixture = Fixture::start_with_config(Some("elsewhere/claude-config")).await;
    fixture.write("elsewhere/claude-config/commands/custom.md", "---\ndescription: from config dir\n---\n");
    fixture.write(".claude/commands/default.md", "---\ndescription: from the default folder\n---\n");
    install_plugin(
        &fixture,
        "tools@market",
        "elsewhere/claude-config/plugins/cache/market/tools/1",
        r#"{"name":"tools"}"#,
    );
    fixture.write(
        "elsewhere/claude-config/plugins/cache/market/tools/1/commands/run.md",
        "---\ndescription: run\n---\n",
    );
    fixture.write("elsewhere/claude-config/settings.json", r#"{"enabledPlugins":{"tools@market":true}}"#);

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["custom", "tools:run"]);
}

#[tokio::test]
async fn settings_local_json_overrides_enabled_plugins_in_both_directions() {
    let fixture = Fixture::start().await;
    for (key, name) in [("off-locally@market", "off-locally"), ("on-locally@market", "on-locally")] {
        let install = format!(".claude/plugins/cache/market/{name}/1");
        install_plugin(&fixture, key, &install, &format!(r#"{{"name":"{name}"}}"#));
        fixture.write(&format!("{install}/commands/go.md"), "---\ndescription: go\n---\n");
    }
    fixture.write(
        ".claude/settings.json",
        r#"{"enabledPlugins":{"off-locally@market":true,"on-locally@market":false}}"#,
    );
    fixture.write(
        ".claude/settings.local.json",
        r#"{"enabledPlugins":{"off-locally@market":false,"on-locally@market":true}}"#,
    );

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["on-locally:go"]);
    assert_eq!(reply["disabled_plugins"], json!(["off-locally"]));
}

#[tokio::test]
async fn a_plugin_may_declare_a_single_command_file_and_a_single_skill_file() {
    let fixture = Fixture::start().await;
    let root = ".claude/plugins/cache/market/solo/1";
    install_plugin(
        &fixture,
        "solo@market",
        root,
        r#"{"name":"solo","commands":"./extras/one-off.md","skills":["./extras/pick/SKILL.md"]}"#,
    );
    fixture.write(&format!("{root}/extras/one-off.md"), "---\ndescription: single command\n---\n");
    fixture.write(&format!("{root}/extras/pick/SKILL.md"), "---\ndescription: single skill\n---\n");
    fixture.write(&format!("{root}/extras/other.md"), "---\ndescription: not declared\n---\n");

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["solo:one-off", "solo:pick"]);
    assert_eq!(command(&reply, "solo:one-off")["summary"], "single command");
}

#[tokio::test]
async fn a_utf8_bom_before_the_frontmatter_is_ignored() {
    let fixture = Fixture::start().await;
    fixture.write(".claude/skills/bom/SKILL.md", "\u{feff}---\nname: bom\ndescription: with bom\n---\n");
    fixture.write(".claude/commands/bom-command.md", "\u{feff}---\ndescription: command with bom\n---\n");

    let reply = fixture.slash_list().await;

    assert_eq!(names(&reply), ["bom", "bom-command"]);
    assert_eq!(command(&reply, "bom")["summary"], "with bom");
}

/// herdr 的 snapshot:一個 pane `w1:p1`,agent 種類與工作資料夾由參數決定,session 是 `session-1`。
fn snapshot_with_agent(agent: &str, cwd: &Path) -> Value {
    json!({"id": "", "result": {"type": "session_snapshot", "snapshot": {
        "workspaces": [{"workspace_id": "w1", "label": "demo"}],
        "agents": [{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "agent": agent, "agent_status": "idle",
                    "cwd": cwd.to_string_lossy(),
                    "agent_session": {"source": "herdr:agent", "agent": agent, "kind": "id", "value": "session-1"}}]
    }}})
}

fn skill_listing(names: &[&str], content: &str, initial: bool) -> Value {
    json!({"type": "attachment", "attachment": {"type": "skill_listing", "content": content, "names": names, "isInitial": initial}})
}

fn sources(reply: &Value) -> Vec<(String, String)> {
    reply["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| (command["name"].as_str().unwrap().to_owned(), command["source"].as_str().unwrap().to_owned()))
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected.iter().map(|(name, source)| ((*name).to_owned(), (*source).to_owned())).collect()
}

#[tokio::test]
async fn project_commands_and_skills_are_listed_with_the_project_source_and_win_over_user_ones() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(".claude/commands/deploy.md", "---\ndescription: user deploy\n---\n");
    fixture.write(".claude/commands/user-only.md", "---\ndescription: user\n---\n");
    fixture.write_project(".claude/commands/deploy.md", "---\ndescription: project deploy\nargument-hint: <env>\n---\n");
    fixture.write_project(".claude/commands/ops/restart.md", "---\ndescription: restart\n---\n");
    fixture.write_project(".claude/skills/audit/SKILL.md", "---\nname: audit\ndescription: audit it\n---\nsecret body\n");

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(
        sources(&reply),
        pairs(&[("audit", "project"), ("deploy", "project"), ("ops:restart", "project"), ("user-only", "user")])
    );
    assert_eq!(command(&reply, "deploy")["summary"], "project deploy");
    assert_eq!(command(&reply, "deploy")["argument_hint"], "<env>");
    assert!(!reply.to_string().contains("secret body"));
}

#[tokio::test]
async fn without_a_pane_id_the_project_layer_is_not_read() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write_project(".claude/commands/deploy.md", "---\ndescription: project deploy\n---\n");

    let reply = fixture.slash_list().await;

    assert_eq!(reply["commands"], json!([]));
}

#[tokio::test]
async fn an_unknown_pane_falls_back_to_the_user_layer_only() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(".claude/commands/mine.md", "---\ndescription: mine\n---\n");
    fixture.write_project(".claude/commands/deploy.md", "---\ndescription: project deploy\n---\n");

    let reply = fixture.slash_list_for("w9:p9").await;

    assert_eq!(names(&reply), ["mine"]);
}

#[tokio::test]
async fn project_entries_that_escape_the_project_through_symlinks_are_not_listed() {
    #[cfg(unix)]
    {
        let fixture = Fixture::start_with_agent("claude").await;
        write_at(&fixture.base.join("elsewhere/leak.md"), "---\ndescription: leak\n---\n");
        fixture.write_project(".claude/commands/own.md", "---\ndescription: own\n---\n");
        std::os::unix::fs::symlink(fixture.base.join("elsewhere/leak.md"), fixture.base.join("project/.claude/commands/leak.md")).unwrap();

        let reply = fixture.slash_list_for("w1:p1").await;

        assert_eq!(names(&reply), ["own"]);
    }
}

#[tokio::test]
async fn session_skills_come_from_the_last_initial_skill_listing_and_later_increments() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(".claude/commands/mine.md", "---\ndescription: from disk\n---\n");
    fixture.write_transcript(&[
        skill_listing(&["old-skill"], "- old-skill: stale", true),
        json!({"type": "user", "message": {"content": "hello"}}),
        skill_listing(
            &["mine", "builtin-thing", "pe:review"],
            "- mine: from listing\n- builtin-thing: Claude's own\n- pe:review: plugin review",
            true,
        ),
        skill_listing(&["later", "bad name!"], "- later: added later\n- bad name!: nope", false),
    ]);

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(
        sources(&reply),
        pairs(&[("mine", "user"), ("pe:review", "plugin"), ("builtin-thing", "session"), ("later", "session")])
    );
    assert_eq!(command(&reply, "pe:review")["plugin"], "pe");
    assert_eq!(command(&reply, "later")["summary"], "added later");
    assert_eq!(command(&reply, "mine")["summary"], "from disk");
}

#[tokio::test]
async fn a_session_listing_fills_an_empty_summary_of_a_same_named_disk_command() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(".claude/commands/mine.md", "---\nargument-hint: <x>\n---\n");
    fixture.write_transcript(&[skill_listing(&["mine"], "- mine: from listing", true)]);

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(command(&reply, "mine")["summary"], "from listing");
    assert_eq!(command(&reply, "mine")["source"], "user");
}

#[tokio::test]
async fn a_missing_transcript_or_a_non_claude_agent_gives_no_session_entries() {
    let missing = Fixture::start_with_agent("claude").await;
    let reply = missing.slash_list_for("w1:p1").await;
    assert_eq!(reply["commands"], json!([]));

    let other = Fixture::start_with_agent("pi").await;
    other.write_transcript(&[skill_listing(&["sneaky"], "- sneaky: no", true)]);
    other.write_project(".claude/commands/deploy.md", "---\ndescription: project deploy\n---\n");
    let reply = other.slash_list_for("w1:p1").await;
    assert_eq!(names(&reply), ["deploy"]);
}

#[tokio::test]
async fn project_settings_and_project_scoped_plugin_installs_apply_to_the_project() {
    let fixture = Fixture::start_with_agent("claude").await;
    let project = fixture.base.join("project");
    let user_install = fixture.home.join("plugins/user-version");
    let project_install = fixture.home.join("plugins/project-version");
    let off_install = fixture.home.join("plugins/off");
    write_at(
        &fixture.home.join(".claude/plugins/installed_plugins.json"),
        &json!({"version": 2, "plugins": {
            "tool@market": [
                {"scope": "user", "installPath": user_install.to_string_lossy()},
                {"scope": "project", "projectPath": project.to_string_lossy(), "installPath": project_install.to_string_lossy()}
            ],
            "other@market": [{"scope": "project", "projectPath": "/somewhere/else", "installPath": off_install.to_string_lossy()}],
            "off@market": [{"scope": "user", "installPath": off_install.to_string_lossy()}]
        }})
        .to_string(),
    );
    write_at(&user_install.join(".claude-plugin/plugin.json"), r#"{"name":"tool"}"#);
    write_at(&user_install.join("commands/user-version.md"), "---\ndescription: user\n---\n");
    write_at(&project_install.join(".claude-plugin/plugin.json"), r#"{"name":"tool"}"#);
    write_at(&project_install.join("commands/project-version.md"), "---\ndescription: project\n---\n");
    write_at(&off_install.join(".claude-plugin/plugin.json"), r#"{"name":"off"}"#);
    write_at(&off_install.join("commands/x.md"), "---\ndescription: x\n---\n");
    fixture.write_project(".claude/settings.local.json", r#"{"enabledPlugins":{"off@market":false}}"#);

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(names(&reply), ["tool:project-version"]);
    assert_eq!(reply["disabled_plugins"], json!(["off"]));
}

#[tokio::test]
async fn a_project_that_is_the_home_folder_does_not_relabel_user_commands() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(".claude/commands/mine.md", "---\ndescription: mine\n---\n");
    fixture._herdr.set_reply("session.snapshot", snapshot_with_agent("claude", &fixture.home));

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(command(&reply, "mine")["source"], "user");
}

#[tokio::test]
async fn a_transcript_that_is_a_symlink_to_an_excluded_or_outside_file_is_not_read() {
    #[cfg(unix)]
    {
        let fixture = Fixture::start_with_agent("claude").await;
        let listing = format!(
            "{}
",
            skill_listing(&["sneaky"], "- sneaky: no", true)
        );
        write_at(&fixture.home.join(".ssh/stolen.jsonl"), &listing);
        write_at(&fixture.base.join("elsewhere/stolen.jsonl"), &listing);
        for (index, target) in [fixture.home.join(".ssh/stolen.jsonl"), fixture.base.join("elsewhere/stolen.jsonl")]
            .into_iter()
            .enumerate()
        {
            let link = fixture.home.join(".claude/projects/some-folder/session-1.jsonl");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();

            let reply = fixture.slash_list_for("w1:p1").await;

            assert_eq!(reply["commands"], json!([]), "{index}: {reply}");
        }
    }
}

#[tokio::test]
async fn with_a_claude_config_dir_a_project_that_is_the_home_folder_lists_its_dot_claude_as_the_project_layer() {
    let fixture = Fixture::start_with_agent_and_config("claude", "custom-claude").await;
    fixture.write(
        "custom-claude/commands/mine.md",
        "---
description: mine
---
",
    );
    fixture.write(
        ".claude/commands/dotfolder.md",
        "---
description: d
---
",
    );
    fixture._herdr.set_reply("session.snapshot", snapshot_with_agent("claude", &fixture.home));

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(command(&reply, "mine")["source"], "user");
    assert_eq!(command(&reply, "dotfolder")["source"], "project");
}

#[tokio::test]
async fn non_boolean_enabled_plugins_values_from_a_higher_layer_do_not_re_enable_a_plugin() {
    let fixture = Fixture::start_with_agent("claude").await;
    let install = fixture.home.join("plugins/off");
    write_at(
        &fixture.home.join(".claude/plugins/installed_plugins.json"),
        &json!({"version": 2, "plugins": {"off@market": [{"scope": "user", "installPath": install.to_string_lossy()}]}}).to_string(),
    );
    write_at(&install.join(".claude-plugin/plugin.json"), r#"{"name":"off"}"#);
    write_at(
        &install.join("commands/x.md"),
        "---
description: x
---
",
    );
    fixture.write(".claude/settings.json", r#"{"enabledPlugins":{"off@market":false}}"#);
    fixture.write_project(".claude/settings.json", r#"{"enabledPlugins":{"off@market":"yes"}}"#);

    let reply = fixture.slash_list_for("w1:p1").await;

    assert_eq!(reply["commands"], json!([]));
    assert_eq!(reply["disabled_plugins"], json!(["off"]));
}

#[tokio::test]
async fn a_project_above_the_home_folder_or_at_the_root_is_not_scanned() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(
        ".claude/commands/mine.md",
        "---
description: mine
---
",
    );
    write_at(
        &fixture.base.join(".claude/commands/above.md"),
        "---
description: above
---
",
    );
    let root = if cfg!(windows) { PathBuf::from(r"C:\") } else { PathBuf::from("/") };
    for cwd in [fixture.base.clone(), root] {
        fixture._herdr.set_reply("session.snapshot", snapshot_with_agent("claude", &cwd));

        let reply = fixture.slash_list_for("w1:p1").await;

        assert_eq!(sources(&reply), pairs(&[("mine", "user")]), "{}: {reply}", cwd.display());
    }
}

// ---- 依 Agent 列出 Codex 與 Antigravity 的 skill(raychiutw/purrdr.host#385) ----

#[cfg(unix)] // 只有 unix 的共用案例測試用到(案例含 symlink);Windows 不編譯以免 dead_code 讓 -D warnings 失敗
const AGENT_CASES: &str = include_str!("../../../protocol/slash-list-agents-cases.json");

/// 把案例的檔案寫進暫存家目錄與工作資料夾(含 symlink)。
#[cfg(unix)] // 只有 unix 的共用案例測試用到(案例含 symlink);Windows 不編譯以免 dead_code 讓 -D warnings 失敗
fn materialize(fixture: &Fixture, case: &Value) {
    for (path, contents) in case["files"].as_object().into_iter().flatten() {
        fixture.write(path, contents.as_str().unwrap());
    }
    for (path, contents) in case["project_files"].as_object().into_iter().flatten() {
        fixture.write_project(path, contents.as_str().unwrap());
    }
    for (link, target) in case["symlinks"].as_object().into_iter().flatten() {
        let link = fixture.home.join(link);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.home.join(target.as_str().unwrap()), link).unwrap();
        #[cfg(not(unix))]
        let _ = (link, target);
    }
}

/// 只比對案例有寫的欄位;`prefix` 沒寫代表回應也不帶(省略就是 `/`)。
#[cfg(unix)] // 只有 unix 的共用案例測試用到(案例含 symlink);Windows 不編譯以免 dead_code 讓 -D warnings 失敗
fn entry_matches(actual: &Value, expected: &Value) -> bool {
    actual["name"] == expected["name"]
        && actual["source"] == expected["source"]
        && actual["summary"] == expected["summary"]
        && actual.get("plugin") == expected.get("plugin")
        && actual.get("prefix") == expected.get("prefix")
}

#[cfg(unix)]
#[tokio::test]
async fn every_shared_agent_case_lists_exactly_the_expected_entries() {
    let file: Value = serde_json::from_str(AGENT_CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 15, "案例數量變了:新增或刪除案例要同步這個數字");
    let mut failures = Vec::new();
    for case in cases {
        let fixture = Fixture::start_with_agent(case["agent"].as_str().unwrap()).await;
        materialize(&fixture, case);
        let reply = fixture.slash_list_per_agent_for("w1:p1").await;
        let expected = case["expected"].as_array().unwrap();
        let actual = reply["commands"].as_array().unwrap();
        let disabled = case.get("expected_disabled_plugins").cloned().unwrap_or(json!([]));
        let same = actual.len() == expected.len()
            && actual.iter().zip(expected).all(|(actual, expected)| entry_matches(actual, expected))
            && reply["agent"] == case["expected_agent"]
            && reply["disabled_plugins"] == disabled
            && reply["truncated"] == false;
        if !same {
            failures.push(format!("{}\n  實際 {}\n  期望 {}", case["name"], reply, case["expected"]));
        }
    }
    assert!(failures.is_empty(), "{} 個案例不符:\n{}", failures.len(), failures.join("\n"));
}

/// 錄下的 agy 1.6.1 `/` 選單裡,使用者 skill 的名稱與說明,逐項寫成 ~/.agents/skills 後主機必須原樣列出。
#[cfg(unix)]
#[tokio::test]
async fn the_recorded_antigravity_user_skills_are_all_listed_with_their_summaries() {
    let file: Value = serde_json::from_str(AGENT_CASES).unwrap();
    let recorded = file["antigravity_recorded_user_skills"].as_array().unwrap();
    assert_eq!(recorded.len(), 51);
    let fixture = Fixture::start_with_agent("agy").await;
    for skill in recorded {
        let name = skill["name"].as_str().unwrap();
        // 說明含冒號、引號時 frontmatter 要加引號;錄製的說明是選單顯示的單行文字。
        let description = skill["description"].as_str().unwrap().replace('"', "'");
        fixture.write(
            &format!(".agents/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: \"{description}\"\n---\nbody\n"),
        );
    }
    let reply = fixture.slash_list_per_agent_for("w1:p1").await;
    let mut expected: Vec<(String, String)> = recorded
        .iter()
        .map(|skill| {
            (
                skill["name"].as_str().unwrap().to_owned(),
                skill["description"].as_str().unwrap().replace('"', "'"),
            )
        })
        .collect();
    expected.sort();
    let actual: Vec<(String, String)> = reply["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| (command["name"].as_str().unwrap().to_owned(), command["summary"].as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(actual, expected);
    assert!(reply["commands"].as_array().unwrap().iter().all(|command| command["source"] == "user"));
}

#[tokio::test]
async fn the_welcome_advertises_slash_list_agents() {
    let fixture = Fixture::start().await;
    let mut client = TestClient::connect(&fixture.service).await;
    let welcome = client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
    let features = welcome["features"].as_array().unwrap();
    assert!(features.iter().any(|feature| feature == "slash_list_agents"), "{welcome}");
}

#[tokio::test]
async fn claude_replies_are_unchanged_and_say_claude_code() {
    let fixture = Fixture::start_with_agent("claude").await;
    fixture.write(".claude/commands/mine.md", "---\ndescription: mine\n---\n");
    fixture.write(".agents/skills/not-for-claude/SKILL.md", "---\nname: not-for-claude\ndescription: x\n---\n");

    let reply = fixture.slash_list_per_agent_for("w1:p1").await;

    assert_eq!(names(&reply), ["mine"]);
    assert_eq!(reply["agent"], "claude_code");
    assert!(reply["commands"][0].get("prefix").is_none());
}

#[tokio::test]
async fn a_pane_of_another_agent_kind_still_gets_claudes_list() {
    let fixture = Fixture::start_with_agent("pi").await;
    fixture.write(".claude/commands/mine.md", "---\ndescription: mine\n---\n");

    let reply = fixture.slash_list_per_agent_for("w1:p1").await;

    assert_eq!(names(&reply), ["mine"], "舊行為:不是 Codex／Antigravity 的 Pane 照舊回 Claude 的清單");
    assert_eq!(reply["agent"], "claude_code");
}

/// 舊版 app 不認得 prefix 與依 Agent 分的清單:沒帶 `per_agent` 時,Codex、Antigravity 的 Pane 照舊回 Claude 的清單,
/// 不帶 `agent`、不帶 `prefix`(帶了 `/名稱` 點了也沒用)。
#[tokio::test]
async fn without_per_agent_a_codex_or_antigravity_pane_still_gets_claudes_list() {
    for agent in ["codex", "agy"] {
        let fixture = Fixture::start_with_agent(agent).await;
        fixture.write(".claude/commands/mine.md", "---\ndescription: mine\n---\n");
        fixture.write(".agents/skills/agent-skill/SKILL.md", "---\nname: agent-skill\ndescription: x\n---\n");
        fixture.write(".codex/skills/codex-skill/SKILL.md", "---\nname: codex-skill\ndescription: x\n---\n");

        let reply = fixture.slash_list_for("w1:p1").await;

        assert_eq!(names(&reply), ["mine"], "{agent}");
        assert!(reply.get("agent").is_none(), "{agent}: {reply}");
        assert!(reply["commands"][0].get("prefix").is_none(), "{agent}");
    }
}

#[tokio::test]
async fn per_agent_false_behaves_like_the_old_request() {
    let fixture = Fixture::start_with_agent("codex").await;
    fixture.write(".claude/commands/mine.md", "---\ndescription: mine\n---\n");
    let mut client = TestClient::connect(&fixture.service).await;
    client.request(json!({"type": "hello", "request_id": "h1", "protocol_version": 1})).await;
    let reply = client
        .request(json!({"type": "slash.list", "request_id": "s1", "pane_id": "w1:p1", "per_agent": false}))
        .await;
    assert_eq!(names(&reply), ["mine"]);
    assert!(reply.get("agent").is_none());
}
