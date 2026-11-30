//! Domain model and ports (traits) of okbot; the SDK for third-party adapters.
//!
//! okbot follows a ports-and-adapters architecture (ADR 0001). This crate holds the types every
//! other crate speaks and the traits adapters implement. It performs no I/O.
//!
//! | Port | Implemented by | Used by |
//! |---|---|---|
//! | [`Channel`] | one crate per chat platform | the runtime |
//! | [`InboundSink`] | the runtime | channels, to deliver events |
//! | [`AgentBackend`] | agent CLIs, fallback chains | the runtime |
//! | [`ConversationStore`] | SQLite store | the runtime |
//! | [`KnowledgeProvider`] | okbase integration | the runtime |
//! | [`MemoryStore`] | okbase integration | the runtime (chat commands) |
//! | [`TaskStore`] | okbase integration | the runtime (chat commands, scheduler) |
//! | [`Renderer`] | Markdown dialect renderer | the runtime |
//! | [`Peers`] | the peer adapter (ADR 0014) | the runtime (delegation) |
//! | [`AppDirectory`] | the apps adapter (ADR 0019) | the runtime (app buttons, App API) |
//! | [`Clock`] | [`SystemClock`], test clocks | everything that reads time |
//!
//! # Writing a channel
//!
//! A platform adapter implements [`Channel`]: receive events and hand them to the [`InboundSink`],
//! send rendered replies. Everything else (policy, agents, knowledge) is the runtime's job.
//!
//! ```
//! use std::sync::Arc;
//! use okbot_core::{
//!     async_trait, CancellationToken, Channel, ChannelCaps, ChannelError, ChannelId, InboundSink,
//!     MessageId, RenderedMessage, ReplyTarget, SentRef,
//! };
//!
//! struct EchoChannel { id: ChannelId, caps: ChannelCaps }
//!
//! #[async_trait]
//! impl Channel for EchoChannel {
//!     fn id(&self) -> &ChannelId { &self.id }
//!     fn caps(&self) -> &ChannelCaps { &self.caps }
//!
//!     async fn run(&self, _sink: Arc<dyn InboundSink>, shutdown: CancellationToken)
//!         -> Result<(), ChannelError> {
//!         // Connect to the platform and call `sink.deliver(event)` for each message.
//!         shutdown.cancelled().await;
//!         Ok(())
//!     }
//!
//!     async fn send(&self, to: &ReplyTarget, message: &RenderedMessage)
//!         -> Result<SentRef, ChannelError> {
//!         println!("{}", message.text);
//!         Ok(SentRef { target: to.clone(), message_id: MessageId::new("1") })
//!     }
//! }
//!
//! let channel = EchoChannel { id: "echo:demo".parse().unwrap(), caps: ChannelCaps::basic() };
//! assert_eq!(channel.id().to_string(), "echo:demo");
//! ```
#![deny(missing_docs)]

mod agent;
mod app;
mod artifact;
mod caps;
mod channel;
mod chart;
mod clock;
mod id;
mod knowledge;
mod memory;
mod message;
mod notify;
mod peer;
mod prompt;
mod render;
mod secret;
mod store;
mod task;
mod webhook;
mod workspace;

pub use agent::{
    AgentBackend, AgentError, AgentProgress, AgentReply, AgentTurn, McpServer, ProgressFn, Resume,
    TokenUsage,
};
pub use app::{
    AppDirectory, AppInfo, AppLink, AppPermission, AppSource, AppView, DataArea, MAX_APP_NAME,
    PrivateReply, localized, valid_app_name,
};
pub use artifact::{
    Artifact, ArtifactError, ArtifactKind, ArtifactLimits, ArtifactStore, ArtifactVersion,
    NewArtifact,
};
pub use caps::{
    AgentCaps, ChannelCaps, LengthUnit, MarkdownDialect, ReplyMode, ToolPolicy, UiCaps,
};
pub use channel::{
    Channel, ChannelError, CommandInfo, CommandParam, InboundSink, SinkClosed, ThreadParent,
};
pub use chart::{
    Chart, ChartError, ChartKind, ChartRenderer, Image, MAX_BARS, MAX_CHART_LABEL, MAX_CHART_VALUE,
    MAX_COLUMNS, MAX_LINE_POINTS, MAX_SERIES, Series,
};
pub use clock::{Clock, SystemClock};
pub use id::{ChannelId, ConversationKey, IdError, MessageId, RunId, UserId, UserRef};
pub use knowledge::{
    Document, DocumentInfo, KnowledgeContext, KnowledgeError, KnowledgeProvider, Person, Requester,
    RunGrant, RunInfo,
};
pub use memory::{MemoryEntry, MemoryError, MemoryNote, MemoryScope, MemoryStore};
pub use message::{
    Attachment, InboundEvent, OutboundMessage, RenderedMessage, ReplyTarget, SentRef,
};
pub use notify::NotifyTo;
pub use peer::{
    Budget, Delegation, DelegationContext, Origin, PEER_CANCEL_PREFIX, PEER_PLATFORM, PeerCaller,
    PeerError, PeerInfo, PeerPrompt, PeerTarget, PeerTask, PeerTaskRecord, PeerTaskState, Peers,
};
pub use prompt::{
    ButtonStyle, Card, FieldStyle, Form, FormField, MAX_BUTTONS, MAX_CARDS, MAX_FIELDS,
    MAX_OPTIONS, MAX_PROMPT_CHARS, Prompt, PromptAnswer, PromptButton, Select, SelectOption, Tone,
};
pub use render::Renderer;
pub use secret::{Redactor, Secret};
pub use store::{
    AgentRunRecord, AppSessionEntry, AutomationRun, ConversationStore, Fire, FireState,
    MessageRole, NewMessage, PAIRING_MAX_FAILURES, RoleGrant, SealedEntry, StoreError,
    StoredMessage, ToolCallRecord, ToolDecision, Usage, person_key,
};
pub use task::{
    NewTask, Repeat, Task, TaskChange, TaskError, TaskKind, TaskStatus, TaskStore, format_time,
    parse_time, sort_tasks,
};
pub use webhook::{WebhookHandler, WebhookRequest, WebhookResponse};
pub use workspace::{
    ApplyPolicy, Decision, Member, NewWorkItem, Priority, Project, WorkChange, WorkEvent, WorkItem,
    WorkStatus, Workspace, WorkspaceError, WorkspaceMode, WorkspaceState, WorkspaceStore,
};

/// Re-exported so adapters use the same cancellation type as the runtime.
pub use tokio_util::sync::CancellationToken;

/// Re-exported so adapters implement the async traits with the same macro version.
pub use async_trait::async_trait;

/// A boxed error from an adapter, kept as the `source` of port errors.
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;
