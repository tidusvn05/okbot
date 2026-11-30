//! Group workspaces end to end (ADR 0022): an admin turns one on from a direct chat, the group
//! hears about it, `/board` shows its items, the agent is told where it is, and the workspace
//! app reads and changes items only of the group it was opened from.
#![allow(clippy::unwrap_used)] // test code: a panic is the failure report

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use okbot_core::{
    AppDirectory, AppInfo, AppPermission, AppSource, AppView, ApplyPolicy, CancellationToken,
    ChannelCaps, NewWorkItem, PromptAnswer, SystemClock, UiCaps, UserRef, WorkspaceState,
    WorkspaceStore as _,
};
use okbot_runtime::{HttpOptions, Runtime, RuntimeConfig};
use okbot_testkit::{
    FakeAgent, FakeChannel, MemoryStore, MemoryWorkspaces, PlainRenderer, inbound,
};
use serde_json::{Value, json};

struct Apps;

impl AppDirectory for Apps {
    fn apps(&self) -> Vec<AppInfo> {
        vec![AppInfo {
            name: "workspace".into(),
            title: BTreeMap::from([("en".into(), "Workspace".into())]),
            version: "1".into(),
            permissions: vec![
                AppPermission::Me,
                AppPermission::WorkspaceRead,
                AppPermission::WorkspaceWrite,
            ],
            views: vec![AppView {
                path: "/".into(),
                title: BTreeMap::new(),
                params: vec!["project".into(), "mine".into()],
                use_when: BTreeMap::new(),
            }],
            source: AppSource::Builtin,
            use_when: BTreeMap::new(),
        }]
    }
}

const PUBLIC: &str = "https://bot.example.com";
const GROUP: &str = "fake:test|-|group|-";

struct Bot {
    channel: Arc<FakeChannel>,
    agent: Arc<FakeAgent>,
    workspaces: Arc<MemoryWorkspaces>,
    handle: okbot_runtime::RuntimeHandle,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    api: String,
    http: reqwest::Client,
}

struct Session {
    cookie: String,
    csrf: String,
    context: String,
}

impl Bot {
    fn start() -> Self {
        Self::with_triage(None)
    }

    fn with_triage(triage: Option<Arc<FakeAgent>>) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut config =
            RuntimeConfig::new("okbot", std::env::temp_dir().join("okbot-workspace-tests"));
        config.apps.public_url = Some(PUBLIC.into());
        config
            .access
            .admins
            .insert(("fake:test".parse().unwrap(), "boss".into()));
        config.capture = okbot_runtime::CaptureTiming {
            tick: Duration::from_millis(50),
            quiet: Duration::from_millis(150),
            signal_wait: Duration::from_millis(50),
            max_wait: Duration::from_secs(5),
            min_interval: Duration::from_millis(10),
        };
        let channel = Arc::new(FakeChannel::new(
            "fake:test",
            ChannelCaps {
                ui: UiCaps {
                    buttons: true,
                    private_reply: true,
                    ..UiCaps::default()
                },
                ..ChannelCaps::basic()
            },
        ));
        let agent = Arc::new(FakeAgent::echo("fake"));
        let workspaces = Arc::new(MemoryWorkspaces::new(Arc::new(SystemClock)));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let mut builder = Runtime::builder(config);
        if let Some(triage) = triage {
            builder = builder.triage_agent(triage);
        }
        let runtime = builder
            .store(Arc::new(MemoryStore::new(Arc::new(SystemClock))))
            .agent(agent.clone())
            .renderer(Arc::new(PlainRenderer))
            .workspaces(workspaces.clone())
            .channel(channel.clone())
            .apps(Arc::new(Apps), axum::Router::new())
            .http(HttpOptions::new(addr))
            .build()
            .unwrap();
        let handle = runtime.handle();
        let stop = CancellationToken::new();
        let task = tokio::spawn({
            let stop = stop.clone();
            async move { runtime.run(stop).await.unwrap() }
        });
        Self {
            channel,
            agent,
            workspaces,
            handle,
            stop,
            task,
            api: format!("http://{addr}/apps/api"),
            http: reqwest::Client::new(),
        }
    }

    async fn say(&self, room: &str, user: &str, text: &str, direct: bool) -> String {
        let before = self.channel.sent().len();
        let mut event = inbound("fake:test", room, user, text);
        event.is_direct = direct;
        event.mentions_bot = true;
        self.channel.inject(event).await;
        tokio::time::timeout(Duration::from_secs(10), self.handle.wait_idle())
            .await
            .unwrap();
        self.channel.sent()[before..]
            .iter()
            .map(|(_, t)| t.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A group message that does not mention the bot.
    async fn chatter(&self, room: &str, user: &str, text: &str) {
        let mut event = inbound("fake:test", room, user, text);
        event.is_direct = false;
        event.mentions_bot = false;
        self.channel.inject(event).await;
    }

    /// Presses the button labelled `label` on the newest view that has one.
    async fn press(&self, room: &str, user: &str, label: &str, about: &str) {
        let prompt = self
            .channel
            .prompts()
            .into_iter()
            .rev()
            .find(|p| p.text.contains(about) && p.buttons.iter().any(|b| b.label == label))
            .unwrap_or_else(|| panic!("no `{label}` button"));
        let button = prompt.buttons.iter().find(|b| b.label == label).unwrap();
        let conversation = okbot_testkit::conversation("fake:test", room);
        self.channel
            .answer(PromptAnswer {
                prompt: prompt.id.clone(),
                button: button.id.clone(),
                values: BTreeMap::new(),
                user: UserRef {
                    id: okbot_core::UserId::new(user),
                    display_name: user.into(),
                    is_bot: false,
                },
                conversation: conversation.clone(),
                sent: okbot_core::SentRef {
                    target: okbot_core::ReplyTarget {
                        conversation,
                        in_reply_to: None,
                    },
                    message_id: okbot_core::MessageId::new("p-1"),
                },
            })
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        tokio::time::timeout(Duration::from_secs(10), self.handle.wait_idle())
            .await
            .unwrap();
    }

    async fn open(&self, room: &str, user: &str) -> Session {
        let prompt = self
            .channel
            .prompts()
            .into_iter()
            .rev()
            .find(|p| p.buttons.iter().any(|b| b.launch))
            .expect("an Open button");
        let conversation = okbot_testkit::conversation("fake:test", room);
        let reply = self
            .channel
            .launch(PromptAnswer {
                prompt: prompt.id.clone(),
                button: prompt.buttons[0].id.clone(),
                values: BTreeMap::new(),
                user: UserRef {
                    id: okbot_core::UserId::new(user),
                    display_name: user.into(),
                    is_bot: false,
                },
                conversation: conversation.clone(),
                sent: okbot_core::SentRef {
                    target: okbot_core::ReplyTarget {
                        conversation,
                        in_reply_to: None,
                    },
                    message_id: okbot_core::MessageId::new("p-1"),
                },
            })
            .await
            .expect("a reply for the presser");
        let url = reply.link.unwrap().url.unwrap();
        let ticket = url.split_once("#t=").unwrap().1;
        let health = self.api.replace("/apps/api", "/healthz");
        for _ in 0..200 {
            if self.http.get(&health).send().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let response = self
            .http
            .post(format!("{}/session", self.api))
            .header("origin", PUBLIC)
            .json(&json!({ "ticket": ticket }))
            .send()
            .await
            .unwrap();
        let cookie = response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .strip_prefix("okbot_app=")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body: Value = response.json().await.unwrap();
        Session {
            cookie,
            csrf: body["csrf"].as_str().unwrap().to_string(),
            context: body["context"].as_str().unwrap().to_string(),
        }
    }

    async fn call(&self, session: &Session, method: &str, params: Value) -> (u16, Value) {
        let response = self
            .http
            .post(format!("{}/v1/{method}", self.api))
            .header("origin", PUBLIC)
            .header("cookie", format!("okbot_app={}", session.cookie))
            .header("x-okbot-csrf", &session.csrf)
            .header("x-okbot-app", "workspace")
            .header("x-okbot-context", &session.context)
            .json(&params)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap();
        (status, body.get("result").cloned().unwrap_or(body))
    }

    async fn finish(self) {
        self.stop.cancel();
        self.task.await.unwrap();
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one story, step by step")]
async fn an_admin_turns_a_workspace_on_and_the_group_sees_its_board() {
    let bot = Bot::start();
    let enable = format!("/workspace enable room:{GROUP} name=\"ABC team\"");
    let refused = bot.say("dm-ana", "ana", &enable, true).await;
    assert!(refused.contains("Only an admin"), "{refused}");
    assert_eq!(bot.workspaces.all().len(), 0);

    let in_group = bot.say("group", "boss", &enable, false).await;
    assert!(in_group.contains("direct chat"), "{in_group}");
    assert!(
        bot.workspaces.all().is_empty(),
        "never from a group message"
    );

    let answer = bot.say("dm-boss", "boss", &enable, true).await;
    assert!(answer.contains("Workspace **ABC team**"), "{answer}");
    assert!(answer.contains("suggest until"), "{answer}");
    let notice = bot
        .channel
        .sent()
        .into_iter()
        .find(|(to, text)| to.conversation.to_string() == GROUP && text.contains("workspace**"))
        .expect("a notice in the group");
    assert!(notice.1.contains("now a **workspace**"), "{}", notice.1);
    let w = bot.workspaces.all().remove(0);
    assert_eq!(w.apply_at(jiff::Timestamp::now()), ApplyPolicy::Suggest);

    // People who write there become members; the agent hears it is a workspace.
    bot.say("group", "minh", "hello", false).await;
    let w = bot.workspaces.all().remove(0);
    assert!(
        w.members.iter().any(|m| m.name == "minh"),
        "{:?}",
        w.members
    );
    let turn = bot.agent.turns().pop().unwrap();
    assert!(
        turn.system.contains("workspace \"ABC team\""),
        "{}",
        turn.system
    );

    let empty = bot.say("group", "minh", "/board", false).await;
    assert!(
        empty.contains("📋 **ABC team**") && empty.contains("Nothing open"),
        "{empty}"
    );
    bot.workspaces
        .create_item(
            &w,
            "An",
            NewWorkItem {
                title: "Send the quote".into(),
                assignees: vec!["minh".into()],
                due: Some("2020-01-01".parse().unwrap()),
                ..NewWorkItem::default()
            },
        )
        .await
        .unwrap();
    let board = bot.say("group", "minh", "/board mine", false).await;
    assert!(
        board.contains("Send the quote · todo · @minh · ⚠️ 01/01"),
        "{board}"
    );
    assert!(board.contains("1 overdue"), "{board}");

    let set = bot
        .say(
            "dm-boss",
            "boss",
            "/workspace set \"ABC team\" apply=auto",
            true,
        )
        .await;
    assert!(set.contains("apply auto"), "{set}");
    assert_eq!(bot.workspaces.all()[0].trial_until, None, "the admin chose");
    let always = bot
        .say(
            "dm-boss",
            "boss",
            &format!("/workspace mode {} always", w.id),
            true,
        )
        .await;
    assert!(always.contains("always mode"), "{always}");
    assert!(
        bot.channel
            .sent_texts()
            .iter()
            .any(|t| t.contains("Always mode is on")),
        "the group is told"
    );
    let paused = bot
        .say(
            "dm-boss",
            "boss",
            &format!("/workspace pause {}", w.id),
            true,
        )
        .await;
    assert!(paused.contains("paused"), "{paused}");
    assert_eq!(bot.workspaces.all()[0].state, WorkspaceState::Paused);
    let list = bot.say("dm-boss", "boss", "/workspaces", true).await;
    assert!(
        list.contains("**ABC team**") && list.contains("paused"),
        "{list}"
    );
    bot.finish().await;
}

#[tokio::test]
async fn the_app_sees_only_the_group_it_was_opened_from() {
    let bot = Bot::start();
    bot.say(
        "dm-boss",
        "boss",
        &format!("/workspace enable room:{GROUP} name=ABC"),
        true,
    )
    .await;
    bot.say("group", "minh", "/board", false).await;
    let session = bot.open("group", "minh").await;
    let (status, w) = bot.call(&session, "workspace.get", json!({})).await;
    assert_eq!(status, 200, "{w}");
    assert_eq!(w["name"], "ABC");
    assert_eq!(w["me"], "minh");
    assert_eq!(w["admin"], false);
    let (status, item) = bot
        .call(
            &session,
            "work.create",
            json!({"title": "Spec the checkout", "assignees": ["minh"], "due": "2027-01-05"}),
        )
        .await;
    assert_eq!(status, 200, "{item}");
    assert_eq!(item["mine"], true);
    let id = item["id"].as_str().unwrap().to_string();
    let (status, changed) = bot
        .call(
            &session,
            "work.update",
            json!({"id": id, "status": "doing", "progress": 40, "due": null}),
        )
        .await;
    assert_eq!(status, 200, "{changed}");
    assert_eq!(changed["status"], "doing");
    assert_eq!(changed["due"], Value::Null);
    let (_, list) = bot.call(&session, "work.list", json!({})).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    // Opened from a group that is no workspace, the app has nothing to show.
    bot.say("other", "minh", "/board", false).await;
    assert!(
        bot.channel
            .sent_texts()
            .iter()
            .any(|t| t.contains("not a workspace")),
        "{:?}",
        bot.channel.sent_texts()
    );

    // Paused, the workspace is read-only.
    bot.say("dm-boss", "boss", "/workspace pause ABC", true)
        .await;
    let (status, refused) = bot
        .call(&session, "work.create", json!({"title": "More"}))
        .await;
    assert_eq!(status, 403, "{refused}");
    bot.finish().await;
}

#[tokio::test]
async fn always_mode_reads_the_group_and_applies_only_what_is_safe() {
    let triage = Arc::new(FakeAgent::replying(
        "triage",
        r#"[{"op":"update","item":"w-1","status":"done","evidence":["m1"],"confidence":0.95},
            {"op":"create","title":"Send the contract","assignees":["minh"],"evidence":["m2"],"confidence":0.9},
            {"op":"update","item":"w-1","assignees":["an"],"evidence":["m3"],"confidence":0.9}]"#,
    ));
    let bot = Bot::with_triage(Some(triage.clone()));
    let enable = format!("/workspace enable room:{GROUP} name=ABC mode=always");
    let answer = bot.say("dm-boss", "boss", &enable, true).await;
    assert!(answer.contains("always mode"), "{answer}");
    assert!(
        bot.channel
            .sent_texts()
            .iter()
            .any(|t| t.contains("Always mode is on")),
        "the group is told"
    );
    let w = bot.workspaces.all().remove(0);
    bot.workspaces
        .create_item(
            &w,
            "An",
            NewWorkItem {
                title: "Send the quote".into(),
                assignees: vec!["minh".into()],
                ..NewWorkItem::default()
            },
        )
        .await
        .unwrap();
    for (user, text) in [("minh", "hello")] {
        bot.say("group", user, text, false).await;
    }
    bot.say("dm-boss", "boss", "/workspace set ABC apply=auto", true)
        .await;

    // Chatter alone is never read.
    bot.chatter("group", "an", "ok").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(triage.calls(), 0, "chatter costs nothing");

    bot.chatter("group", "minh", "em gửi báo giá rồi, xong nhé")
        .await;
    bot.chatter("group", "an", "minh làm hợp đồng luôn nhé, thứ 6")
        .await;
    bot.chatter("group", "an", "an lo phần báo giá").await;
    for _ in 0..40 {
        if triage.calls() > 0
            && bot
                .channel
                .prompts()
                .iter()
                .any(|p| p.buttons.iter().any(|b| b.label == "Add"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(triage.calls(), 1, "one batch");
    let turn = triage.turns().remove(0);
    assert!(
        turn.mcp.is_empty() && turn.prompt.contains("m1 minh: em gửi báo giá"),
        "{}",
        turn.prompt
    );
    let items = bot.workspaces.items(&w).await.unwrap();
    assert_eq!(
        items[0].status,
        okbot_core::WorkStatus::Done,
        "the assignee's own news applied"
    );
    assert_eq!(
        items[0].assignees,
        vec!["minh"],
        "someone else's word is only suggested"
    );
    let digests: Vec<String> = bot.channel.prompts().into_iter().map(|p| p.text).collect();
    assert!(
        digests
            .iter()
            .any(|t| t.contains("“Send the quote” → done")),
        "{digests:?}"
    );

    bot.press("group", "minh", "Add", "Send the contract").await;
    let items = bot.workspaces.items(&w).await.unwrap();
    assert!(
        items.iter().any(|i| i.title == "Send the contract"),
        "{items:?}"
    );

    bot.press("group", "an", "Undo 1", "From the last messages")
        .await;
    let quote = bot
        .workspaces
        .items(&w)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.title == "Send the quote")
        .unwrap();
    assert_eq!(quote.status, okbot_core::WorkStatus::Todo, "undone");
    bot.finish().await;
}

#[tokio::test]
async fn a_meeting_gets_an_agenda_then_a_reminder_that_mentions_its_attendees() {
    let bot = Bot::start();
    bot.say(
        "dm-boss",
        "boss",
        &format!("/workspace enable room:{GROUP} name=ABC"),
        true,
    )
    .await;
    bot.say("group", "minh", "hello", false).await;
    let w = bot.workspaces.all().remove(0);
    let starts = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(30 * 60);
    bot.workspaces
        .create_item(
            &w,
            "An",
            NewWorkItem {
                title: "Review with ABC".into(),
                assignees: vec!["minh".into()],
                starts: Some(starts),
                ..NewWorkItem::default()
            },
        )
        .await
        .unwrap();
    let mut texts = String::new();
    for _ in 0..60 {
        texts = bot.channel.sent_texts().join("\n");
        if texts.contains("⏰ **Review with ABC**") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        texts.contains("🗓 Agenda for **Review with ABC**"),
        "{texts}"
    );
    assert!(texts.contains("⏰ **Review with ABC**"), "{texts}");
    assert!(
        texts.contains("<@minh>"),
        "attendees are mentioned: {texts}"
    );
    let meeting = bot.workspaces.items(&w).await.unwrap().remove(0);
    assert!(
        meeting
            .history
            .iter()
            .any(|e| e.text.contains("reminder sent")),
        "{:?}",
        meeting.history
    );
    // Sent once: later passes say nothing more.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let reminders = bot
        .channel
        .sent_texts()
        .iter()
        .filter(|t| t.contains("⏰ **Review with ABC**"))
        .count();
    assert_eq!(reminders, 1);
    bot.finish().await;
}
