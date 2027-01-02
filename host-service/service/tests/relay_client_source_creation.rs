//! 以 client 在 herdr 以外的來源新增專案對話、Bot 與 Bot 群組。對面是行程內真的主機服務,herdr 是假的,來源是虛構的工具。

use std::sync::Arc;

use purrdr_host_service::HostServiceConfig;
use purrdr_host_service::agent_source::{AddEnd, CreateEnd, CreateOptions, NewInSource, Unavailable};
use purrdr_host_service::protocol::{
    AdeCreatableKind, AgentSourceAgent, AgentSourceAgentChoices, AgentSourceBot, AgentSourceCreateField, AgentSourceCreateFieldName, AgentSourceCreateReason,
    AgentSourceFirstMessage, AgentSourceModel, AgentSourceNewBot, AgentSourceNewBotGroup, AgentSourceNewChat, AgentSourceNewPlainChat, AgentSourceOpening,
    AgentSourceProject, AgentSourceWorkspace,
};
use purrdr_host_service::transcript::TranscriptEnvironment;
use purrdr_relay_client::{
    AgentFor, AgentKind, BotChat, BotId, Capability, ChatOpening, ChatPlace, Connection, Error, FirstMessage, NewBot, NewBotGroup, NewPlainChat, NewSourceChat,
    PermissionMode, PlainChatFieldName, ProjectId, ProjectWorkspaceId, SourceChatOutcome, SourceId,
};

use crate::relay_client_file_management::Disk;
use crate::relay_client_operations::herdr_with;
use crate::relay_client_other_sources::updated;
use crate::support::memory_source::{Creation, MemorySource, session};
use crate::support::relay_host::{RelayHost, Way, within};

fn creation() -> Creation {
    let agent = |agent: &str, opens: &[AgentSourceOpening]| AgentSourceAgent {
        agent: agent.to_owned(),
        opens: opens.to_vec(),
    };
    Creation {
        projects: vec![AgentSourceProject {
            id: "p".to_owned(),
            name: "seed\nlist".to_owned(),
            path: "/work/seed-list".to_owned(),
            can_add_workspace: true,
            workspaces: vec![AgentSourceWorkspace {
                id: "w".to_owned(),
                name: "main".to_owned(),
                path: "/work/seed-list".to_owned(),
                branch: Some("main".to_owned()),
            }],
        }],
        options: CreateOptions {
            agents: Some(vec![
                agent("claude", &[AgentSourceOpening::Chat, AgentSourceOpening::Terminal]),
                agent("sprout", &[AgentSourceOpening::Terminal]),
            ]),
            default_agent: Some("sprout".to_owned()),
            choices: Some(AgentSourceAgentChoices {
                models: Some(vec![AgentSourceModel {
                    value: "m-large".to_owned(),
                    display: "Large".to_owned(),
                    is_default: true,
                    default_effort: Some("high".to_owned()),
                    effort_options: vec!["low".to_owned(), "high".to_owned()],
                    chat_effort_options: Some(vec!["ultra".to_owned()]),
                    effort_options_unknown: None,
                    unavailable_permission_modes: Some(vec!["auto".to_owned(), "later".to_owned()]),
                }]),
                permission_modes: ["normal", "plan", "later"].map(str::to_owned).to_vec(),
            }),
            bots: Some(vec![
                bot("b", "小幫手", Some("led\u{7}ger")),
                bot("c", "另一個", None),
                bot("d", "空白", Some("")),
            ]),
            fields: Some(vec![
                field(AgentSourceCreateFieldName::Agent, true),
                field(AgentSourceCreateFieldName::Model, false),
                field(AgentSourceCreateFieldName::FirstMessage, false),
            ]),
        },
        add: AddEnd::Added { project: "added".to_owned() },
        create: created(None),
    }
}

fn field(name: AgentSourceCreateFieldName, is_required: bool) -> AgentSourceCreateField {
    AgentSourceCreateField { name, is_required }
}

fn bot(id: &str, name: &str, project: Option<&str>) -> AgentSourceBot {
    AgentSourceBot {
        id: id.to_owned(),
        name: name.to_owned(),
        agent: None,
        project: project.map(str::to_owned),
    }
}

fn created(first_message: Option<AgentSourceFirstMessage>) -> CreateEnd {
    CreateEnd::Created {
        session: Some("chat-1".to_owned()),
        workspace: Some("w".to_owned()),
        first_message,
    }
}

fn claude() -> AgentKind {
    AgentKind::from("claude".to_owned())
}

fn in_workspace() -> ChatPlace {
    ChatPlace::Workspace(ProjectWorkspaceId::from("w".to_owned()))
}

struct Fixture {
    tool: Arc<MemorySource>,
    disk: Disk,
    host: RelayHost,
    connection: Connection,
    source: SourceId,
}

impl Fixture {
    async fn start(way: Way) -> Self {
        let tool = MemorySource::new("seedling", "Seedling 2", vec![session("chat-1")]);
        tool.create_with(creation());
        let disk = Disk::with(&["app/a.txt"]);
        let (source, home) = (tool.clone(), disk.home.clone());
        let configure = move |config| HostServiceConfig {
            agent_sources: vec![source.clone() as _],
            transcripts: TranscriptEnvironment {
                home: Some(home.clone()),
                ..TranscriptEnvironment::default()
            },
            ..config
        };
        let host = RelayHost::start_with(herdr_with(&[]).await, configure).await;
        let connection = host.connect_including_other_sources(way).await;
        let source = SourceId::from("seedling".to_owned());
        updated(&mut connection.watch_other_chats(), |listed| !listed.chats.is_empty()).await;
        Fixture {
            tool,
            disk,
            host,
            connection,
            source,
        }
    }

    fn chat(&self, place: ChatPlace) -> NewSourceChat {
        NewSourceChat::new(&self.source, &ProjectId::from("p".to_owned()), place, &claude(), ChatOpening::Chat).unwrap()
    }

    fn ends(&self, create: CreateEnd) {
        self.tool.create_with(Creation { create, ..creation() });
    }
}

async fn what_can_be_chosen_is_what_the_host_says(way: Way) {
    let fixture = Fixture::start(way).await;
    let (connection, source) = (&fixture.connection, &fixture.source);
    assert!(connection.supports(Capability::SourceCreation));

    let projects = within(connection.source_projects(source)).await.unwrap();
    assert_eq!(projects.len(), 1);
    let project = &projects[0];
    assert_eq!((project.id.as_str(), project.name.as_str(), project.can_add_workspace), ("p", "seedlist", true));
    let workspace = &project.workspaces[0];
    assert_eq!((workspace.id.as_str(), workspace.branch.as_deref()), ("w", Some("main")));

    let agents = within(connection.source_agents(source, AgentFor::Chat(Some(&workspace.id)))).await.unwrap();
    let offered: Vec<_> = agents.agents.iter().map(|agent| (agent.name.as_str(), agent.opens.as_slice())).collect();
    assert_eq!(
        offered,
        [
            ("Claude Code", [ChatOpening::Chat, ChatOpening::Terminal].as_slice()),
            ("sprout", [ChatOpening::Terminal].as_slice())
        ]
    );
    assert_eq!(agents.default.unwrap().as_str(), "sprout");

    let choices = within(connection.agent_choices(source, AgentFor::Bot, &claude())).await.unwrap();
    let model = &choices.models.as_ref().unwrap()[0];
    assert_eq!(
        (model.id.as_str(), model.name.as_str(), model.is_default, model.default_effort.as_deref()),
        ("m-large", "Large", true, Some("high"))
    );
    assert_eq!(
        (model.efforts.join(" "), model.chat_efforts.join(" ")),
        ("low high".to_owned(), "ultra".to_owned())
    );
    assert_eq!(model.unavailable_permission_modes, [PermissionMode::Auto]);
    assert_eq!(choices.permission_modes, [PermissionMode::Manual, PermissionMode::Plan], "不認得的不給選");

    let bots = within(connection.source_bots(source)).await.unwrap();
    let listed: Vec<_> = bots.iter().map(|bot| (bot.id.as_str(), bot.name.as_str(), bot.project.as_deref())).collect();
    assert_eq!(listed, [("b", "小幫手", Some("ledger")), ("c", "另一個", None), ("d", "空白", None)]);
    let asked = |kind, agent: Option<&str>, workspace: Option<&str>| (kind, agent.map(str::to_owned), workspace.map(str::to_owned));
    assert_eq!(
        fixture.tool.asked_options(),
        [
            asked(AdeCreatableKind::Project, None, Some("w")),
            asked(AdeCreatableKind::Bot, Some("claude"), None),
            asked(AdeCreatableKind::BotGroup, None, None),
        ]
    );
}

async fn a_folder_on_the_host_becomes_a_project(way: Way) {
    let fixture = Fixture::start(way).await;
    let (connection, source) = (&fixture.connection, &fixture.source);

    let added = within(connection.add_project(source, &fixture.disk.path("app"))).await.unwrap();
    assert_eq!(added.as_str(), "added");
    let made = within(connection.create_folder(&fixture.disk.path(""), "new")).await.unwrap();
    within(connection.add_project(source, &made)).await.unwrap();
    let names: Vec<_> = fixture.tool.added().iter().map(|path| path.file_name().unwrap().to_owned()).collect();
    assert_eq!(names, ["app", "new"]);

    let outside = fixture.disk.outside.to_string_lossy().into_owned();
    assert_eq!(within(connection.add_project(source, &outside)).await, Err(Error::OutsideAllowedRoots));
    let missing = fixture.disk.path("missing");
    assert_eq!(within(connection.add_project(source, &missing)).await, Err(Error::FolderNotFound));
    assert_eq!(fixture.tool.added().len(), 2);

    fixture.tool.create_with(Creation {
        add: AddEnd::Unproven,
        ..creation()
    });
    assert_eq!(
        within(connection.add_project(source, &fixture.disk.path("app"))).await,
        Err(Error::OutcomeUnknown)
    );
}

async fn a_new_chat_can_be_opened_and_is_not_made_twice(way: Way) {
    let fixture = Fixture::start(way).await;
    fixture.ends(created(Some(AgentSourceFirstMessage::NotDelivered)));
    let choices = within(fixture.connection.agent_choices(&fixture.source, AgentFor::Chat(None), &claude()))
        .await
        .unwrap();
    let model = &choices.models.unwrap()[0];
    let new = fixture.chat(ChatPlace::NewWorkspace("fix".to_owned()));
    let new = new.with_options(Some(model), Some("low")).unwrap().with_first_message("修好登入").unwrap();

    let first = within(fixture.connection.create_source_chat(&new)).await.unwrap();
    let again = within(fixture.connection.create_source_chat(&new)).await.unwrap();

    let SourceChatOutcome::Created {
        chat,
        first_message,
        workspace,
    } = &first
    else {
        panic!("{first:?}")
    };
    assert_eq!(*first_message, Some(FirstMessage::NotDelivered), "和沒有建立分得出來");
    assert_eq!(*workspace, Some(ProjectWorkspaceId::from("w".to_owned())));
    let listed = within(fixture.connection.other_chats()).await.unwrap();
    assert_eq!(listed.chats[0].id, *chat.as_ref().unwrap());
    assert_eq!(again, first);
    assert_eq!(
        fixture.tool.created(),
        [NewInSource::Chat(AgentSourceNewChat {
            project_id: "p".to_owned(),
            workspace_id: None,
            new_workspace_name: Some("fix".to_owned()),
            agent: "claude".to_owned(),
            opening: AgentSourceOpening::Chat,
            model: Some("m-large".to_owned()),
            effort: Some("low".to_owned()),
            first_message: Some("修好登入".to_owned()),
        })]
    );
}

async fn a_plain_chat_needs_no_project_and_is_not_made_twice(way: Way) {
    let fixture = Fixture::start(way).await;
    let (connection, source) = (&fixture.connection, &fixture.source);
    assert!(connection.supports(Capability::PlainChatCreation));
    let form = within(connection.plain_chat_form(source)).await.unwrap();
    let fields: Vec<_> = form.fields.iter().map(|field| (field.name, field.is_required)).collect();
    assert_eq!(
        fields,
        [
            (PlainChatFieldName::Agent, true),
            (PlainChatFieldName::Model, false),
            (PlainChatFieldName::FirstMessage, false)
        ]
    );
    assert_eq!(form.agents.agents.len(), 2);
    let choices = within(connection.plain_chat_choices(source, &claude())).await.unwrap();
    assert!(fixture.tool.asked_options().iter().all(|(kind, _, _)| *kind == AdeCreatableKind::Chat));
    fixture.ends(CreateEnd::Created {
        session: Some("chat-1".to_owned()),
        workspace: None,
        first_message: Some(AgentSourceFirstMessage::Delivered),
    });
    let new = NewPlainChat::new(source, &claude(), ChatOpening::Chat).unwrap();
    let new = new.with_options(Some(&choices.models.unwrap()[0]), Some("low")).unwrap();
    let new = new.with_first_message("幫我想晚餐").unwrap();

    let first = within(connection.create_plain_chat(&new)).await.unwrap();
    let again = within(connection.create_plain_chat(&new)).await.unwrap();

    let listed = within(connection.other_chats()).await.unwrap();
    assert_eq!(first.chat.as_ref(), Some(&listed.chats[0].id));
    assert_eq!(first.first_message, Some(FirstMessage::Delivered));
    assert_eq!(again, first);
    assert_eq!(
        fixture.tool.created(),
        [NewInSource::PlainChat(AgentSourceNewPlainChat {
            agent: "claude".to_owned(),
            opening: AgentSourceOpening::Chat,
            model: Some("m-large".to_owned()),
            effort: Some("low".to_owned()),
            first_message: Some("幫我想晚餐".to_owned()),
        })]
    );
}

async fn a_plain_chat_that_was_not_made_is_told_apart_from_one_that_may_be(way: Way) {
    let fixture = Fixture::start(way).await;
    let new = || NewPlainChat::new(&fixture.source, &claude(), ChatOpening::Chat).unwrap();
    fixture.ends(CreateEnd::Refused(AgentSourceCreateReason::AgentNotInstalled));
    assert_eq!(within(fixture.connection.create_plain_chat(&new())).await, Err(Error::AgentNotInstalled));

    fixture.ends(CreateEnd::Unproven { workspace: None });
    let unproven = new();
    assert_eq!(within(fixture.connection.create_plain_chat(&unproven)).await, Err(Error::OutcomeUnknown));
    fixture.ends(created(None));
    assert_eq!(
        within(fixture.connection.create_plain_chat(&unproven)).await,
        Err(Error::OutcomeUnknown),
        "同一個不會再建立"
    );
    assert_eq!(fixture.tool.created().len(), 2);
}

async fn a_workspace_whose_agent_did_not_start_is_told_apart(way: Way) {
    let fixture = Fixture::start(way).await;
    fixture.ends(CreateEnd::WorkspaceOnly {
        workspace: "w-2".to_owned(),
        reason: AgentSourceCreateReason::ChatUnavailable,
    });
    let new = fixture.chat(ChatPlace::NewWorkspace("fix".to_owned()));

    let expected = SourceChatOutcome::WorkspaceOnly {
        workspace: ProjectWorkspaceId::from("w-2".to_owned()),
        reason: Error::ChatOpeningUnavailable,
    };
    assert_eq!(within(fixture.connection.create_source_chat(&new)).await, Ok(expected.clone()));
    assert_eq!(within(fixture.connection.create_source_chat(&new)).await, Ok(expected));
    assert_eq!(fixture.tool.created().len(), 1);

    fixture.ends(CreateEnd::Unproven {
        workspace: Some("w-3".to_owned()),
    });
    let unproven = SourceChatOutcome::WorkspaceOnly {
        workspace: ProjectWorkspaceId::from("w-3".to_owned()),
        reason: Error::OutcomeUnknown,
    };
    let new = fixture.chat(ChatPlace::NewWorkspace("fix-2".to_owned()));
    assert_eq!(within(fixture.connection.create_source_chat(&new)).await, Ok(unproven));
    let existing = fixture.chat(in_workspace());
    assert_eq!(within(fixture.connection.create_source_chat(&existing)).await, Err(Error::OutcomeUnknown));
}

async fn a_bot_and_a_group_open_a_chat(way: Way) {
    let fixture = Fixture::start(way).await;
    let (connection, source) = (&fixture.connection, &fixture.source);
    let bot = NewBot::new(source, "小幫手", &claude())
        .unwrap()
        .in_project(&ProjectId::from("p".to_owned()))
        .unwrap();
    let bot = bot.with_options(None, Some("high"), Some(PermissionMode::Manual)).unwrap();
    let bots = ["b", "c"].map(|id| BotId::from(id.to_owned()));
    let group = NewBotGroup::new(source, "審查", &bots).unwrap();

    let with_bot = within(connection.create_bot(&bot)).await.unwrap();
    let with_group = within(connection.create_bot_group(&group)).await.unwrap();

    let listed = within(connection.other_chats()).await.unwrap();
    let chat = &listed.chats[0].id;
    assert_eq!((with_bot, with_group), (BotChat::Opened(chat.clone()), Some(chat.clone())));
    assert_eq!(
        fixture.tool.created(),
        [
            NewInSource::Bot(AgentSourceNewBot {
                name: "小幫手".to_owned(),
                project_id: Some("p".to_owned()),
                agent: "claude".to_owned(),
                model: None,
                effort: Some("high".to_owned()),
                permission_mode: Some("normal".to_owned()),
            }),
            NewInSource::BotGroup(AgentSourceNewBotGroup {
                name: "審查".to_owned(),
                bot_ids: vec!["b".to_owned(), "c".to_owned()],
            }),
        ]
    );
}

async fn why_nothing_was_created_reaches_the_caller(way: Way) {
    use AgentSourceCreateReason as Reason;
    let fixture = Fixture::start(way).await;
    let connection = &fixture.connection;
    for (reason, expected) in [
        (Reason::NameTaken, Error::NameTaken),
        (Reason::WorkspaceNameTaken, Error::NameTaken),
        (Reason::InvalidName, Error::InvalidName),
        (Reason::TurnedOff, Error::FeatureTurnedOff),
        (Reason::AgentNotInstalled, Error::AgentNotInstalled),
        (Reason::ChatUnavailable, Error::ChatOpeningUnavailable),
        (Reason::OptionUnavailable, Error::OptionNotOffered),
        (Reason::ProjectNotFound, Error::ProjectGone),
        (Reason::WorkspaceNotFound, Error::WorkspaceGone),
        (Reason::BotNotFound, Error::BotGone),
        (Reason::SetupChoiceRequired, Error::SetupChoiceRequired),
        (Reason::Refused, Error::ActionRefused),
    ] {
        fixture.ends(CreateEnd::Refused(reason));
        let new = fixture.chat(in_workspace());
        assert_eq!(within(connection.create_source_chat(&new)).await, Err(expected), "{reason:?}");
        let bot = NewBot::new(&fixture.source, "a", &claude()).unwrap();
        assert_eq!(within(connection.create_bot(&bot)).await, Err(expected), "{reason:?}");
    }
    let asked = fixture.tool.created().len();

    fixture.ends(CreateEnd::Unproven { workspace: None });
    let new = fixture.chat(in_workspace());
    assert_eq!(within(connection.create_source_chat(&new)).await, Err(Error::OutcomeUnknown));
    assert_eq!(within(connection.create_source_chat(&new)).await, Err(Error::OutcomeUnknown));
    assert_eq!(fixture.tool.created().len(), asked + 1, "再送同一個不會再做一次");

    fixture.tool.unavailable(Unavailable::NotRunning);
    updated(&mut connection.watch_other_chats(), |listed| {
        listed.chats.first().is_some_and(|chat| chat.abilities.is_empty())
    })
    .await;
    assert_eq!(
        within(connection.create_source_chat(&fixture.chat(in_workspace()))).await,
        Err(Error::SourceUnavailable)
    );
    let unknown = SourceId::from("other".to_owned());
    assert_eq!(within(connection.source_projects(&unknown)).await, Err(Error::ActionUnsupported));
}

async fn a_read_only_device_and_an_old_host_are_not_asked(way: Way) {
    let fixture = Fixture::start(way).await;
    let source = &fixture.source;
    let bot = NewBot::new(source, "a", &claude()).unwrap();
    let group = NewBotGroup::new(source, "a", &[BotId::from("b".to_owned())]).unwrap();

    let reader = fixture.host.connect_read_only_including_other_sources(way).await;
    assert_eq!(within(reader.source_projects(source)).await.unwrap().len(), 1);
    assert_eq!(within(reader.create_source_chat(&fixture.chat(in_workspace()))).await, Err(Error::ReadOnly));
    let plain_chat = NewPlainChat::new(source, &claude(), ChatOpening::Chat).unwrap();
    assert!(within(reader.plain_chat_form(source)).await.is_ok());
    assert_eq!(within(reader.create_plain_chat(&plain_chat)).await, Err(Error::ReadOnly));
    assert_eq!(within(reader.create_bot(&bot)).await, Err(Error::ReadOnly));
    assert_eq!(within(reader.create_bot_group(&group)).await, Err(Error::ReadOnly));
    assert_eq!(within(reader.add_project(source, &fixture.disk.path("app"))).await, Err(Error::ReadOnly));

    let plain = fixture.host.connect(way).await;
    assert_eq!(within(plain.source_projects(source)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.source_bots(source)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.source_agents(source, AgentFor::Bot)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.create_source_chat(&fixture.chat(in_workspace()))).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.plain_chat_form(source)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.create_plain_chat(&plain_chat)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.create_bot(&bot)).await, Err(Error::HostTooOld));
    assert_eq!(within(plain.add_project(source, &fixture.disk.path("app"))).await, Err(Error::HostTooOld));
    assert!(fixture.tool.created().is_empty() && fixture.tool.added().is_empty());
}

crate::each_way! {
    what_can_be_chosen_is_what_the_host_says
    a_folder_on_the_host_becomes_a_project
    a_new_chat_can_be_opened_and_is_not_made_twice
    a_plain_chat_needs_no_project_and_is_not_made_twice
    a_plain_chat_that_was_not_made_is_told_apart_from_one_that_may_be
    a_workspace_whose_agent_did_not_start_is_told_apart
    a_bot_and_a_group_open_a_chat
    why_nothing_was_created_reaches_the_caller
    a_read_only_device_and_an_old_host_are_not_asked
}
