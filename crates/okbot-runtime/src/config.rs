//! Runtime settings. `okbot` builds these from `okbot.toml`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use okbot_core::{ChannelId, McpServer, Person, ReplyMode, Secret, ToolPolicy, UserId};

/// When the bot answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyOn {
    /// In one-to-one conversations.
    pub direct: bool,
    /// When mentioned (or replied to) in group conversations.
    pub mention: bool,
    /// Every group message, mentioned or not.
    pub all: bool,
}

impl Default for ReplyOn {
    fn default() -> Self {
        Self {
            direct: true,
            mention: true,
            all: false,
        }
    }
}

/// Per-user rate limit: at most `messages` per `window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    /// Messages allowed per window.
    pub messages: u32,
    /// Window length.
    pub window: Duration,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            messages: 20,
            window: Duration::from_secs(60),
        }
    }
}

/// Who may talk to the bot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessPolicy {
    /// When to answer (channels without an entry in `reply_on_by_channel`).
    pub reply_on: ReplyOn,
    /// When to answer, per channel.
    pub reply_on_by_channel: HashMap<ChannelId, ReplyOn>,
    /// If set, only these users (per channel) are answered.
    pub allow_users: Option<HashSet<(ChannelId, UserId)>>,
    /// If set, only these rooms (per channel) are answered.
    pub allow_rooms: Option<HashSet<(ChannelId, String)>>,
    /// Never answered.
    pub blocked_users: HashSet<(ChannelId, UserId)>,
    /// Administrators (may use admin commands).
    pub admins: HashSet<(ChannelId, UserId)>,
    /// Messages from other bots are answered too (off by default to avoid bot loops).
    pub answer_bots: bool,
    /// Per-user rate limit.
    pub rate_limit: RateLimit,
    /// Longer messages are refused.
    pub max_input_chars: usize,
}

/// The lists that decide who is answered and with which rights: `[bot] admins`, `allow_users`,
/// `blocked_users`, `[people]` and `[roles]`. A running bot replaces them without a restart
/// ([`RuntimeHandle::reload_access`](crate::RuntimeHandle::reload_access)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessLists {
    /// Administrators.
    pub admins: HashSet<(ChannelId, UserId)>,
    /// If set, only these users (per channel) are answered.
    pub allow_users: Option<HashSet<(ChannelId, UserId)>>,
    /// Never answered.
    pub blocked_users: HashSet<(ChannelId, UserId)>,
    /// Linked accounts: each account maps to its person.
    pub people: HashMap<(ChannelId, UserId), Person>,
    /// Roles from `[roles]`.
    pub roles: Roles,
}

impl AccessLists {
    /// The lists of `config` (as the runtime starts with them).
    pub fn of(config: &RuntimeConfig) -> Self {
        Self {
            admins: config.access.admins.clone(),
            allow_users: config.access.allow_users.clone(),
            blocked_users: config.access.blocked_users.clone(),
            people: config.people.clone(),
            roles: config.roles.clone(),
        }
    }

    /// The person `user` of `channel` belongs to.
    pub fn person(&self, channel: &ChannelId, user: &UserId) -> Option<&Person> {
        self.people.get(&(channel.clone(), user.clone()))
    }
}

/// Settings for one room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RoomRule {
    /// Tool policy override.
    pub tool_policy: Option<ToolPolicy>,
    /// The room may see `audience: private` knowledge.
    pub internal: bool,
    /// A group where answers may use the asker's personal profile and data.
    pub personal: bool,
    /// Reply mode override (ADR 0015).
    pub reply_mode: Option<ReplyMode>,
}

/// Fixed texts the bot sends without asking an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedReplies {
    /// For platform-withheld (restricted) messages.
    pub restricted: String,
    /// When every agent failed.
    pub error: String,
    /// When a user is over the rate limit.
    pub rate_limited: String,
    /// When a message is too long.
    pub too_long: String,
    /// After `/stop` cancelled a turn.
    pub stopped: String,
    /// Shown while an answer is written, on platforms that edit messages but have no typing
    /// indicator (Google Chat).
    pub thinking: String,
    /// To accounts that are not the owner's, on a personal bot.
    pub private: String,
    /// When a person used up their `[limits]` for the day.
    pub limit_reached: String,
}

impl Default for FixedReplies {
    fn default() -> Self {
        Self {
            restricted: "Sorry, I can't read this message.".into(),
            error: "Sorry, something went wrong while answering. Please try again in a moment."
                .into(),
            rate_limited: "You're sending messages quickly. Please wait a minute and try again."
                .into(),
            too_long: "That message is too long for me. Please shorten it.".into(),
            stopped: "Stopped.".into(),
            thinking: "_Thinking…_".into(),
            private: "This is a private assistant. If it is yours, run `okbot pair` where the bot \
                      runs, then send me `/pair <code>` in a direct message."
                .into(),
            limit_reached: "You have reached today's limit for this assistant. Please try again \
                            later."
                .into(),
        }
    }
}

/// Everything the runtime needs besides its ports.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// The bot's name, used in prompts and as the author of its messages.
    pub bot_name: String,
    /// Parent of the per-conversation agent working directories.
    pub work_dir: PathBuf,
    /// Upper bound for one agent turn.
    pub agent_timeout: Duration,
    /// Messages loaded from history per turn (before token trimming).
    pub history_messages: usize,
    /// Approximate token budget for history in the prompt.
    pub history_tokens: usize,
    /// How long inbound event ids are remembered for dedupe.
    pub dedupe_ttl: Duration,
    /// How often the typing indicator is repeated.
    pub typing_interval: Duration,
    /// Idle conversation workers stop after this long.
    pub worker_idle: Duration,
    /// How long shutdown waits for running turns.
    pub shutdown_grace: Duration,
    /// Access rules. The admin, allow and block lists are starting values (ADR 0018).
    pub access: AccessPolicy,
    /// Default tool policy.
    pub tool_policy: ToolPolicy,
    /// Per-room overrides, keyed by channel and room id.
    pub rooms: HashMap<(ChannelId, String), RoomRule>,
    /// Default reply mode (ADR 0015).
    pub reply_mode: ReplyMode,
    /// Reply mode per channel, over [`RuntimeConfig::reply_mode`].
    pub channel_reply_modes: HashMap<ChannelId, ReplyMode>,
    /// Fixed replies.
    pub replies: FixedReplies,
    /// IANA timezone for the time shown to the agent (`Asia/Ho_Chi_Minh`); UTC if unset.
    pub timezone: Option<String>,
    /// Continue the agent's native session between turns instead of resending the history.
    pub resume_sessions: bool,
    /// How often a "thinking…" message is updated with progress.
    pub progress_interval: Duration,
    /// Linked accounts (`[people]`): each account maps to its person. The starting value: a
    /// running bot reads the current lists from its gate (ADR 0018).
    pub people: HashMap<(ChannelId, UserId), Person>,
    /// A personal assistant: only the owner's paired accounts are answered, and they share one
    /// profile and memory (person [`OWNER`]).
    pub personal: bool,
    /// Reminders.
    pub schedule: ScheduleConfig,
    /// Extra MCP servers (`[[mcp]]`), offered next to the knowledge servers.
    pub mcp: Vec<ExtraMcp>,
    /// Chat commands that call `[[mcp]]` tools directly (`[[command]]`).
    pub commands: Vec<McpCommand>,
    /// Named destinations other programs post to (`[[notify]]`, `POST /notify/<name>`).
    pub notify: Vec<NotifyRoute>,
    /// Triggers, sources and actions (`[[automation]]`, ADR 0013).
    pub automations: Vec<Automation>,
    /// Roles from `[roles]`. The starting value (ADR 0018).
    pub roles: Roles,
    /// Per-person limits (`[limits]`).
    pub limits: Limits,
    /// The console account that is the terminal's own user, the owner of a personal bot. When
    /// unset, every console account is.
    pub console_owner: Option<UserId>,
    /// This bot's settings in its teams (`[teams.<id>]`, ADR 0014).
    pub teams: Vec<TeamPolicy>,
    /// Apps (`[apps]`, ADR 0019).
    pub apps: AppsConfig,
    /// Batches an `always` workspace may send to triage per day (`[workspaces]`, ADR 0022).
    pub max_triage_runs_per_day: u32,
    /// When `always` workspaces send their batches (tests shorten it).
    pub capture: CaptureTiming,
}

/// When an `always` workspace's buffered messages go to triage (design-workspaces §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureTiming {
    /// How often buffers are checked.
    pub tick: Duration,
    /// A thread quiet this long sends its batch.
    pub quiet: Duration,
    /// A strong signal ("done", a member with a date) waits only this long.
    pub signal_wait: Duration,
    /// The oldest message waits at most this long; a buffer without signals is then dropped.
    pub max_wait: Duration,
    /// One thread is read at most this often, unless a strong signal waits.
    pub min_interval: Duration,
}

impl Default for CaptureTiming {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(15),
            quiet: Duration::from_secs(120),
            signal_wait: Duration::from_secs(30),
            max_wait: Duration::from_secs(15 * 60),
            min_interval: Duration::from_secs(10 * 60),
        }
    }
}

/// `[apps]`: web pages behind chat summaries (ADR 0019).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppsConfig {
    /// Apps are served and offered (they also need an app directory and an address).
    pub enabled: bool,
    /// `[http] public_url`: where people's browsers reach the bot. Without it only the console
    /// opens apps, on the loopback listener.
    pub public_url: Option<String>,
    /// A session ends after this long unused.
    pub session_idle: Duration,
    /// A session ends this long after sign-in.
    pub session_max: Duration,
    /// Rules per app (`[apps.<name>]`).
    pub rules: HashMap<String, AppRule>,
    /// HTML artifacts may run their scripts in the viewer (`[artifacts] scripts`, ADR 0021).
    pub artifact_scripts: bool,
}

impl Default for AppsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            public_url: None,
            session_idle: Duration::from_secs(12 * 3600),
            session_max: Duration::from_secs(7 * 24 * 3600),
            rules: HashMap::new(),
            artifact_scripts: true,
        }
    }
}

/// `[apps.<name>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppRule {
    /// Off for this bot.
    pub disabled: bool,
    /// Roles that may open it; empty: everyone the bot answers.
    pub roles: Vec<String>,
    /// Rooms it may be opened from (direct chats always may); empty: anywhere.
    pub rooms: Vec<(ChannelId, String)>,
    /// Granted permissions, when fewer than the manifest asks for.
    pub permissions: Option<Vec<okbot_core::AppPermission>>,
}

/// What members of a team may do here, and who here may delegate to them (`[teams.<id>]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamPolicy {
    /// The team id.
    pub id: String,
    /// The caller's team role → roles here. `admins` is never given.
    pub roles: HashMap<String, Vec<String>>,
    /// Who here may make the agent delegate.
    pub delegate_roles: Vec<String>,
    /// The requester approves each delegation first.
    pub confirm: bool,
    /// How long `delegate` waits by default.
    pub wait: Duration,
    /// Tokens a chain started here may spend; `None`: no limit.
    pub chain_tokens: Option<u64>,
    /// Tasks from this team may act as their origin person (own accounts, private memory),
    /// when that person is in `[people]`. The person is named by the caller.
    pub act_as_person: bool,
}

/// A `[[notify]]` destination: the token callers present and where its messages go.
#[derive(Debug, Clone)]
pub struct NotifyRoute {
    /// The name in `/notify/<name>`.
    pub name: String,
    /// The bearer token callers send.
    pub token: Secret<String>,
    /// The targets, in order.
    pub to: Vec<okbot_core::NotifyTo>,
    /// The `[[command]]`s that buttons of its views may run (ADR 0017).
    pub commands: Vec<String>,
}

/// An `[[automation]]` (ADR 0013).
#[derive(Debug, Clone)]
pub struct Automation {
    /// Its name (`/automation/<name>`, logs, records).
    pub name: String,
    /// Whose credentials, roles and direct chat it uses.
    pub run_as: Option<RunAs>,
    /// When it runs.
    pub trigger: Trigger,
    /// The tool whose result is the input.
    pub source: Option<Source>,
    /// What it does with new items.
    pub action: AutomationAction,
    /// Runs that act, per local day.
    pub max_runs_per_day: u32,
    /// Items acted on per run.
    pub max_items: usize,
    /// Not running.
    pub paused: bool,
}

/// Whom an automation runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunAs {
    /// A linked person (`[people]`, or [`OWNER`] on a personal bot).
    Person(String),
    /// One account.
    Account(ChannelId, UserId),
}

/// When an automation runs.
#[derive(Debug, Clone)]
pub enum Trigger {
    /// Poll the source this often; act on new items.
    Every(Duration),
    /// At these times; act every time.
    Schedule(okbot_core::Repeat),
    /// When a program posts to `/automation/<name>` with this bearer token.
    Webhook(Secret<String>),
}

/// One `[[mcp]]` tool called without the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// The server.
    pub mcp: String,
    /// The tool.
    pub tool: String,
    /// Its arguments.
    pub with: serde_json::Map<String, serde_json::Value>,
    /// JSON pointer to the items array; `None`: the whole text is one item.
    pub items: Option<String>,
    /// JSON pointer to an item's id; `None`: its content.
    pub id: Option<String>,
}

/// What an automation does.
#[derive(Debug, Clone, PartialEq)]
pub enum AutomationAction {
    /// Send a template to these targets, without an agent.
    Text {
        /// Markdown with `{{item}}`, `{{item.field}}`, `{{count}}`, `{{name}}`.
        template: String,
        /// Where.
        to: Vec<okbot_core::NotifyTo>,
    },
    /// Start an agent turn as `run_as`.
    Prompt {
        /// What to ask.
        prompt: String,
        /// The chat (default: `run_as`'s direct chat).
        to: Option<okbot_core::NotifyTo>,
    },
}

/// Members of the roles in `[roles]` (ADR 0011). `admins` and `everyone` are built in and never
/// listed here; temporary grants live in the store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roles {
    /// The defined role names.
    pub names: BTreeSet<String>,
    /// Roles of single accounts.
    pub accounts: HashMap<(ChannelId, UserId), BTreeSet<String>>,
    /// Roles of linked people (`person:<id>`), by person id.
    pub people: HashMap<String, BTreeSet<String>>,
}

impl Roles {
    /// Adds `member` (`platform:instance/user-id` or `person:<id>`) to `role`.
    pub fn add(&mut self, role: &str, member: Member) {
        self.names.insert(role.to_string());
        let set = match member {
            Member::Account(channel, user) => self.accounts.entry((channel, user)).or_default(),
            Member::Person(id) => self.people.entry(id).or_default(),
        };
        set.insert(role.to_string());
    }
}

/// A member of a role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Member {
    /// One account.
    Account(ChannelId, UserId),
    /// Every account of a linked person.
    Person(String),
}

/// The built-in role of `[bot] admins` and the owner of a personal bot.
pub const ROLE_ADMINS: &str = "admins";
/// The built-in role everyone the bot answers has.
pub const ROLE_EVERYONE: &str = "everyone";

/// What one person may use over a rolling 24 hours; zero means no limit. Admins are exempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Agent turns.
    pub turns_per_day: u32,
    /// Input plus output tokens.
    pub tokens_per_day: u64,
}

/// Which agent calls wait for a person's approval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Confirm {
    /// None.
    #[default]
    Never,
    /// Tools not marked read-only that may be destructive (MCP tool annotations).
    Destructive,
    /// Every call.
    Always,
}

/// Who approves a call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfirmBy {
    /// The person whose message started the turn.
    #[default]
    Requester,
    /// A `[bot] admin` in that chat.
    Admins,
}

/// Tools that only some roles may call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restrict {
    /// Names or patterns with `*`.
    pub tools: Vec<String>,
    /// Roles that may call them.
    pub roles: Vec<String>,
}

/// Who may use an [`ExtraMcp`] server, where, which tools, and what needs approval (ADR 0011).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpRules {
    /// Roles that may use the server; empty: everyone.
    pub roles: Vec<String>,
    /// Rooms where it is offered; empty: everywhere.
    pub rooms: Vec<(ChannelId, String)>,
    /// Tools offered (names or patterns); empty: all.
    pub tools: Vec<String>,
    /// Tools never offered.
    pub deny_tools: Vec<String>,
    /// Tools only some roles may call.
    pub restrict: Vec<Restrict>,
    /// Calls that need approval.
    pub confirm: Confirm,
    /// Who approves.
    pub confirm_by: ConfirmBy,
}

/// An MCP server from the configuration and the bearer token it expects.
#[derive(Debug, Clone)]
pub struct ExtraMcp {
    /// Name, URL and the variable the agent reads the token from.
    pub server: McpServer,
    /// The token, passed to the agent process in that variable.
    pub token: Secret<String>,
    /// Offered only to `[bot] admins`.
    pub admins_only: bool,
    /// Give the server a signed run token (who asked, where) instead of the secret itself; the
    /// server verifies it with the secret and may show prompts through `POST /interact`.
    pub signed: bool,
    /// Who may use it and how.
    pub rules: McpRules,
    /// A local server started per agent session instead of `server.url`.
    pub stdio: Option<StdioServer>,
    /// Log in with OAuth instead of `token` (ADR 0012).
    pub oauth: Option<OAuthSettings>,
}

impl ExtraMcp {
    /// The server uses each person's own account (OAuth with person credentials).
    pub fn personal_credentials(&self) -> bool {
        self.oauth
            .as_ref()
            .is_some_and(|o| o.credentials == Credentials::Person)
    }
}

/// How an [`ExtraMcp`] server logs in with OAuth (ADR 0012).
#[derive(Debug, Clone, Default)]
pub struct OAuthSettings {
    /// Whose account it reads.
    pub credentials: Credentials,
    /// A client registered by hand; `None`: okbot registers itself.
    pub client_id: Option<String>,
    /// That client's secret.
    pub client_secret: Option<Secret<String>>,
    /// Scopes to ask for; empty: the server's.
    pub scopes: Vec<String>,
}

/// Whose credentials an OAuth server uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Credentials {
    /// Each person's own, only in their direct chats and `personal` rooms.
    #[default]
    Person,
    /// One account an administrator connected, for everyone the rules allow.
    Shared,
}

/// A local MCP server speaking stdio (ADR 0011).
#[derive(Debug, Clone)]
pub struct StdioServer {
    /// Program and arguments.
    pub command: Vec<String>,
    /// The variables it receives; nothing else from okbot's environment.
    pub env: Vec<(String, Secret<String>)>,
}

/// A chat command that calls one tool of an [`ExtraMcp`] server, without the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct McpCommand {
    /// The command without `/`.
    pub name: String,
    /// One line for `/help` and command menus.
    pub description: String,
    /// The description in other languages: (language code, text).
    pub descriptions: Vec<(String, String)>,
    /// The [`ExtraMcp`] server name.
    pub mcp: String,
    /// The tool.
    pub tool: String,
    /// Positional arguments.
    pub args: Vec<CommandArg>,
    /// Arguments always passed.
    pub with: serde_json::Map<String, serde_json::Value>,
    /// Only `[bot] admins` may run it.
    pub admins_only: bool,
    /// Roles that may run it; empty: whoever may call the tool.
    pub roles: Vec<String>,
}

/// A positional argument of an [`McpCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandArg {
    /// The tool argument it sets.
    pub name: String,
    /// Whether it may be left out, or takes the rest of the line.
    pub kind: ArgKind,
}

/// How a [`CommandArg`] is filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// One word, required.
    Required,
    /// One word, may be left out.
    Optional,
    /// The rest of the line, required.
    Rest,
}

impl CommandArg {
    /// Parses `name`, `name?` or `name...`.
    pub fn parse(spec: &str) -> Self {
        let (name, kind) = if let Some(n) = spec.strip_suffix("...") {
            (n, ArgKind::Rest)
        } else if let Some(n) = spec.strip_suffix('?') {
            (n, ArgKind::Optional)
        } else {
            (spec, ArgKind::Required)
        };
        Self {
            name: name.to_string(),
            kind,
        }
    }
}

impl McpCommand {
    /// The description in `locale`'s language (`ja`, `en-US`), or the default one.
    pub fn description_for(&self, locale: Option<&str>) -> &str {
        let lang = locale
            .and_then(|l| l.split(['-', '_']).next())
            .map(str::to_ascii_lowercase);
        lang.and_then(|l| self.descriptions.iter().find(|(code, _)| *code == l))
            .map_or(self.description.as_str(), |(_, text)| text.as_str())
    }

    /// `/name <a> [b] <c...>`.
    pub fn usage(&self) -> String {
        let mut out = format!("/{}", self.name);
        for a in &self.args {
            match a.kind {
                ArgKind::Required => {
                    let _ = write!(out, " <{}>", a.name);
                }
                ArgKind::Optional => {
                    let _ = write!(out, " [{}]", a.name);
                }
                ArgKind::Rest => {
                    let _ = write!(out, " <{}…>", a.name);
                }
            }
        }
        out
    }
}

/// When and where reminders are sent (design §5.6).
#[derive(Debug, Clone)]
pub struct ScheduleConfig {
    /// Send reminders.
    pub enabled: bool,
    /// The channel whose direct chat receives reminders that cannot go to their own chat.
    pub deliver_to: Option<ChannelId>,
    /// Firings found this late are still sent; older ones are marked missed.
    pub late_grace: Duration,
    /// Task files are re-read at least this often (hand edits, new tasks).
    pub rescan: Duration,
    /// Routine runs per local day, for the whole bot.
    pub max_agent_runs_per_day: u32,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            deliver_to: None,
            late_grace: Duration::from_secs(6 * 3600),
            rescan: Duration::from_secs(30),
            max_agent_runs_per_day: 24,
        }
    }
}

/// The person id of a personal bot's owner (`memory/people/owner/`).
pub const OWNER: &str = "owner";

impl RuntimeConfig {
    /// Links `accounts` as one person `id`.
    pub fn link_person(&mut self, id: &str, accounts: Vec<(ChannelId, UserId)>) {
        let person = Person {
            id: id.to_string(),
            accounts: accounts.clone(),
        };
        for account in accounts {
            self.people.insert(account, person.clone());
        }
    }

    /// The bot's time zone (`timezone`), UTC when unset or unknown.
    pub fn time_zone(&self) -> jiff::tz::TimeZone {
        self.timezone
            .as_deref()
            .and_then(|name| jiff::tz::TimeZone::get(name).ok())
            .unwrap_or(jiff::tz::TimeZone::UTC)
    }

    /// The person `user` of `channel` belongs to.
    pub fn person(&self, channel: &ChannelId, user: &UserId) -> Option<&Person> {
        self.people.get(&(channel.clone(), user.clone()))
    }

    /// Defaults with `work_dir` for agent working directories.
    pub fn new(bot_name: impl Into<String>, work_dir: impl Into<PathBuf>) -> Self {
        Self {
            bot_name: bot_name.into(),
            work_dir: work_dir.into(),
            agent_timeout: Duration::from_secs(180),
            history_messages: 40,
            history_tokens: 6000,
            dedupe_ttl: Duration::from_secs(24 * 3600),
            typing_interval: Duration::from_secs(8),
            worker_idle: Duration::from_secs(600),
            shutdown_grace: Duration::from_secs(30),
            access: AccessPolicy {
                max_input_chars: 8000,
                ..AccessPolicy::default()
            },
            tool_policy: ToolPolicy::default(),
            rooms: HashMap::new(),
            reply_mode: ReplyMode::default(),
            channel_reply_modes: HashMap::new(),
            replies: FixedReplies::default(),
            timezone: None,
            resume_sessions: true,
            progress_interval: Duration::from_millis(1500),
            people: HashMap::new(),
            personal: false,
            schedule: ScheduleConfig::default(),
            mcp: Vec::new(),
            commands: Vec::new(),
            notify: Vec::new(),
            automations: Vec::new(),
            roles: Roles::default(),
            limits: Limits::default(),
            console_owner: None,
            teams: Vec::new(),
            apps: AppsConfig::default(),
            max_triage_runs_per_day: 200,
            capture: CaptureTiming::default(),
        }
    }

    /// The reply mode of a room: its own, else its channel's, else the bot's.
    pub fn reply_mode(&self, channel: &ChannelId, room: &str) -> ReplyMode {
        self.room(channel, room)
            .reply_mode
            .or_else(|| self.channel_reply_modes.get(channel).copied())
            .unwrap_or(self.reply_mode)
    }

    /// Whether some room may be interactive (the gateway then serves the `ui` server).
    pub fn any_interactive(&self) -> bool {
        let interactive = ReplyMode::Interactive;
        self.reply_mode == interactive
            || self.channel_reply_modes.values().any(|m| *m == interactive)
            || self
                .rooms
                .values()
                .any(|r| r.reply_mode == Some(interactive))
    }

    /// The rule for a room (defaults when none is configured).
    pub fn room(&self, channel: &ChannelId, room: &str) -> RoomRule {
        self.rooms
            .get(&(channel.clone(), room.to_string()))
            .copied()
            .unwrap_or_default()
    }
}
