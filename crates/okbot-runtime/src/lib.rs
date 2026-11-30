//! The okbot message pipeline: policy, conversation queues, context building and replies.
//!
//! ```text
//! channel ─► sink ─► dispatcher: dedupe → access policy → commands → store ─► conversation worker
//!                                                                              │
//!            channel ◄── render ◄── agent turn ◄── context (persona, knowledge, history)
//! ```
//!
//! The runtime depends only on ports from `okbot-core`; `okbot` provides the adapters.

mod app_api;
mod app_artifacts;
mod app_data;
mod app_workspace;
mod apps;
mod automation;
mod capture;
mod command;
pub mod config;
mod confirm;
mod connect;
mod context;
mod dispatch;
mod gateway;
mod http;
pub mod identity;
mod interact;
mod live;
mod mcp_client;
mod mcp_command;
mod metrics;
mod notify;
pub mod oauth;
mod permission;
mod policy;
mod roles;
mod schedule;
mod stdio;
mod team;
#[cfg(test)]
mod test_support;
mod turn;
mod ui;
mod workspace;
mod workspace_schedule;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use okbot_core::{
    AgentBackend, CancellationToken, Channel, ChannelId, Clock, ConversationStore, InboundEvent,
    InboundSink, KnowledgeProvider, MemoryStore, Renderer, SinkClosed, SystemClock, TaskStore,
    async_trait,
};
use tokio::sync::{Notify, mpsc};

pub use config::{
    AccessLists, AppRule, AppsConfig, ArgKind, Automation, AutomationAction, CaptureTiming,
    CommandArg, Confirm, ConfirmBy, Credentials, ExtraMcp, Limits, McpCommand, McpRules, Member,
    NotifyRoute, OAuthSettings, OWNER, ROLE_ADMINS, ROLE_EVERYONE, Restrict, Roles, RunAs,
    RuntimeConfig, ScheduleConfig, Source, StdioServer, TeamPolicy, Trigger,
};
pub use http::HttpOptions;
pub use roles::{MAX_GRANT, parse_duration};

/// Building the runtime failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// A required port was not provided.
    #[error("missing {0}")]
    Missing(&'static str),
    /// Two channels share an id.
    #[error("duplicate channel id {0}")]
    DuplicateChannel(ChannelId),
}

/// Running the runtime failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    /// The HTTP server could not start.
    #[error("HTTP server on {addr}: {source}")]
    Http {
        /// Address.
        addr: SocketAddr,
        /// Cause.
        #[source]
        source: std::io::Error,
    },
}

/// Counts events between delivery and the end of their processing.
#[derive(Debug, Default)]
pub(crate) struct InFlight {
    count: AtomicUsize,
    idle: Notify,
}

/// Decrements [`InFlight`] when dropped, so every path out of the pipeline is counted.
#[derive(Debug)]
pub(crate) struct InFlightGuard(Arc<InFlight>);

impl InFlight {
    fn enter(self: &Arc<Self>) -> InFlightGuard {
        self.count.fetch_add(1, Ordering::SeqCst);
        InFlightGuard(self.clone())
    }

    fn current(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// An event with its in-flight guard.
pub(crate) type Tracked = (InboundEvent, InFlightGuard);

/// Ports and settings shared by the dispatcher and the workers.
pub(crate) struct Shared {
    pub(crate) config: RuntimeConfig,
    pub(crate) store: Arc<dyn ConversationStore>,
    pub(crate) agent: Arc<dyn AgentBackend>,
    pub(crate) knowledge: Option<Arc<dyn KnowledgeProvider>>,
    pub(crate) memory: Option<Arc<dyn MemoryStore>>,
    pub(crate) tasks: Option<Arc<dyn TaskStore>>,
    /// Pages and files the agent made (ADR 0021).
    pub(crate) artifacts: Option<Arc<dyn okbot_core::ArtifactStore>>,
    /// Groups whose work the bot tracks (ADR 0022).
    pub(crate) workspaces: Option<Arc<dyn okbot_core::WorkspaceStore>>,
    /// The agent that reads `always` workspaces in batches; none: the main agent.
    pub(crate) triage: Option<Arc<dyn AgentBackend>>,
    /// Captured messages, suggestions and undos of workspaces, in memory.
    pub(crate) live: crate::capture::Live,
    pub(crate) renderer: Arc<dyn Renderer>,
    /// Draws the charts of interactive views as pictures (ADR 0016); none keeps them text.
    pub(crate) charts: Option<Arc<dyn okbot_core::ChartRenderer>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) channels: HashMap<ChannelId, Arc<dyn Channel>>,
    pub(crate) gate: policy::Gate,
    pub(crate) in_flight: Arc<InFlight>,
    pub(crate) metrics: metrics::Metrics,
    /// Prompts shown for `[[mcp]]` servers, waiting for answers.
    pub(crate) prompts: interact::Prompts,
    /// Signed run tokens issued (only those may call `/interact`).
    pub(crate) issued: identity::Issued,
    /// `http://<listen>/interact` once the HTTP server is up (for signed run tokens).
    pub(crate) interact_url: std::sync::OnceLock<String>,
    /// Notification ids already delivered (`POST /notify`), to drop retries.
    pub(crate) notified: notify::Recent,
    /// The loopback gateway to `[[mcp]]` servers.
    pub(crate) gateway: Arc<gateway::Gateway>,
    /// OAuth credentials of `[[mcp]] auth = "oauth"` servers.
    pub(crate) oauth: Option<Arc<oauth::Connector>>,
    /// Other bots of this bot's teams (ADR 0014).
    pub(crate) peers: Option<Arc<dyn okbot_core::Peers>>,
    /// The runtime's own sink, for results of delegated work that arrive later (weak: the sink
    /// holds this state).
    pub(crate) sink: std::sync::OnceLock<std::sync::Weak<EventSink>>,
    /// Installed apps (ADR 0019); none: no apps.
    pub(crate) apps: Option<apps::Apps>,
}

impl Shared {
    /// The owner's accounts on a personal bot. Errors fail closed (no owner).
    pub(crate) async fn owners(&self) -> Vec<(ChannelId, okbot_core::UserId)> {
        if !self.config.personal {
            return Vec::new();
        }
        self.store.owners().await.unwrap_or_else(|error| {
            tracing::error!(%error, "cannot read the owner accounts");
            Vec::new()
        })
    }

    /// The person behind the author of `event`: the owner on a personal bot, or the person the
    /// operator linked the account to.
    pub(crate) async fn person_of(&self, event: &InboundEvent) -> Option<okbot_core::Person> {
        if team::is_peer(event) {
            return team::person(self, event).await;
        }
        if self.config.personal {
            let mut owners = self.owners().await;
            let me = (event.conversation.channel.clone(), event.author.id.clone());
            // The console is the terminal of the machine the bot runs on: its user is the owner
            // (not the people `okbot chat` lets it pretend to be).
            let local = event.conversation.channel.platform() == "console"
                && self
                    .config
                    .console_owner
                    .as_ref()
                    .is_none_or(|owner| *owner == event.author.id);
            if local && !owners.contains(&me) {
                owners.push(me.clone());
            }
            return owners.contains(&me).then(|| okbot_core::Person {
                id: config::OWNER.to_string(),
                accounts: owners,
            });
        }
        self.gate
            .lists()
            .person(&event.conversation.channel, &event.author.id)
            .cloned()
    }

    /// An administrator: listed in `[bot] admins`, or the owner of a personal bot.
    pub(crate) async fn is_admin(&self, event: &InboundEvent) -> bool {
        // Never through another bot (ADR 0014).
        if team::is_peer(event) {
            return false;
        }
        self.gate.is_admin(event) || (self.config.personal && self.person_of(event).await.is_some())
    }

    /// The author's roles (ADR 0011): `everyone`, `admins` for administrators, `[roles]` of the
    /// account or its linked person, and grants that have not expired. A store error drops the
    /// grants (fails closed).
    pub(crate) async fn roles_of(
        &self,
        event: &InboundEvent,
    ) -> std::collections::BTreeSet<String> {
        if team::is_peer(event) {
            return team::roles(self, event).await;
        }
        self.own_roles(event).await
    }

    /// The roles of the event's author on this bot, as for a message they write here.
    pub(crate) async fn own_roles(
        &self,
        event: &InboundEvent,
    ) -> std::collections::BTreeSet<String> {
        let mut roles = std::collections::BTreeSet::from([config::ROLE_EVERYONE.to_string()]);
        if self.is_admin(event).await {
            roles.insert(config::ROLE_ADMINS.to_string());
        }
        let lists = self.gate.lists();
        let account = (event.conversation.channel.clone(), event.author.id.clone());
        if let Some(r) = lists.roles.accounts.get(&account) {
            roles.extend(r.iter().cloned());
        }
        let person = self.person_of(event).await;
        if let Some(r) = person.as_ref().and_then(|p| lists.roles.people.get(&p.id)) {
            roles.extend(r.iter().cloned());
        }
        if lists.roles.names.is_empty() {
            return roles;
        }
        let account = format!("{}/{}", account.0, account.1);
        let person = person.map(|p| format!("person:{}", p.id));
        match self.store.role_grants(self.clock.now()).await {
            Ok(grants) => roles.extend(
                grants
                    .into_iter()
                    .filter(|g| g.account == account || Some(&g.account) == person.as_ref())
                    .filter(|g| lists.roles.names.contains(&g.role))
                    .map(|g| g.role),
            ),
            Err(error) => tracing::error!(%error, "cannot read role grants"),
        }
        roles
    }

    /// The key the author's usage and tool calls are recorded under.
    pub(crate) async fn person_key(&self, event: &InboundEvent) -> String {
        if let Some(key) = team::person_key(self, event).await {
            return key;
        }
        let person = self.person_of(event).await;
        okbot_core::person_key(
            &event.conversation.channel,
            &event.author.id,
            person.as_ref().map(|p| p.id.as_str()),
        )
    }
}

/// Builds a [`Runtime`].
pub struct RuntimeBuilder {
    config: RuntimeConfig,
    store: Option<Arc<dyn ConversationStore>>,
    agent: Option<Arc<dyn AgentBackend>>,
    knowledge: Option<Arc<dyn KnowledgeProvider>>,
    memory: Option<Arc<dyn MemoryStore>>,
    tasks: Option<Arc<dyn TaskStore>>,
    artifacts: Option<Arc<dyn okbot_core::ArtifactStore>>,
    workspaces: Option<Arc<dyn okbot_core::WorkspaceStore>>,
    triage: Option<Arc<dyn AgentBackend>>,
    renderer: Option<Arc<dyn Renderer>>,
    charts: Option<Arc<dyn okbot_core::ChartRenderer>>,
    clock: Arc<dyn Clock>,
    channels: Vec<Arc<dyn Channel>>,
    http: Option<HttpOptions>,
    oauth: Option<Arc<oauth::Connector>>,
    peers: Option<Arc<dyn okbot_core::Peers>>,
    apps: Option<(Arc<dyn okbot_core::AppDirectory>, axum::Router)>,
}

impl RuntimeBuilder {
    /// Serves apps (ADR 0019): `directory` lists them, `routes` serves their shell and files
    /// (`okbot-apps`); the runtime adds the App API and the Open buttons.
    pub fn apps(
        mut self,
        directory: Arc<dyn okbot_core::AppDirectory>,
        routes: axum::Router,
    ) -> Self {
        self.apps = Some((directory, routes));
        self
    }

    /// Sets the bot's peers (ADR 0014): the agent may delegate to them.
    pub fn peers(mut self, peers: Arc<dyn okbot_core::Peers>) -> Self {
        self.peers = Some(peers);
        self
    }

    /// Sets the OAuth connector (needed by `[[mcp]] auth = "oauth"` servers).
    pub fn oauth(mut self, connector: Arc<oauth::Connector>) -> Self {
        self.oauth = Some(connector);
        self
    }

    /// Sets the conversation store (required).
    pub fn store(mut self, store: Arc<dyn ConversationStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Sets the agent backend (required).
    pub fn agent(mut self, agent: Arc<dyn AgentBackend>) -> Self {
        self.agent = Some(agent);
        self
    }

    /// Sets the knowledge provider (optional; without it the bot answers from history only).
    pub fn knowledge(mut self, knowledge: Arc<dyn KnowledgeProvider>) -> Self {
        self.knowledge = Some(knowledge);
        self
    }

    /// Sets the memory store (optional; enables `/remember`, `/forget`, `/memories`).
    pub fn memory(mut self, memory: Arc<dyn MemoryStore>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Sets the task store (optional; enables `/tasks` and `/done`).
    pub fn tasks(mut self, tasks: Arc<dyn TaskStore>) -> Self {
        self.tasks = Some(tasks);
        self
    }

    /// Sets the artifact store (optional; enables the artifacts app and its Open buttons).
    pub fn artifacts(mut self, artifacts: Arc<dyn okbot_core::ArtifactStore>) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// Sets the workspace store (optional; enables `/workspace`, `/board` and the workspace
    /// app, ADR 0022).
    pub fn workspaces(mut self, workspaces: Arc<dyn okbot_core::WorkspaceStore>) -> Self {
        self.workspaces = Some(workspaces);
        self
    }

    /// Sets the agent that reads `always` workspaces in batches: a small model without tools
    /// (optional; the main agent otherwise).
    pub fn triage_agent(mut self, agent: Arc<dyn AgentBackend>) -> Self {
        self.triage = Some(agent);
        self
    }

    /// Sets the renderer (required).
    pub fn renderer(mut self, renderer: Arc<dyn Renderer>) -> Self {
        self.renderer = Some(renderer);
        self
    }

    /// Draws the charts of interactive views as pictures on channels that show them (ADR 0016).
    pub fn charts(mut self, charts: Arc<dyn okbot_core::ChartRenderer>) -> Self {
        self.charts = Some(charts);
        self
    }

    /// Replaces the system clock.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Adds a channel.
    pub fn channel(mut self, channel: Arc<dyn Channel>) -> Self {
        self.channels.push(channel);
        self
    }

    /// Serves health and webhooks over HTTP.
    pub fn http(mut self, options: HttpOptions) -> Self {
        self.http = Some(options);
        self
    }

    /// Checks the configuration and builds the runtime.
    pub fn build(self) -> Result<Runtime, BuildError> {
        let mut channels = HashMap::new();
        for channel in self.channels {
            let id = channel.id().clone();
            if channels.insert(id.clone(), channel).is_some() {
                return Err(BuildError::DuplicateChannel(id));
            }
        }
        let (tx, rx) = mpsc::channel(1024);
        let in_flight = Arc::new(InFlight::default());
        let shared = Arc::new(Shared {
            gate: policy::Gate::new(&self.config),
            config: self.config,
            store: self
                .store
                .ok_or(BuildError::Missing("conversation store"))?,
            agent: self.agent.ok_or(BuildError::Missing("agent backend"))?,
            knowledge: self.knowledge,
            memory: self.memory,
            tasks: self.tasks,
            artifacts: self.artifacts,
            workspaces: self.workspaces,
            triage: self.triage,
            live: crate::capture::Live::default(),
            renderer: self.renderer.ok_or(BuildError::Missing("renderer"))?,
            charts: self.charts,
            clock: self.clock,
            channels,
            in_flight: in_flight.clone(),
            metrics: metrics::Metrics::default(),
            prompts: interact::Prompts::default(),
            issued: identity::Issued::default(),
            interact_url: std::sync::OnceLock::new(),
            notified: crate::notify::Recent::default(),
            gateway: Arc::default(),
            oauth: self.oauth,
            peers: self.peers,
            sink: std::sync::OnceLock::new(),
            apps: self
                .apps
                .map(|(directory, routes)| apps::Apps::new(directory, routes)),
        });
        Ok(Runtime {
            shared: shared.clone(),
            sink: Arc::new(EventSink {
                tx,
                in_flight,
                shared: shared.clone(),
            }),
            rx,
            http: self.http,
        })
    }
}

/// Receives events from channels.
pub(crate) struct EventSink {
    tx: mpsc::Sender<Tracked>,
    in_flight: Arc<InFlight>,
    shared: Arc<Shared>,
}

#[async_trait]
impl InboundSink for EventSink {
    async fn deliver(&self, event: InboundEvent) -> Result<(), SinkClosed> {
        let guard = self.in_flight.enter();
        self.tx.send((event, guard)).await.map_err(|_| SinkClosed)
    }

    async fn answer(&self, answer: okbot_core::PromptAnswer) -> Result<(), SinkClosed> {
        if self.tx.is_closed() {
            return Err(SinkClosed);
        }
        tokio::spawn(interact::answer(self.shared.clone(), answer));
        Ok(())
    }

    async fn prompt(
        &self,
        id: &str,
        conversation: &okbot_core::ConversationKey,
    ) -> Option<okbot_core::Prompt> {
        ui::lookup(&self.shared, id, conversation).await
    }

    async fn launch(&self, press: okbot_core::PromptAnswer) -> Option<okbot_core::PrivateReply> {
        if self.tx.is_closed() {
            return None;
        }
        apps::launch(self.shared.clone(), press).await
    }
}

/// Observes a running runtime.
#[derive(Clone)]
pub struct RuntimeHandle {
    sink: Arc<EventSink>,
}

impl RuntimeHandle {
    /// The sink channels deliver to (also usable to inject events in tests).
    pub fn sink(&self) -> Arc<dyn InboundSink> {
        self.sink.clone()
    }

    /// Replaces who is answered and with which rights (`[bot] admins`, `allow_users`,
    /// `blocked_users`, `[people]`, `[roles]`) without a restart. Turns already running keep the
    /// lists they started with; every later event, command, prompt answer and grant uses these.
    pub fn reload_access(&self, lists: AccessLists) {
        self.sink.shared.gate.reload(lists);
    }

    /// Resolves once every delivered event has been fully handled.
    pub async fn wait_idle(&self) {
        loop {
            let notified = self.sink.in_flight.idle.notified();
            if self.sink.in_flight.current() == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// The message pipeline.
pub struct Runtime {
    shared: Arc<Shared>,
    sink: Arc<EventSink>,
    rx: mpsc::Receiver<Tracked>,
    http: Option<HttpOptions>,
}

impl Runtime {
    /// Starts building a runtime.
    pub fn builder(config: RuntimeConfig) -> RuntimeBuilder {
        RuntimeBuilder {
            config,
            store: None,
            agent: None,
            knowledge: None,
            memory: None,
            tasks: None,
            artifacts: None,
            workspaces: None,
            triage: None,
            renderer: None,
            charts: None,
            clock: Arc::new(SystemClock),
            channels: Vec::new(),
            http: None,
            oauth: None,
            peers: None,
            apps: None,
        }
    }

    /// A handle for observing the runtime after [`Runtime::run`] takes it.
    pub fn handle(&self) -> RuntimeHandle {
        RuntimeHandle {
            sink: self.sink.clone(),
        }
    }

    /// Runs channels, the HTTP server and the pipeline until `shutdown` is cancelled, then gives
    /// running turns [`RuntimeConfig::shutdown_grace`] to finish.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), RunError> {
        let Self {
            shared,
            sink,
            rx,
            http,
        } = self;
        let channel_stop = shutdown.child_token();
        let mut tasks = tokio::task::JoinSet::new();
        let menu = Arc::new(mcp_command::menu(&shared.config));
        for channel in shared.channels.values() {
            let channel = channel.clone();
            let sink: Arc<dyn InboundSink> = sink.clone();
            let stop = channel_stop.clone();
            let menu = menu.clone();
            tasks.spawn(async move {
                let id = channel.id().clone();
                if !menu.is_empty()
                    && let Err(error) = channel.set_commands(&menu).await
                {
                    tracing::warn!(channel = %id, %error, "cannot list the commands in the menu");
                }
                tracing::info!(channel = %id, "channel starting");
                match channel.run(sink, stop).await {
                    Ok(()) => tracing::info!(channel = %id, "channel stopped"),
                    Err(error) => tracing::error!(channel = %id, %error, "channel failed"),
                }
            });
        }
        let _ = shared.sink.set(Arc::downgrade(&sink));
        if shared.peers.is_some() {
            let shared = shared.clone();
            let sink = sink.clone();
            tasks.spawn(async move {
                team::resume(&shared).await;
                drop(sink); // the sink stays up while resuming
            });
        }
        if !shared.config.mcp.is_empty()
            || shared.peers.is_some()
            || shared.config.any_interactive()
        {
            let gateway = gateway::serve(shared.clone(), channel_stop.clone())
                .await
                .map_err(|source| RunError::Http {
                    addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                    source,
                })?;
            tasks.spawn(gateway);
        }
        let sweep = http.is_some() || !shared.config.mcp.is_empty() || shared.peers.is_some();
        if let Some(options) = http {
            let server = http::serve(options, shared.clone(), sink.clone(), channel_stop.clone())
                .await
                .map_err(|(addr, source)| RunError::Http { addr, source })?;
            tasks.spawn(server);
        }
        if sweep {
            tasks.spawn(interact::sweep(shared.clone(), channel_stop.clone()));
        }
        if !shared.config.automations.is_empty() {
            let sink: Arc<dyn InboundSink> = sink.clone();
            tasks.spawn(automation::run(shared.clone(), sink, channel_stop.clone()));
        }
        if shared.workspaces.is_some() {
            tasks.spawn(capture::run(shared.clone(), channel_stop.clone()));
        }
        if shared.tasks.is_some() && shared.config.schedule.enabled {
            let sink: Arc<dyn InboundSink> = sink.clone();
            tasks.spawn(schedule::run(shared.clone(), sink, channel_stop.clone()));
        }
        drop(sink);

        let work_stop = CancellationToken::new();
        dispatch::Dispatcher::new(shared.clone(), work_stop.clone())
            .run(rx, shutdown.clone())
            .await;

        // Shutdown: stop intake, let running turns finish within the grace period.
        channel_stop.cancel();
        let grace = shared.config.shutdown_grace;
        let in_flight = shared.in_flight.clone();
        let drained = tokio::time::timeout(grace, async {
            loop {
                let notified = in_flight.idle.notified();
                if in_flight.current() == 0 {
                    break;
                }
                notified.await;
            }
        })
        .await;
        if drained.is_err() {
            tracing::warn!(
                ?grace,
                "cancelling turns still running after the grace period"
            );
        }
        work_stop.cancel();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}
