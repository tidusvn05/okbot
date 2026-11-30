//! Group workspaces (ADR 0022): `/workspace`, `/workspaces` and `/board`, learning a workspace's
//! threads and members from the messages it receives, and the workspace note in the prompt.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use jiff::Timestamp;
use okbot_core::{
    ApplyPolicy, ConversationKey, InboundEvent, Member, Project, ReplyTarget, WorkItem, Workspace,
    WorkspaceMode, WorkspaceState,
};

use crate::Shared;

/// The built-in app that shows a workspace.
pub(crate) const APP: &str = "workspace";
/// Days a new workspace only suggests changes before it applies them by itself.
pub(crate) const TRIAL_DAYS: i64 = 7;
/// Projects and members a workspace learns at most.
const MAX_LEARNED: usize = 500;
/// Items `/board` names.
const BOARD_ITEMS: usize = 6;

const HELP: &str = "Workspaces track a group's work: tasks and subtasks with status, progress, \
assignees and due dates; the group's threads are its projects.\n\
In a direct chat with me (admins):\n\
• `/workspace enable <room address> [name=\"…\"]`: turn it on for a group (`/whoami` in the group \
shows its `room:` address)\n\
• `/workspace pause|resume|off <workspace>`\n\
• `/workspace set <workspace> apply=suggest|auto|log reminders=on|off morning=08:30|off \
name=\"…\" admin=+<account>|-<account>`\n\
• `/workspaces`: every workspace\n\
In the group: `/board` (or `/board mine`) shows the board with a button to open it.";

/// The account `event`'s author writes as.
fn account(event: &InboundEvent) -> String {
    format!("{}/{}", event.conversation.channel, event.author.id)
}

/// Splits arguments on spaces, keeping `"quoted words"` together.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' | '“' | '”' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// The workspace `conversation` is in, learning a Discord thread on the way: a thread is a room
/// of its own there, so its parent is asked once and the thread becomes a project.
pub(crate) async fn find(
    shared: &Shared,
    conversation: &ConversationKey,
) -> Option<(Workspace, bool)> {
    let store = shared.workspaces.as_ref()?;
    let all = store.workspaces().await.ok()?;
    if let Some(w) = all.iter().find(|w| w.place_of(conversation).is_some()) {
        return Some((w.clone(), false));
    }
    let channel = shared.channels.get(&conversation.channel)?;
    let parent = channel.thread_parent(conversation).await?;
    let mut w = all.into_iter().find(|w| {
        w.room.channel == conversation.channel
            && w.room.space == conversation.space
            && w.room.room == parent.room
    })?;
    if w.projects.len() >= MAX_LEARNED {
        return None;
    }
    w.projects.push(Project {
        key: conversation.room.clone(),
        name: if parent.name.is_empty() {
            format!("thread {}", conversation.room)
        } else {
            parent.name
        },
        own_room: true,
    });
    Some((w, true))
}

/// The workspace of a group message, after noting its thread and its author. `None` outside
/// workspaces and in direct chats.
pub(crate) async fn observe(shared: &Shared, event: &InboundEvent) -> Option<Workspace> {
    if event.is_direct || event.author.is_bot || shared.workspaces.is_none() {
        return None;
    }
    let (mut w, mut changed) = find(shared, &event.conversation).await?;
    // Platforms with threads inside a room: a new thread becomes a project.
    if event.conversation.room == w.room.room
        && let Some(thread) = &event.conversation.thread
        && !w.projects.iter().any(|p| &p.key == thread)
        && w.projects.len() < MAX_LEARNED
    {
        w.projects.push(Project {
            key: thread.clone(),
            name: format!("thread {}", thread.chars().take(8).collect::<String>()),
            own_room: false,
        });
        changed = true;
    }
    let account = account(event);
    let name = event.author.display_name.trim().to_string();
    let full = w.members.len() >= MAX_LEARNED;
    match w.members.iter_mut().find(|m| m.account == account) {
        Some(m) => {
            if !name.is_empty() && m.name != name {
                m.name = name;
                changed = true;
            }
        }
        None if !full => {
            w.members.push(Member {
                account,
                name: if name.is_empty() {
                    event.author.id.to_string()
                } else {
                    name
                },
            });
            changed = true;
        }
        None => {}
    }
    if changed && w.state == WorkspaceState::Active {
        w.updated = shared.clock.now();
        if let Some(store) = &shared.workspaces
            && let Err(error) = store.save_workspace(&w).await
        {
            tracing::warn!(%error, workspace = %w.id, "cannot note a workspace's thread or member");
        }
    }
    Some(w)
}

/// The workspace note for a turn in `event`'s conversation: none in direct chats and for
/// restricted (automation) turns.
pub(crate) async fn note(
    shared: &Shared,
    event: &InboundEvent,
    restricted: bool,
) -> Option<String> {
    if restricted || event.is_direct {
        return None;
    }
    let w = observe(shared, event).await?;
    prompt_note(&w, &event.conversation)
}

/// What the agent is told about the workspace it answers in.
pub(crate) fn prompt_note(w: &Workspace, conversation: &ConversationKey) -> Option<String> {
    if w.state != WorkspaceState::Active {
        return None;
    }
    let here = match w.place_of(conversation).flatten() {
        Some(p) => format!("the thread of project #{}", p.name),
        None => "the group itself (outside threads)".to_string(),
    };
    let members: Vec<&str> = w.members.iter().map(|m| m.name.as_str()).take(40).collect();
    let projects: Vec<String> = w
        .projects
        .iter()
        .map(|p| format!("#{}", p.name))
        .take(30)
        .collect();
    Some(format!(
        "This group is the workspace \"{}\" ({}): the bot tracks its work items. You are in {here}. \
         Members: {}. Projects: {}. Use the work_* tools for its tasks, subtasks, status, \
         progress, assignees and due dates; items made in a thread join its project. Name \
         assignees as members are named here.",
        w.name,
        w.id,
        if members.is_empty() {
            "none seen yet".to_string()
        } else {
            members.join(", ")
        },
        if projects.is_empty() {
            "none yet (each thread becomes one)".to_string()
        } else {
            projects.join(", ")
        },
    ))
}

/// Whether `event`'s author may change `w`: a bot admin, or one of its admins.
async fn may_manage(shared: &Shared, event: &InboundEvent, w: &Workspace) -> bool {
    shared.is_admin(event).await || w.admins.contains(&account(event))
}

/// A workspace by id or name.
fn pick<'a>(all: &'a [Workspace], wanted: &str) -> Result<&'a Workspace, String> {
    let wanted = wanted.trim();
    all.iter()
        .find(|w| w.id == wanted)
        .or_else(|| all.iter().find(|w| w.name.eq_ignore_ascii_case(wanted)))
        .ok_or_else(|| format!("No workspace `{wanted}`; `/workspaces` lists them."))
}

fn trial_note(w: &Workspace, now: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    match w.trial_until {
        Some(until) if now < until && w.apply == ApplyPolicy::Auto => format!(
            "suggest until {}, then auto",
            until.to_zoned(tz.clone()).strftime("%d/%m")
        ),
        _ => w.apply.to_string(),
    }
}

fn summary_line(w: &Workspace, open: usize, now: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    format!(
        "**{}** (`{}`) · {} · {} mode · {} · {open} open · `room:{}`",
        w.name,
        w.id,
        w.state,
        w.mode,
        trial_note(w, now, tz),
        w.room
    )
}

/// `/workspace …`.
pub(crate) async fn command(shared: &Shared, rest: &str, event: &InboundEvent) -> String {
    let Some(store) = shared.workspaces.clone() else {
        return "Workspaces are not available on this bot.".into();
    };
    let args = words(rest);
    let sub = args.first().map(|s| s.to_ascii_lowercase());
    // Digest buttons, pressed in the group.
    if let (Some(action @ ("accept" | "ignore" | "undo")), Some(id)) = (sub.as_deref(), args.get(1))
    {
        if event.is_direct {
            return "Press it in the group.".into();
        }
        return crate::capture::act(shared, event, action, id).await;
    }
    if !event.is_direct {
        return match find(shared, &event.conversation).await {
            Some((w, _)) => {
                let open = store
                    .items(&w)
                    .await
                    .map_or(0, |i| i.iter().filter(|i| i.status.is_open()).count());
                format!(
                    "This group is the workspace **{}**: {}, {} mode, {open} open items. `/board` \
                     shows them. Admins change it in a direct chat with me.",
                    w.name, w.state, w.mode
                )
            }
            None if sub.is_some() => "Workspaces are turned on and changed in a direct chat \
                                      with me, by an admin: send `/workspace enable <room \
                                      address>` there (`/whoami` here shows the address)."
                .into(),
            None => format!("This group is not a workspace.\n\n{HELP}"),
        };
    }
    let now = shared.clock.now();
    match sub.as_deref() {
        None | Some("help") => HELP.into(),
        Some("enable" | "on") => enable(shared, &args[1..], event, now).await,
        Some(action @ ("pause" | "resume" | "off" | "disable" | "mode" | "set")) => {
            let Some(wanted) = args.get(1) else {
                return format!("Which workspace? `/workspace {action} <name or id>`.");
            };
            let all = store.workspaces().await.unwrap_or_default();
            let mut w = match pick(&all, wanted) {
                Ok(w) => w.clone(),
                Err(e) => return e,
            };
            if !may_manage(shared, event, &w).await {
                return "Only an admin of the bot or of this workspace can change it.".into();
            }
            let result = match action {
                "pause" => Ok(set_state(&mut w, WorkspaceState::Paused)),
                "resume" => Ok(set_state(&mut w, WorkspaceState::Active)),
                "off" | "disable" => Ok(set_state(&mut w, WorkspaceState::Off)),
                "mode" => set_mode(shared, &mut w, args.get(2).map(String::as_str)),
                _ => settings(shared, event, &mut w, &args[2..]).await,
            };
            let text = match result {
                Ok(text) => text,
                Err(e) => return e,
            };
            w.updated = now;
            if action == "mode" && w.mode == WorkspaceMode::Always {
                let target = ReplyTarget {
                    conversation: w.room.clone(),
                    in_reply_to: None,
                };
                if let Err(error) = crate::turn::send_to(shared, &target, ALWAYS_NOTICE).await {
                    return format!(
                        "I could not tell the group ({error}), so `always` mode stays off."
                    );
                }
            }
            if let Err(error) = store.save_workspace(&w).await {
                tracing::error!(%error, "saving a workspace failed");
                return shared.config.replies.error.clone();
            }
            text
        }
        Some(other) => format!("Unknown `/workspace {other}`.\n\n{HELP}"),
    }
}

fn set_state(w: &mut Workspace, state: WorkspaceState) -> String {
    if w.state == state {
        return format!("**{}** is already {state}.", w.name);
    }
    w.state = state;
    match state {
        WorkspaceState::Paused => format!(
            "**{}** is paused: I keep everything but read, change and send nothing there until \
             `/workspace resume {}`.",
            w.name, w.id
        ),
        WorkspaceState::Off => format!(
            "**{}** is off; its items stay readable in the app. `/workspace resume {}` turns it \
             on again.",
            w.name, w.id
        ),
        _ => format!("**{}** is active again.", w.name),
    }
}

/// A mode by name.
fn mode(value: Option<&str>) -> Result<WorkspaceMode, String> {
    value.ok_or("Which mode? `mention` or `always`.")?.parse()
}

/// Why `always` cannot work in `room`, if it cannot.
fn always_refused(shared: &Shared, room: &ConversationKey) -> Option<String> {
    (!crate::capture::can_read_all(shared, room)).then(|| {
        format!(
            "`always` needs a platform that gives me every group message; {} does not here \
             (Discord: set `message_content = true` and turn on the Message Content intent; \
             Zalo and Google Chat only deliver mentions). `mention` mode works.",
            room.channel.platform()
        )
    })
}

fn set_mode(shared: &Shared, w: &mut Workspace, value: Option<&str>) -> Result<String, String> {
    let mode = mode(value)?;
    if mode == WorkspaceMode::Always
        && let Some(why) = always_refused(shared, &w.room)
    {
        return Err(why);
    }
    w.mode = mode;
    Ok(if mode == WorkspaceMode::Always {
        format!(
            "**{}** is in always mode: I read every message there and post what I would change \
             ({}). I told the group.",
            w.name,
            w.apply_at(Timestamp::now())
        )
    } else {
        format!("**{}** is in {mode} mode.", w.name)
    })
}

async fn settings(
    shared: &Shared,
    event: &InboundEvent,
    w: &mut Workspace,
    args: &[String],
) -> Result<String, String> {
    if args.is_empty() {
        return Err(
            "Nothing to set: `apply=suggest|auto|log`, `reminders=on|off`, \
                    `morning=08:30|off`, `name=\"…\"`, `admin=+<account>` or `admin=-<account>`."
                .into(),
        );
    }
    let mut done = Vec::new();
    for arg in args {
        let (key, value) = arg
            .split_once('=')
            .ok_or_else(|| format!("`{arg}`: write key=value"))?;
        match key.to_ascii_lowercase().as_str() {
            "apply" => {
                w.apply = value.parse()?;
                // An admin's choice ends the trial.
                w.trial_until = None;
                done.push(format!("apply {}", w.apply));
            }
            "reminders" => {
                w.reminders = on_off(value)?;
                done.push(format!("reminders {value}"));
            }
            "morning" => {
                w.morning = if value.eq_ignore_ascii_case("off") {
                    None
                } else {
                    // `8:30` reads as `08:30`.
                    let padded = if value.find(':') == Some(1) {
                        format!("0{value}")
                    } else {
                        value.to_string()
                    };
                    let t: jiff::civil::Time = padded
                        .parse()
                        .map_err(|_| format!("`{value}`: write a time like 08:30, or off"))?;
                    Some(t.strftime("%H:%M").to_string())
                };
                done.push(format!("morning {value}"));
            }
            "name" => {
                let name = value.trim();
                if name.is_empty() || name.chars().count() > 80 {
                    return Err("A name has 1 to 80 characters.".into());
                }
                w.name = name.to_string();
                done.push(format!("name {name}"));
            }
            "admin" | "admins" => {
                if !shared.is_admin(event).await {
                    return Err("Only an admin of the bot chooses a workspace's admins.".into());
                }
                let (add, who) = match value.split_at_checked(1) {
                    Some(("+", who)) => (true, who),
                    Some(("-", who)) => (false, who),
                    _ => (true, value),
                };
                let who = who.trim().trim_start_matches("user:").to_string();
                if who
                    .split_once('/')
                    .is_none_or(|(c, u)| c.is_empty() || u.is_empty())
                {
                    return Err(format!(
                        "`{who}`: write the account as `<platform>:<instance>/<user id>` \
                         (`/whoami` shows it)"
                    ));
                }
                w.admins.retain(|a| a != &who);
                if add {
                    w.admins.push(who.clone());
                }
                done.push(format!(
                    "{} admin {who}",
                    if add { "added" } else { "removed" }
                ));
            }
            other => return Err(format!("Unknown setting `{other}`.")),
        }
    }
    Ok(format!("**{}**: {}.", w.name, done.join(", ")))
}

fn on_off(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "yes" | "true" => Ok(true),
        "off" | "no" | "false" => Ok(false),
        _ => Err(format!("`{value}`: on or off")),
    }
}

/// Said in the group whenever it switches to `always` mode: people must know a bot reads
/// everything.
const ALWAYS_NOTICE: &str = "👀 **Always mode is on** for this workspace: I read every message \
here to keep its tasks and status up to date, and post what I would change. An admin can pause it \
(`/workspace pause` in a direct chat with me).";

const NOTICE: &str = "📋 This group is now a **workspace**: I keep its work items (tasks, \
subtasks, status, progress, assignees, due dates); each thread is a project. Mention me to add or \
change one (\"@me Minh sends the quote by Friday\"), and send `/board` to see them all.";

#[allow(
    clippy::too_many_lines,
    reason = "checks in order, then the notice, then the record"
)]
async fn enable(shared: &Shared, args: &[String], event: &InboundEvent, now: Timestamp) -> String {
    if !shared.is_admin(event).await {
        return "Only an admin of the bot can turn a workspace on.".into();
    }
    let Some(store) = shared.workspaces.clone() else {
        return "Workspaces are not available on this bot.".into();
    };
    let Some(address) = args.first() else {
        return "Which group? `/workspace enable <room address>`; `/whoami` in the group shows \
                its `room:` address."
            .into();
    };
    let mut room: ConversationKey = match address.trim().trim_start_matches("room:").parse() {
        Ok(room) => room,
        Err(_) => {
            return format!(
                "`{address}` is not a room address; send `/whoami` in the group and copy its \
                 `room:` address."
            );
        }
    };
    room.thread = None;
    if !shared.channels.contains_key(&room.channel) {
        return format!("I have no channel `{}`.", room.channel);
    }
    if room == event.conversation {
        return "That is this direct chat; give the address of a group.".into();
    }
    let mut name = None;
    let mut mode = WorkspaceMode::Mention;
    for arg in &args[1..] {
        match arg.split_once('=') {
            Some(("name", v)) => name = Some(v.trim().to_string()),
            Some(("mode", v)) => match self::mode(Some(v)) {
                Ok(m) => mode = m,
                Err(e) => return e,
            },
            _ => return format!("`{arg}`: write `name=\"…\"` or `mode=mention`."),
        }
    }
    let all = store.workspaces().await.unwrap_or_default();
    let existing = all.iter().find(|w| w.room == room).cloned();
    let fresh = existing.is_none();
    let mut w = existing.unwrap_or_else(|| {
        let default = format!(
            "group {}",
            room.room
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>()
        );
        new_record(
            room.clone(),
            name.as_deref().unwrap_or(&default),
            mode,
            &account(event),
            now,
        )
    });
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        w.name = name.chars().take(80).collect();
    }
    w.mode = mode;
    w.state = WorkspaceState::Active;
    w.updated = now;
    // The group must hear about it first: a workspace nobody was told about does not start.
    let target = ReplyTarget {
        conversation: room.clone(),
        in_reply_to: None,
    };
    if mode == WorkspaceMode::Always
        && let Some(why) = always_refused(shared, &room)
    {
        return why;
    }
    let notice = if mode == WorkspaceMode::Always {
        format!("{NOTICE}\n\n{ALWAYS_NOTICE}")
    } else {
        NOTICE.to_string()
    };
    if let Err(error) = crate::turn::send_to(shared, &target, &notice).await {
        return format!(
            "I could not post in that group ({error}). Is the bot a member, allowed to send \
             messages there?"
        );
    }
    if let Err(error) = store.save_workspace(&w).await {
        tracing::error!(%error, "saving a workspace failed");
        return shared.config.replies.error.clone();
    }
    let tz = shared.config.time_zone();
    format!(
        "Workspace **{}** (`{}`) is {}, {} mode; changes from the conversation: {}. I posted a \
         notice in the group. `/workspace set {} …` changes it; `/workspaces` lists them.",
        w.name,
        w.id,
        if fresh { "on" } else { "active again" },
        w.mode,
        trial_note(&w, now, &tz),
        w.id
    )
}

/// A new workspace: active, `suggest` for [`TRIAL_DAYS`], then `auto`.
pub(crate) fn new_record(
    room: ConversationKey,
    name: &str,
    mode: WorkspaceMode,
    by: &str,
    now: Timestamp,
) -> Workspace {
    const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    let bytes = rand::random::<[u8; 6]>();
    let tail: String = bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
        .collect();
    Workspace {
        id: format!("ws-{tail}"),
        name: name.trim().to_string(),
        room: ConversationKey {
            thread: None,
            ..room
        },
        state: WorkspaceState::Active,
        mode,
        apply: ApplyPolicy::Auto,
        trial_until: now
            .checked_add(jiff::SignedDuration::from_hours(24 * TRIAL_DAYS))
            .ok(),
        reminders: true,
        morning: Some("08:30".into()),
        admins: Vec::new(),
        projects: Vec::new(),
        members: Vec::new(),
        enabled_by: by.to_string(),
        created: now,
        updated: now,
        last_morning: None,
    }
}

/// `/workspaces`: every workspace, for admins in a direct chat.
pub(crate) async fn list(shared: &Shared, event: &InboundEvent) -> String {
    let Some(store) = shared.workspaces.clone() else {
        return "Workspaces are not available on this bot.".into();
    };
    if !event.is_direct {
        return "`/workspaces` lists every group, so it answers in a direct chat only.".into();
    }
    let admin = shared.is_admin(event).await;
    let me = account(event);
    let all: Vec<Workspace> = store
        .workspaces()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|w| admin || w.admins.contains(&me))
        .collect();
    if all.is_empty() {
        return if admin {
            format!("No workspaces yet.\n\n{HELP}")
        } else {
            "You manage no workspaces.".into()
        };
    }
    let now = shared.clock.now();
    let tz = shared.config.time_zone();
    let mut text = String::from("Workspaces:");
    for w in &all {
        let open = store
            .items(w)
            .await
            .map_or(0, |i| i.iter().filter(|i| i.status.is_open()).count());
        let _ = write!(text, "\n• {}", summary_line(w, open, now, &tz));
    }
    text
}

/// Open items in the order that matters: overdue, then by due date, then urgent first.
fn by_urgency(items: &mut [&WorkItem]) {
    items.sort_by(|a, b| {
        a.due
            .is_none()
            .cmp(&b.due.is_none())
            .then(a.due.cmp(&b.due))
            .then(b.priority.cmp_rank().cmp(&a.priority.cmp_rank()))
            .then(b.updated.cmp(&a.updated))
    });
}

trait Rank {
    fn cmp_rank(self) -> u8;
}

impl Rank for okbot_core::Priority {
    fn cmp_rank(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::High => 2,
            Self::Urgent => 3,
            _ => 1,
        }
    }
}

/// The `/board` summary of `items` (of the project `project`, or all).
pub(crate) fn board_text(
    w: &Workspace,
    items: &[WorkItem],
    project: Option<&Project>,
    mine: Option<&str>,
    today: jiff::civil::Date,
) -> String {
    let shown: Vec<&WorkItem> = items
        .iter()
        .filter(|i| i.status.is_open())
        .filter(|i| project.is_none_or(|p| i.project.as_deref() == Some(p.key.as_str())))
        .filter(|i| mine.is_none_or(|m| i.assignees.iter().any(|a| a.eq_ignore_ascii_case(m))))
        .collect();
    let count = |s: okbot_core::WorkStatus| shown.iter().filter(|i| i.status == s).count();
    let overdue = shown.iter().filter(|i| i.overdue(today)).count();
    let week = today
        .checked_add(jiff::Span::new().days(7))
        .unwrap_or(today);
    let soon = shown
        .iter()
        .filter(|i| i.due.is_some_and(|d| d >= today && d <= week))
        .count();
    let mut title = format!("📋 **{}**", w.name);
    if let Some(p) = project {
        let _ = write!(title, " · #{}", p.name);
    }
    if mine.is_some() {
        title.push_str(" · yours");
    }
    if shown.is_empty() {
        return format!("{title}\nNothing open. Mention me to add an item.");
    }
    let mut text = format!(
        "{title}\n{} open · {} doing · {} blocked · {} in review · {overdue} overdue · {soon} due \
         within a week",
        shown.len(),
        count(okbot_core::WorkStatus::Doing),
        count(okbot_core::WorkStatus::Blocked),
        count(okbot_core::WorkStatus::Review),
    );
    let mut urgent = shown;
    by_urgency(&mut urgent);
    for item in urgent.iter().take(BOARD_ITEMS) {
        let mut line = format!("\n• {} · {}", item.title, item.status);
        if !item.assignees.is_empty() {
            let _ = write!(line, " · @{}", item.assignees.join(", @"));
        }
        if let Some(due) = item.due {
            let _ = write!(
                line,
                " · {}{}",
                if item.overdue(today) {
                    "⚠️ "
                } else {
                    "due "
                },
                due.strftime("%d/%m")
            );
        }
        let _ = write!(line, " `{}`", item.id);
        text.push_str(&line);
    }
    if urgent.len() > BOARD_ITEMS {
        let _ = write!(text, "\n-# {} more in the app.", urgent.len() - BOARD_ITEMS);
    }
    text
}

/// `/board [mine]`: the summary and an Open button.
pub(crate) async fn board(shared: &Shared, rest: &str, event: &InboundEvent) {
    let reply = |text: String| async move { crate::turn::reply(shared, event, &text).await };
    let Some(store) = shared.workspaces.clone() else {
        reply("Workspaces are not available on this bot.".into()).await;
        return;
    };
    if event.is_direct {
        reply("Send `/board` in a workspace group, or open the app from there.".into()).await;
        return;
    }
    let Some(w) = observe(shared, event).await else {
        reply(
            "This group is not a workspace; an admin turns it on with `/workspace enable` in a \
             direct chat with me."
                .into(),
        )
        .await;
        return;
    };
    let items = match store.items(&w).await {
        Ok(items) => items,
        Err(error) => {
            tracing::error!(%error, "reading a workspace failed");
            reply(shared.config.replies.error.clone()).await;
            return;
        }
    };
    let mine = rest.trim().eq_ignore_ascii_case("mine");
    let name = w
        .members
        .iter()
        .find(|m| m.account == account(event))
        .map_or_else(|| event.author.display_name.clone(), |m| m.name.clone());
    let project = w.place_of(&event.conversation).flatten().cloned();
    let today = shared
        .clock
        .now()
        .to_zoned(shared.config.time_zone())
        .date();
    let mut text = board_text(
        &w,
        &items,
        project.as_ref(),
        mine.then_some(name.as_str()),
        today,
    );
    if w.state != WorkspaceState::Active {
        let _ = write!(text, "\n-# This workspace is {}.", w.state);
    }
    reply(text).await;
    let mut params = BTreeMap::new();
    if let Some(p) = &project {
        params.insert("project".to_string(), p.key.clone());
    }
    if mine {
        params.insert("mine".to_string(), "1".to_string());
    }
    crate::apps::offer(shared, event, APP, None, params, true).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use okbot_core::{NewWorkItem, Priority, WorkStatus};

    fn item(id: &str, title: &str, status: WorkStatus, due: Option<&str>) -> WorkItem {
        let new = NewWorkItem::default();
        WorkItem {
            id: id.into(),
            title: title.into(),
            description: new.description,
            status,
            progress: None,
            priority: Priority::Normal,
            assignees: vec!["Minh".into()],
            due: due.map(|d| d.parse().unwrap()),
            starts: None,
            parent: None,
            project: None,
            labels: Vec::new(),
            spec: None,
            author: "An".into(),
            created: Timestamp::UNIX_EPOCH,
            updated: Timestamp::UNIX_EPOCH,
            history: Vec::new(),
        }
    }

    #[test]
    fn the_board_puts_overdue_items_first() {
        let w = new_record(
            "discord:main|g|c|-".parse().unwrap(),
            "ABC",
            WorkspaceMode::Mention,
            "",
            Timestamp::UNIX_EPOCH,
        );
        let items = vec![
            item("w-1", "Later", WorkStatus::Todo, Some("2026-12-20")),
            item("w-2", "Late", WorkStatus::Doing, Some("2026-11-28")),
            item("w-3", "Finished", WorkStatus::Done, None),
            item("w-4", "Whenever", WorkStatus::Blocked, None),
        ];
        let text = board_text(&w, &items, None, None, "2026-12-01".parse().unwrap());
        insta::assert_snapshot!(text, @r"
        📋 **ABC**
        3 open · 1 doing · 1 blocked · 0 in review · 1 overdue · 0 due within a week
        • Late · doing · @Minh · ⚠️ 28/11 `w-2`
        • Later · todo · @Minh · due 20/12 `w-1`
        • Whenever · blocked · @Minh `w-4`
        ");
        let none = board_text(&w, &items, None, Some("Lan"), "2026-12-01".parse().unwrap());
        assert!(none.contains("Nothing open"), "{none}");
    }

    #[test]
    fn arguments_keep_quoted_words() {
        assert_eq!(
            words(r#"enable room:x name="ABC team" mode=mention"#),
            vec!["enable", "room:x", "name=ABC team", "mode=mention"]
        );
    }

    #[test]
    fn a_new_workspace_suggests_first() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let w = new_record(
            "discord:main|g|c|t".parse().unwrap(),
            "x",
            WorkspaceMode::Mention,
            "",
            now,
        );
        assert_eq!(w.room.thread, None, "a workspace is the whole group");
        assert_eq!(w.apply_at(now), ApplyPolicy::Suggest);
        let later = now
            .checked_add(jiff::SignedDuration::from_hours(24 * 8))
            .unwrap();
        assert_eq!(w.apply_at(later), ApplyPolicy::Auto);
    }
}
