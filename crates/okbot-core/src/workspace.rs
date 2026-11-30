//! Group workspaces (ADR 0022): a group chat whose work the bot tracks. Its threads are projects;
//! its work items are tasks and subtasks with a status, progress, assignees and a due date.

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;

use crate::{BoxError, ConversationKey};

/// Defines a string-backed enum with `ALL`, `as_str`, `FromStr` and `Display`.
macro_rules! named {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value, in order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The name used in commands, tools and files.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl std::str::FromStr for $name {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let s = s.trim().to_ascii_lowercase();
                Self::ALL
                    .iter()
                    .copied()
                    .find(|v| v.as_str() == s)
                    .ok_or_else(|| {
                        let names: Vec<&str> = Self::ALL.iter().map(|v| v.as_str()).collect();
                        format!("`{s}` is not one of {}", names.join(", "))
                    })
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

named! {
    /// Whether the bot works in a workspace.
    WorkspaceState {
        /// Tracking: commands, tools, capture and reminders.
        Active = "active",
        /// Kept as it is: nothing is read, changed or sent until resumed.
        Paused = "paused",
        /// Turned off: read-only in the app; enabling it again restores it.
        Off = "off",
    }
}

named! {
    /// What the bot reads in a workspace.
    WorkspaceMode {
        /// Messages that mention the bot, replies to it and commands.
        Mention = "mention",
        /// Every message, analysed in batches by a small model (W2).
        Always = "always",
    }
}

named! {
    /// What happens to changes the bot proposes from the conversation in `always` mode.
    ApplyPolicy {
        /// Shown with buttons; nothing changes until someone accepts.
        Suggest = "suggest",
        /// Safe, confident changes are applied with an undo; the rest are suggested.
        Auto = "auto",
        /// Nothing is posted or applied; proposals wait in the app.
        Log = "log",
    }
}

named! {
    /// Where a work item is.
    WorkStatus {
        /// Not started.
        Todo = "todo",
        /// Someone is on it.
        Doing = "doing",
        /// Waiting for something.
        Blocked = "blocked",
        /// Done, waiting for a check.
        Review = "review",
        /// Finished.
        Done = "done",
        /// Not going to happen.
        Dropped = "dropped",
    }
}

impl WorkStatus {
    /// Still to finish: not done and not dropped.
    pub fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Dropped)
    }
}

named! {
    /// How urgent a work item is.
    Priority {
        /// When there is time.
        Low = "low",
        /// The default.
        Normal = "normal",
        /// Before the normal ones.
        High = "high",
        /// Now.
        Urgent = "urgent",
    }
}

/// A thread of the workspace's group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// The thread: its room id on platforms where threads are rooms (Discord), otherwise the
    /// thread id within the group's room.
    pub key: String,
    /// Its name, as the platform shows it.
    pub name: String,
    /// The thread is a room of its own (Discord), not a thread inside the group's room.
    pub own_room: bool,
}

/// Someone who works in the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// `platform:instance/user`.
    pub account: String,
    /// The name people use for them.
    pub name: String,
}

/// A group with tracking turned on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// Short id (`ws-7k2m9q`).
    pub id: String,
    /// What people call it.
    pub name: String,
    /// The group's conversation, without a thread.
    pub room: ConversationKey,
    /// Whether the bot works there.
    pub state: WorkspaceState,
    /// What the bot reads there.
    pub mode: WorkspaceMode,
    /// What happens to proposals from the conversation.
    pub apply: ApplyPolicy,
    /// Until when proposals are only suggested, whatever `apply` says (the first days of a
    /// workspace); `None` when an admin chose the policy.
    pub trial_until: Option<Timestamp>,
    /// Reminders to assignees.
    pub reminders: bool,
    /// The morning list (`08:30` in the bot's time zone); `None` for none.
    pub morning: Option<String>,
    /// Accounts that may change the workspace's settings, besides the bot's admins.
    pub admins: Vec<String>,
    /// Its threads.
    pub projects: Vec<Project>,
    /// The people seen working there.
    pub members: Vec<Member>,
    /// Who turned it on (`platform:instance/user`).
    pub enabled_by: String,
    /// When it was turned on first.
    pub created: Timestamp,
    /// When its record last changed.
    pub updated: Timestamp,
    /// The day the morning list was last sent (so a restart does not send it twice).
    pub last_morning: Option<Date>,
}

impl Workspace {
    /// Whether `conversation` is this group or one of its threads, and if so the project
    /// (`None` for the group itself, outside threads).
    pub fn place_of(&self, conversation: &ConversationKey) -> Option<Option<&Project>> {
        if conversation.channel != self.room.channel {
            return None;
        }
        if conversation.room == self.room.room {
            return Some(
                conversation
                    .thread
                    .as_ref()
                    .and_then(|t| self.projects.iter().find(|p| &p.key == t)),
            );
        }
        self.projects
            .iter()
            .find(|p| p.key == conversation.room && conversation.space == self.room.space)
            .map(Some)
    }

    /// The policy in force at `now`: `suggest` during the trial.
    pub fn apply_at(&self, now: Timestamp) -> ApplyPolicy {
        match self.trial_until {
            Some(until) if now < until && self.apply == ApplyPolicy::Auto => ApplyPolicy::Suggest,
            _ => self.apply,
        }
    }

    /// Where a project's messages go: its own room, or the group's room with the thread;
    /// the group itself for `None`.
    pub fn conversation_of(&self, project: Option<&str>) -> ConversationKey {
        match project.and_then(|key| self.projects.iter().find(|p| p.key == key)) {
            Some(p) if p.own_room => ConversationKey {
                room: p.key.clone(),
                thread: None,
                ..self.room.clone()
            },
            Some(p) => ConversationKey {
                thread: Some(p.key.clone()),
                ..self.room.clone()
            },
            None => self.room.clone(),
        }
    }

    /// The project a key or a name names (case-insensitive).
    pub fn project(&self, key_or_name: &str) -> Option<&Project> {
        let wanted = key_or_name.trim().trim_start_matches('#');
        self.projects
            .iter()
            .find(|p| p.key == wanted || p.name.eq_ignore_ascii_case(wanted))
    }
}

/// One line of a work item's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkEvent {
    /// When.
    pub at: Timestamp,
    /// Who (a member's name, or the account).
    pub by: String,
    /// What happened (`status doing → done`).
    pub text: String,
}

/// A task or subtask of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    /// Short id (`w-7k2m9q`).
    pub id: String,
    /// Short title.
    pub title: String,
    /// What it is about; Markdown.
    pub description: String,
    /// Where it is.
    pub status: WorkStatus,
    /// Percent done, when someone said.
    pub progress: Option<u8>,
    /// How urgent.
    pub priority: Priority,
    /// Members' names.
    pub assignees: Vec<String>,
    /// When it should be done.
    pub due: Option<Date>,
    /// When it starts: set for meetings, whose assignees attend.
    pub starts: Option<Timestamp>,
    /// The item it is a subtask of.
    pub parent: Option<String>,
    /// The project (thread) key; `None` for the group outside threads.
    pub project: Option<String>,
    /// Free labels.
    pub labels: Vec<String>,
    /// An artifact with its spec, or a meeting's agenda (`a-…`).
    pub spec: Option<String>,
    /// Who made it (a member's name).
    pub author: String,
    /// When it was made.
    pub created: Timestamp,
    /// When it last changed.
    pub updated: Timestamp,
    /// What happened to it, oldest first.
    pub history: Vec<WorkEvent>,
}

impl WorkItem {
    /// A meeting: it has a start time.
    pub fn is_meeting(&self) -> bool {
        self.starts.is_some()
    }

    /// Open and past its due date on `today`.
    pub fn overdue(&self, today: Date) -> bool {
        self.status.is_open() && self.due.is_some_and(|d| d < today)
    }
}

/// A work item to make.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewWorkItem {
    /// Short title.
    pub title: String,
    /// What it is about.
    pub description: String,
    /// Start status (`todo` when `None`).
    pub status: Option<WorkStatus>,
    /// How urgent (`normal` when `None`).
    pub priority: Option<Priority>,
    /// Members' names.
    pub assignees: Vec<String>,
    /// When it should be done.
    pub due: Option<Date>,
    /// When it starts (a meeting).
    pub starts: Option<Timestamp>,
    /// The item it is a subtask of.
    pub parent: Option<String>,
    /// The project (thread) key.
    pub project: Option<String>,
    /// Free labels.
    pub labels: Vec<String>,
}

/// Changes to a work item: `None` leaves a field alone; `Some(None)` clears it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(clippy::option_option)] // keep, clear or set
pub struct WorkChange {
    /// New title.
    pub title: Option<String>,
    /// New description.
    pub description: Option<String>,
    /// New status.
    pub status: Option<WorkStatus>,
    /// New progress.
    pub progress: Option<Option<u8>>,
    /// New priority.
    pub priority: Option<Priority>,
    /// New assignees (the whole list).
    pub assignees: Option<Vec<String>>,
    /// New due date.
    pub due: Option<Option<Date>>,
    /// New start time (a meeting).
    pub starts: Option<Option<Timestamp>>,
    /// New project.
    pub project: Option<Option<String>>,
    /// New labels (the whole list).
    pub labels: Option<Vec<String>>,
    /// New spec artifact.
    pub spec: Option<Option<String>>,
    /// A comment for the history, with or without other changes.
    pub comment: Option<String>,
}

impl WorkChange {
    /// Nothing to change.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Something the group agreed on (ADR 0022).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// When it was recorded.
    pub at: Timestamp,
    /// Who recorded or proposed it (a member's name).
    pub by: String,
    /// The project (thread) key, `None` for the group.
    pub project: Option<String>,
    /// What was decided, one line.
    pub text: String,
}

/// Why a workspace call failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WorkspaceError {
    /// No such workspace or item.
    #[error("{0}")]
    NotFound(String),
    /// The request is not acceptable.
    #[error("{0}")]
    Invalid(String),
    /// Storage failed.
    #[error("workspace storage: {0}")]
    Backend(#[source] BoxError),
}

/// Keeps workspaces and their work items. Callers decide who may reach a workspace; the store
/// keeps each workspace's data apart.
#[async_trait]
pub trait WorkspaceStore: Send + Sync {
    /// Every workspace, in any state.
    async fn workspaces(&self) -> Result<Vec<Workspace>, WorkspaceError>;

    /// The workspace `conversation` belongs to (the group or one of its known threads).
    async fn workspace_of(
        &self,
        conversation: &ConversationKey,
    ) -> Result<Option<Workspace>, WorkspaceError> {
        Ok(self
            .workspaces()
            .await?
            .into_iter()
            .find(|w| w.place_of(conversation).is_some()))
    }

    /// Creates or replaces a workspace's record.
    async fn save_workspace(&self, workspace: &Workspace) -> Result<(), WorkspaceError>;

    /// The workspace's items, every status, newest change first.
    async fn items(&self, workspace: &Workspace) -> Result<Vec<WorkItem>, WorkspaceError>;

    /// Makes an item; `by` is the member's name.
    async fn create_item(
        &self,
        workspace: &Workspace,
        by: &str,
        new: NewWorkItem,
    ) -> Result<WorkItem, WorkspaceError>;

    /// Changes an item.
    async fn update_item(
        &self,
        workspace: &Workspace,
        id: &str,
        by: &str,
        change: WorkChange,
    ) -> Result<WorkItem, WorkspaceError>;

    /// The workspace's decisions, oldest first.
    async fn decisions(&self, workspace: &Workspace) -> Result<Vec<Decision>, WorkspaceError>;

    /// Records a decision.
    async fn add_decision(
        &self,
        workspace: &Workspace,
        decision: Decision,
    ) -> Result<(), WorkspaceError>;

    /// Deletes an item and its subtasks; returns the item.
    async fn delete_item(
        &self,
        workspace: &Workspace,
        id: &str,
        by: &str,
    ) -> Result<WorkItem, WorkspaceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> Workspace {
        Workspace {
            id: "ws-2345ab".into(),
            name: "abc".into(),
            room: ConversationKey {
                channel: "discord:main".parse().unwrap(),
                space: Some("g1".into()),
                room: "c1".into(),
                thread: None,
            },
            state: WorkspaceState::Active,
            mode: WorkspaceMode::Mention,
            apply: ApplyPolicy::Auto,
            trial_until: Some(Timestamp::from_second(1000).unwrap()),
            reminders: true,
            morning: None,
            admins: Vec::new(),
            projects: vec![Project {
                key: "t1".into(),
                name: "Website".into(),
                own_room: true,
            }],
            members: Vec::new(),
            enabled_by: String::new(),
            created: Timestamp::UNIX_EPOCH,
            updated: Timestamp::UNIX_EPOCH,
            last_morning: None,
        }
    }

    #[test]
    fn places_are_the_group_and_its_threads() {
        let w = ws();
        let mut key = w.room.clone();
        assert_eq!(w.place_of(&key), Some(None));
        key.room = "t1".into();
        assert_eq!(w.place_of(&key).unwrap().unwrap().name, "Website");
        key.room = "t2".into();
        assert_eq!(w.place_of(&key), None);
        let mut threaded = w.room.clone();
        threaded.thread = Some("t1".into());
        assert_eq!(w.place_of(&threaded).unwrap().unwrap().key, "t1");
        assert_eq!(w.project("#website").unwrap().key, "t1");
    }

    #[test]
    fn the_trial_suggests_until_it_ends() {
        let w = ws();
        assert_eq!(
            w.apply_at(Timestamp::from_second(10).unwrap()),
            ApplyPolicy::Suggest
        );
        assert_eq!(
            w.apply_at(Timestamp::from_second(2000).unwrap()),
            ApplyPolicy::Auto
        );
    }

    #[test]
    fn names_parse() {
        assert_eq!("Doing".parse::<WorkStatus>(), Ok(WorkStatus::Doing));
        assert!("later".parse::<WorkStatus>().unwrap_err().contains("todo"));
        assert!(!WorkStatus::Dropped.is_open());
    }
}
