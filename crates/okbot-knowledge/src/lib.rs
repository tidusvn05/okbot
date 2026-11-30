//! okbase integration for okbot: knowledge bundle, scoped MCP tools and memory.
//!
//! [`Knowledge`] opens the bot's okbase bundle and implements [`KnowledgeProvider`]:
//!
//! - **context**: persona documents, the bundle catalog (shared folders only) and the requester's
//!   profile, for the system prompt;
//! - **grant**: a run token for the loopback MCP endpoint, where okbase serves `kb_grep`,
//!   `kb_get`, `kb_query`, … limited to what the requester may see;
//! - **excerpts**: lexical search results for agents that cannot use MCP.
//!
//! Visibility (design §5.3): everyone sees `persona/`, `system/`, `knowledge/`, `data/` and
//! `memory/global/`; a user additionally sees their own profile and notes, a room its own notes.

mod areas;
mod artifact_tools;
mod artifacts;
mod bot_mcp;
mod inbox;
mod journal;
mod mcp;
mod memory;
mod packs;
mod paths;
mod scope;
mod task_tools;
mod tasks;
mod template;
mod tokens;
mod workspace_tools;
mod workspaces;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use okbase::{Bundle, CatalogOptions, GetRequest, GrepRequest, OpenOptions, StateDir};
use okbot_core::{
    ArtifactError, CancellationToken, KnowledgeContext, KnowledgeError, KnowledgeProvider,
    McpServer, MemoryEntry, MemoryError, MemoryNote, MemoryScope, MemoryStore, NewTask, Requester,
    RunGrant, Secret, Task, TaskChange, TaskError, TaskStore, ToolPolicy, async_trait,
};

pub use inbox::{NewDocument, readable_extension};
pub use packs::{PACKS, Pack, PackInstall, install_pack, pack};
pub use template::{default_bundle_files, write_default_bundle};

/// Name of the environment variable that carries the run token to the agent.
pub const KB_TOKEN_ENV: &str = "KB_MCP_TOKEN";

/// How to open the knowledge bundle.
#[derive(Debug, Clone)]
pub struct KnowledgeOptions {
    /// Bundle directory.
    pub root: PathBuf,
    /// Where okbase keeps its index; `None` lets okbase choose (`<bundle>/.okbase`).
    pub index_dir: Option<PathBuf>,
    /// Largest catalog placed in the system prompt, in estimated tokens.
    pub catalog_tokens: usize,
    /// Changed files are picked up after at most this long.
    pub refresh_every: Duration,
    /// IANA time zone for task times written without an offset (`Asia/Ho_Chi_Minh`); UTC if
    /// unset or unknown.
    pub timezone: Option<String>,
    /// Bounds on artifacts (`[artifacts]`, ADR 0021); `None`: the agent has no artifact tools.
    pub artifacts: Option<okbot_core::ArtifactLimits>,
}

impl KnowledgeOptions {
    /// Defaults for the bundle at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            index_dir: None,
            catalog_tokens: 3000,
            refresh_every: Duration::from_secs(5),
            timezone: None,
            artifacts: Some(okbot_core::ArtifactLimits::default()),
        }
    }
}

fn bundle_error(e: impl std::error::Error + Send + Sync + 'static) -> KnowledgeError {
    KnowledgeError::Bundle(Box::new(e))
}

fn other_error(e: impl std::error::Error + Send + Sync + 'static) -> KnowledgeError {
    KnowledgeError::Other(Box::new(e))
}

/// The bot's knowledge and memory, backed by okbase.
pub struct Knowledge {
    bundle: Bundle,
    options: KnowledgeOptions,
    tokens: Arc<tokens::RunTokens>,
    mcp_addr: Mutex<Option<SocketAddr>>,
    catalog: Mutex<Option<String>>,
    notes: memory::Notes,
    tasks: tasks::Tasks,
    artifacts: artifacts::Artifacts,
    workspaces: workspaces::Workspaces,
    journal: journal::Journal,
    /// Serializes memory writes (one bot process owns its bundle).
    writes: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for Knowledge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Knowledge")
            .field("root", &self.options.root)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Knowledge {
    /// Opens and indexes the bundle. Blocking: call it at start-up or from `spawn_blocking`.
    pub fn open(options: KnowledgeOptions) -> Result<Self, KnowledgeError> {
        let state_dir = options
            .index_dir
            .clone()
            .map_or(StateDir::Auto, StateDir::Path);
        let bundle = Bundle::open(
            &options.root,
            OpenOptions {
                state_dir,
                ..OpenOptions::default()
            },
        )
        .map_err(bundle_error)?;
        bundle.sync().map_err(bundle_error)?;
        let tz = options
            .timezone
            .as_deref()
            .and_then(|name| {
                jiff::tz::TimeZone::get(name)
                    .inspect_err(
                        |error| tracing::warn!(%error, name, "unknown time zone; using UTC"),
                    )
                    .ok()
            })
            .unwrap_or(jiff::tz::TimeZone::UTC);
        Ok(Self {
            bundle,
            notes: memory::Notes::new(&options.root),
            tasks: tasks::Tasks::new(&options.root, tz.clone()),
            workspaces: workspaces::Workspaces::new(&options.root, tz.clone()),
            artifacts: artifacts::Artifacts::new(
                &options.root,
                tz.clone(),
                options.artifacts.unwrap_or_default(),
            ),
            journal: journal::Journal::new(&options.root, tz),
            options,
            tokens: Arc::new(tokens::RunTokens::default()),
            mcp_addr: Mutex::new(None),
            catalog: Mutex::new(None),
            writes: tokio::sync::Mutex::new(()),
        })
    }

    /// The okbase bundle (for lint and maintenance commands).
    pub fn bundle(&self) -> &Bundle {
        &self.bundle
    }

    /// The bundle directory.
    pub fn root(&self) -> &Path {
        &self.options.root
    }

    /// Starts the loopback MCP endpoint used by [`KnowledgeProvider::grant`]: okbase's knowledge
    /// tools at `/kb/mcp` and memory tools at `/bot/mcp`. Without it, grants carry no tools.
    pub async fn start_mcp(
        self: &Arc<Self>,
        stop: CancellationToken,
    ) -> std::io::Result<SocketAddr> {
        let bot = bot_mcp::router(bot_mcp::BotServer {
            knowledge: self.clone(),
            tokens: self.tokens.clone(),
        });
        let router = mcp::router(self.bundle.clone(), &self.tokens, bot);
        let addr = mcp::serve(router, stop).await?;
        *lock(&self.mcp_addr) = Some(addr);
        Ok(addr)
    }

    /// Re-indexes changed files at most every `refresh_every`; drops the cached catalog on change.
    async fn refresh(&self) {
        let bundle = self.bundle.clone();
        let every = self.options.refresh_every;
        match tokio::task::spawn_blocking(move || bundle.refresh(every)).await {
            Ok(Ok(true)) => *lock(&self.catalog) = None,
            Ok(Ok(false)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "knowledge refresh failed"),
            Err(error) => tracing::warn!(%error, "knowledge refresh task failed"),
        }
    }

    async fn catalog(&self) -> Result<String, KnowledgeError> {
        if let Some(cached) = lock(&self.catalog).clone() {
            return Ok(cached);
        }
        let bundle = self.bundle.clone();
        let options = CatalogOptions {
            max_tokens: self.options.catalog_tokens,
        };
        let content = tokio::task::spawn_blocking(move || {
            bundle
                .catalog(&options, &scope::shared())
                .map(|c| c.content)
        })
        .await
        .map_err(other_error)?
        .map_err(bundle_error)?;
        *lock(&self.catalog) = Some(content.clone());
        Ok(content)
    }

    /// Bodies of the documents in `persona/`, in file-name order.
    fn persona(&self) -> String {
        let dir = self.options.root.join("persona");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return String::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "md")
                    && p.file_name().is_some_and(|n| n != "index.md")
            })
            .collect();
        files.sort();
        files
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .map(|text| strip_frontmatter(&text).trim().to_string())
            .filter(|body| !body.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// After a memory change: re-index, drop the cached catalog, commit when the bundle is a git
    /// repository.
    async fn after_write(&self, message: String) {
        let bundle = self.bundle.clone();
        if let Ok(Err(error)) = tokio::task::spawn_blocking(move || bundle.sync()).await {
            tracing::warn!(%error, "re-indexing after a memory change failed");
        }
        *lock(&self.catalog) = None;
        let root = self.options.root.clone();
        let _ = tokio::task::spawn_blocking(move || memory::git_commit(&root, &message)).await;
    }

    /// Saves a note written during a run with tool policy `policy` (recorded on the note).
    pub(crate) async fn save_with_policy(
        &self,
        who: &Requester,
        note: MemoryNote,
        policy: &'static str,
    ) -> Result<MemoryEntry, MemoryError> {
        let _guard = self.writes.lock().await;
        let notes = self.notes.clone();
        let requester = who.clone();
        let entry = tokio::task::spawn_blocking(move || {
            notes.save(&requester, &note, jiff::Timestamp::now(), policy)
        })
        .await
        .map_err(|e| MemoryError::Backend(Box::new(e)))??;
        self.after_write(format!("memory: save {}", entry.id)).await;
        Ok(entry)
    }

    /// The time zone task times are read and written in.
    pub fn timezone(&self) -> &jiff::tz::TimeZone {
        self.tasks.tz()
    }

    /// Runs a task write on the blocking pool under the write lock, then re-indexes and commits.
    async fn task_write<T: Send + 'static>(
        &self,
        what: impl FnOnce(&tasks::Tasks) -> Result<T, TaskError> + Send + 'static,
        message: impl FnOnce(&T) -> String,
    ) -> Result<T, TaskError> {
        let _guard = self.writes.lock().await;
        let tasks = self.tasks.clone();
        let out = tokio::task::spawn_blocking(move || what(&tasks))
            .await
            .map_err(|e| TaskError::Backend(Box::new(e)))??;
        self.after_write(message(&out)).await;
        Ok(out)
    }

    /// Every task in the bundle (for operators and the scheduler), in display order.
    pub async fn all_tasks(&self) -> Vec<Task> {
        let tasks = self.tasks.clone();
        tokio::task::spawn_blocking(move || tasks.all())
            .await
            .unwrap_or_default()
    }

    /// Changes any task by id (for operators and the scheduler).
    pub async fn change_task(&self, id: &str, change: TaskChange) -> Result<Task, TaskError> {
        let id = id.to_string();
        self.task_write(
            move |t| {
                let task = t
                    .all()
                    .into_iter()
                    .find(|task| task.id == id || task.id.ends_with(&format!("/{id}")))
                    .ok_or_else(|| TaskError::NotFound(id.clone()))?;
                t.apply(task, change, jiff::Timestamp::now())
            },
            |task| format!("tasks: update {}", task.id),
        )
        .await
    }

    /// Removes any task by id (for operators).
    pub async fn remove_task(&self, id: &str) -> Result<(), TaskError> {
        let id = id.to_string();
        let message = format!("tasks: remove {id} (operator)");
        self.task_write(move |t| t.remove(&id), |()| message).await
    }

    /// Rewrites a visible note (the `memory_update` tool).
    pub(crate) async fn update_note(
        &self,
        who: &Requester,
        id: &str,
        text: String,
        title: Option<String>,
    ) -> Result<MemoryEntry, MemoryError> {
        let _guard = self.writes.lock().await;
        let notes = self.notes.clone();
        let requester = who.clone();
        let id = id.to_string();
        let entry = tokio::task::spawn_blocking(move || {
            notes.update(
                &requester,
                &id,
                &text,
                title.as_deref(),
                jiff::Timestamp::now(),
            )
        })
        .await
        .map_err(|e| MemoryError::Backend(Box::new(e)))??;
        self.after_write(format!("memory: update {}", entry.id))
            .await;
        Ok(entry)
    }

    /// Saves a document into `knowledge/inbox/` and makes it searchable at once (`knowledge_add`,
    /// `okbot kb add`). Returns its id.
    pub async fn add_document(&self, doc: NewDocument) -> Result<String, KnowledgeError> {
        let _guard = self.writes.lock().await;
        let root = self.options.root.clone();
        let tz = self.tasks.tz().clone();
        let id = tokio::task::spawn_blocking(move || {
            inbox::save(&root, &tz, &doc, jiff::Timestamp::now())
        })
        .await
        .map_err(other_error)?
        .map_err(|e| KnowledgeError::Other(e.into()))?;
        self.after_write(format!("knowledge: add {id}")).await;
        Ok(id)
    }

    /// Every note in the bundle (for operators).
    pub async fn all_notes(&self) -> Vec<MemoryEntry> {
        let notes = self.notes.clone();
        tokio::task::spawn_blocking(move || notes.all())
            .await
            .unwrap_or_default()
    }

    /// Removes any note by id (for operators).
    pub async fn remove_note(&self, id: &str) -> Result<(), MemoryError> {
        let _guard = self.writes.lock().await;
        let notes = self.notes.clone();
        let target = id.to_string();
        tokio::task::spawn_blocking(move || notes.remove(&target))
            .await
            .map_err(|e| MemoryError::Backend(Box::new(e)))??;
        self.after_write(format!("memory: remove {id} (operator)"))
            .await;
        Ok(())
    }

    async fn user_profile(&self, who: &Requester) -> Option<String> {
        let bundle = self.bundle.clone();
        // The person's profile first, then the profiles of their accounts (or of this account).
        let ids = paths::personal_dirs(who);
        let scope = scope::for_requester(who);
        let profile = tokio::task::spawn_blocking(move || {
            ids.into_iter().find_map(|id| {
                let request = GetRequest {
                    id,
                    max_tokens: Some(800),
                    ..GetRequest::default()
                };
                bundle
                    .get(&request, &scope)
                    .ok()
                    .map(|r| strip_frontmatter(&r.content).trim().to_string())
                    .filter(|s| !s.is_empty())
            })
        })
        .await
        .ok()
        .flatten();
        let notes: Vec<String> = MemoryStore::list(self, who)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.scope == MemoryScope::User)
            .take(20)
            .map(|e| format!("- {} ({})", e.text.replace('\n', " "), e.id))
            .collect();
        match (profile, notes.is_empty()) {
            (None, true) => None,
            (Some(p), true) => Some(p),
            (p, false) => Some(format!(
                "{}Notes about this person:\n{}",
                p.map(|p| format!("{p}\n\n")).unwrap_or_default(),
                notes.join("\n")
            )),
        }
    }
}

/// The text after a leading `---` frontmatter block.
fn strip_frontmatter(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("---") else {
        return text;
    };
    match rest.find("\n---") {
        Some(end) => {
            let after = &rest[end + 4..];
            after.strip_prefix('\n').unwrap_or(after)
        }
        None => text,
    }
}

/// A regex alternation of the query's words (3+ characters), most specific first.
fn search_pattern(query: &str) -> Option<String> {
    let mut words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect();
    words.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    words.dedup();
    words.truncate(12);
    (!words.is_empty()).then(|| words.join("|"))
}

#[async_trait]
impl KnowledgeProvider for Knowledge {
    async fn context(&self, who: &Requester) -> Result<KnowledgeContext, KnowledgeError> {
        self.refresh().await;
        Ok(KnowledgeContext {
            persona: self.persona(),
            catalog: self.catalog().await?,
            user_profile: self.user_profile(who).await,
        })
    }

    async fn grant(
        &self,
        who: &Requester,
        run: &okbot_core::RunInfo<'_>,
    ) -> Result<RunGrant, KnowledgeError> {
        let (tools, ttl) = (run.tools, run.ttl);
        let Some(addr) = *lock(&self.mcp_addr) else {
            return Ok(RunGrant::none());
        };
        let context = tokens::RunContext {
            who: who.clone(),
            policy: if tools == ToolPolicy::McpOnly {
                "mcp-only"
            } else {
                "web"
            },
            attachments: run.attachments.to_vec(),
            admin: run.admin && !run.read_only,
            read_only: run.read_only,
            see_also: run.see_also.to_vec(),
        };
        let (token, guard) = self.tokens.issue(scope::for_requester(who), context, ttl);
        Ok(RunGrant::new(
            vec![
                McpServer {
                    name: "kb".into(),
                    url: format!("http://{addr}{}", mcp::KB_PATH),
                    bearer_token_env: KB_TOKEN_ENV.into(),
                },
                McpServer {
                    name: "bot".into(),
                    url: format!("http://{addr}{}", mcp::BOT_PATH),
                    bearer_token_env: KB_TOKEN_ENV.into(),
                },
            ],
            vec![(KB_TOKEN_ENV.into(), Secret::new(token))],
            guard,
        ))
    }

    async fn excerpts(&self, who: &Requester, query: &str) -> Result<String, KnowledgeError> {
        let Some(pattern) = search_pattern(query) else {
            return Ok(String::new());
        };
        self.refresh().await;
        let bundle = self.bundle.clone();
        let scope = scope::for_requester(who);
        tokio::task::spawn_blocking(move || {
            let hits = bundle
                .grep(
                    &GrepRequest {
                        pattern,
                        files_only: true,
                        limit: 5,
                        ..GrepRequest::default()
                    },
                    &scope,
                )
                .map_err(bundle_error)?;
            let mut out = Vec::new();
            for doc in hits.docs.iter().take(3) {
                let request = GetRequest {
                    id: doc.id.clone(),
                    max_tokens: Some(700),
                    ..GetRequest::default()
                };
                if let Ok(got) = bundle.get(&request, &scope) {
                    out.push(format!(
                        "[{}] {}\n{}",
                        got.id,
                        got.title,
                        strip_frontmatter(&got.content).trim()
                    ));
                }
            }
            Ok(out.join("\n\n"))
        })
        .await
        .map_err(other_error)?
    }

    async fn documents(
        &self,
        who: &Requester,
        path: &str,
        text: Option<&str>,
        limit: usize,
    ) -> Result<Vec<okbot_core::DocumentInfo>, KnowledgeError> {
        self.refresh().await;
        let bundle = self.bundle.clone();
        let scope = scope::for_requester(who);
        let request = okbase::QueryRequest {
            filter: okbase::Filter {
                path: (!path.is_empty()).then(|| path.to_string()),
                text: text.map(str::to_string),
                ..okbase::Filter::default()
            },
            sort: Some("-updated".into()),
            limit: Some(limit.clamp(1, 200)),
            ..okbase::QueryRequest::default()
        };
        let found = tokio::task::spawn_blocking(move || bundle.query(&request, &scope))
            .await
            .map_err(other_error)?
            .map_err(bundle_error)?;
        Ok(found
            .docs
            .into_iter()
            // Folder indexes are navigation, not documents.
            .filter(|d| !(d.id.ends_with("/index") || d.id == "index"))
            .map(|d| okbot_core::DocumentInfo {
                id: d.id,
                title: d.title,
                kind: d.concept_type,
                updated: d.updated,
                tags: d.tags,
            })
            .collect())
    }

    async fn document(
        &self,
        who: &Requester,
        id: &str,
    ) -> Result<Option<okbot_core::Document>, KnowledgeError> {
        self.refresh().await;
        let bundle = self.bundle.clone();
        let scope = scope::for_requester(who);
        let request = okbase::GetRequest {
            id: id.to_string(),
            section: None,
            lines: None,
            max_tokens: Some(8000),
        };
        let got = tokio::task::spawn_blocking(move || bundle.get(&request, &scope))
            .await
            .map_err(other_error)?;
        // Out of scope and missing look the same: okbase treats both as not found.
        let Ok(got) = got else { return Ok(None) };
        let field = |key: &str| {
            got.frontmatter
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        let tags = got
            .frontmatter
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(okbot_core::Document {
            info: okbot_core::DocumentInfo {
                id: got.id.clone(),
                title: got.title.clone(),
                kind: field("type"),
                updated: field("updated"),
                tags,
            },
            text: got.content,
            truncated: got.truncated,
        }))
    }
}

#[async_trait]
impl MemoryStore for Knowledge {
    async fn save(&self, who: &Requester, note: MemoryNote) -> Result<MemoryEntry, MemoryError> {
        self.save_with_policy(who, note, "command").await
    }

    async fn list(&self, who: &Requester) -> Result<Vec<MemoryEntry>, MemoryError> {
        let notes = self.notes.clone();
        let requester = who.clone();
        tokio::task::spawn_blocking(move || notes.list(&requester))
            .await
            .map_err(|e| MemoryError::Backend(Box::new(e)))
    }

    async fn note(
        &self,
        who: &Requester,
        scope: MemoryScope,
        text: &str,
    ) -> Result<String, MemoryError> {
        let _guard = self.writes.lock().await;
        let journal = self.journal.clone();
        let requester = who.clone();
        let text = text.to_string();
        let id = tokio::task::spawn_blocking(move || {
            journal.add(&requester, scope, &text, jiff::Timestamp::now())
        })
        .await
        .map_err(|e| MemoryError::Backend(Box::new(e)))??;
        self.after_write(format!("notes: add to {id}")).await;
        Ok(id)
    }

    async fn forget(&self, who: &Requester, id: &str) -> Result<MemoryEntry, MemoryError> {
        let _guard = self.writes.lock().await;
        let notes = self.notes.clone();
        let requester = who.clone();
        let target = id.to_string();
        let entry = tokio::task::spawn_blocking(move || notes.forget(&requester, &target, false))
            .await
            .map_err(|e| MemoryError::Backend(Box::new(e)))??;
        self.after_write(format!("memory: forget {}", entry.id))
            .await;
        Ok(entry)
    }
}

#[async_trait]
impl TaskStore for Knowledge {
    async fn add(&self, who: &Requester, task: NewTask) -> Result<Task, TaskError> {
        let requester = who.clone();
        self.task_write(
            move |t| t.add(&requester, task, jiff::Timestamp::now()),
            |task| format!("tasks: add {}", task.id),
        )
        .await
    }

    async fn list(&self, who: &Requester) -> Result<Vec<Task>, TaskError> {
        let tasks = self.tasks.clone();
        let requester = who.clone();
        tokio::task::spawn_blocking(move || tasks.list(&requester))
            .await
            .map_err(|e| TaskError::Backend(Box::new(e)))
    }

    async fn update(
        &self,
        who: &Requester,
        id: &str,
        change: TaskChange,
    ) -> Result<Task, TaskError> {
        let requester = who.clone();
        let id = id.to_string();
        self.task_write(
            move |t| t.update(&requester, &id, change, jiff::Timestamp::now()),
            |task| format!("tasks: update {}", task.id),
        )
        .await
    }

    async fn delete(&self, who: &Requester, id: &str) -> Result<Task, TaskError> {
        let requester = who.clone();
        let id = id.to_string();
        self.task_write(
            move |t| t.delete(&requester, &id),
            |task| format!("tasks: delete {}", task.id),
        )
        .await
    }

    async fn scheduled(&self) -> Result<Vec<Task>, TaskError> {
        Ok(self
            .all_tasks()
            .await
            .into_iter()
            .filter(|t| t.status.is_active() && t.remind_at.is_some())
            .collect())
    }

    async fn after_fire(&self, id: &str, change: TaskChange) -> Result<Task, TaskError> {
        self.change_task(id, change).await
    }
}

impl Knowledge {
    /// The agent may save and read artifacts.
    pub fn artifacts_enabled(&self) -> bool {
        self.options.artifacts.is_some()
    }

    /// The bounds artifacts are held to, `None` when artifacts are off.
    pub fn artifact_limits(&self) -> Option<okbot_core::ArtifactLimits> {
        self.options.artifacts.map(|_| self.artifacts.limits())
    }

    /// Every artifact in the bundle (for operators and quota reports), newest change first.
    pub async fn all_artifacts(&self) -> Vec<okbot_core::Artifact> {
        let mut all = self
            .artifact_call(None, |s| Ok(s.all()))
            .await
            .unwrap_or_default();
        all.sort_by_key(|a| std::cmp::Reverse(a.updated()));
        all
    }

    /// Any artifact by short or full id, with the content of `version` (for operators).
    pub async fn open_artifact(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<(okbot_core::Artifact, u32, String), ArtifactError> {
        let id = id.to_string();
        self.artifact_call(None, move |s| s.open_any(&id, version))
            .await
    }

    /// Deletes any artifact by short or full id, with every version (for operators).
    pub async fn remove_artifact(&self, id: &str) -> Result<okbot_core::Artifact, ArtifactError> {
        let id = id.to_string();
        self.artifact_call(
            Some(|a: &okbot_core::Artifact| format!("artifacts: delete {} (operator)", a.id)),
            move |s| s.delete_any(&id),
        )
        .await
    }

    async fn artifact_call<T: Send + 'static>(
        &self,
        write: Option<fn(&T) -> String>,
        what: impl FnOnce(&artifacts::Artifacts) -> Result<T, ArtifactError> + Send + 'static,
    ) -> Result<T, ArtifactError> {
        let _guard = match write {
            Some(_) => Some(self.writes.lock().await),
            None => None,
        };
        let store = self.artifacts.clone();
        let out = tokio::task::spawn_blocking(move || what(&store))
            .await
            .map_err(|e| ArtifactError::Backend(Box::new(e)))??;
        if let Some(message) = write {
            self.after_write(message(&out)).await;
        }
        Ok(out)
    }
}

#[async_trait]
impl okbot_core::ArtifactStore for Knowledge {
    async fn save(
        &self,
        who: &Requester,
        new: okbot_core::NewArtifact,
    ) -> Result<okbot_core::Artifact, ArtifactError> {
        let who = who.clone();
        self.artifact_call(
            Some(|a: &okbot_core::Artifact| format!("artifacts: save {} v{}", a.id, a.latest().n)),
            move |s| s.save(&who, &new, jiff::Timestamp::now()),
        )
        .await
    }

    async fn list(&self, who: &Requester) -> Result<Vec<okbot_core::Artifact>, ArtifactError> {
        let who = who.clone();
        self.artifact_call(None, move |s| Ok(s.list(&who))).await
    }

    async fn open(
        &self,
        who: &Requester,
        id: &str,
        version: Option<u32>,
    ) -> Result<(okbot_core::Artifact, u32, String), ArtifactError> {
        let (who, id) = (who.clone(), id.to_string());
        self.artifact_call(None, move |s| s.open(&who, &id, version))
            .await
    }

    async fn rename(
        &self,
        who: &Requester,
        id: &str,
        title: &str,
    ) -> Result<okbot_core::Artifact, ArtifactError> {
        let (who, id, title) = (who.clone(), id.to_string(), title.to_string());
        self.artifact_call(
            Some(|a: &okbot_core::Artifact| format!("artifacts: rename {}", a.id)),
            move |s| s.rename(&who, &id, &title),
        )
        .await
    }

    async fn delete(
        &self,
        who: &Requester,
        id: &str,
    ) -> Result<okbot_core::Artifact, ArtifactError> {
        let (who, id) = (who.clone(), id.to_string());
        self.artifact_call(
            Some(|a: &okbot_core::Artifact| format!("artifacts: delete {}", a.id)),
            move |s| s.delete(&who, &id),
        )
        .await
    }
}

impl Knowledge {
    async fn workspace_call<T: Send + 'static>(
        &self,
        write: Option<String>,
        what: impl FnOnce(&workspaces::Workspaces) -> Result<T, okbot_core::WorkspaceError>
        + Send
        + 'static,
    ) -> Result<T, okbot_core::WorkspaceError> {
        let _guard = match write {
            Some(_) => Some(self.writes.lock().await),
            None => None,
        };
        let store = self.workspaces.clone();
        let out = tokio::task::spawn_blocking(move || what(&store))
            .await
            .map_err(|e| okbot_core::WorkspaceError::Backend(Box::new(e)))??;
        if let Some(message) = write {
            self.after_write(message).await;
        }
        Ok(out)
    }
}

#[async_trait]
impl okbot_core::WorkspaceStore for Knowledge {
    async fn workspaces(&self) -> Result<Vec<okbot_core::Workspace>, okbot_core::WorkspaceError> {
        self.workspace_call(None, |s| Ok(s.all())).await
    }

    async fn save_workspace(
        &self,
        workspace: &okbot_core::Workspace,
    ) -> Result<(), okbot_core::WorkspaceError> {
        let w = workspace.clone();
        let message = format!("workspaces: {} {} ({})", w.id, w.state, w.name);
        self.workspace_call(Some(message), move |s| s.save(&w))
            .await
    }

    async fn items(
        &self,
        workspace: &okbot_core::Workspace,
    ) -> Result<Vec<okbot_core::WorkItem>, okbot_core::WorkspaceError> {
        let w = workspace.clone();
        self.workspace_call(None, move |s| Ok(s.items(&w))).await
    }

    async fn create_item(
        &self,
        workspace: &okbot_core::Workspace,
        by: &str,
        new: okbot_core::NewWorkItem,
    ) -> Result<okbot_core::WorkItem, okbot_core::WorkspaceError> {
        let (w, by) = (workspace.clone(), by.to_string());
        let message = format!("workspaces: {} add item ({by})", w.id);
        self.workspace_call(Some(message), move |s| {
            s.create(&w, &by, new, jiff::Timestamp::now())
        })
        .await
    }

    async fn update_item(
        &self,
        workspace: &okbot_core::Workspace,
        id: &str,
        by: &str,
        change: okbot_core::WorkChange,
    ) -> Result<okbot_core::WorkItem, okbot_core::WorkspaceError> {
        let (w, id, by) = (workspace.clone(), id.to_string(), by.to_string());
        let message = format!("workspaces: {} change {id} ({by})", w.id);
        self.workspace_call(Some(message), move |s| {
            s.update(&w, &id, &by, change, jiff::Timestamp::now())
        })
        .await
    }

    async fn decisions(
        &self,
        workspace: &okbot_core::Workspace,
    ) -> Result<Vec<okbot_core::Decision>, okbot_core::WorkspaceError> {
        let w = workspace.clone();
        self.workspace_call(None, move |s| Ok(s.decisions(&w)))
            .await
    }

    async fn add_decision(
        &self,
        workspace: &okbot_core::Workspace,
        decision: okbot_core::Decision,
    ) -> Result<(), okbot_core::WorkspaceError> {
        let w = workspace.clone();
        let message = format!("workspaces: {} decision ({})", w.id, decision.by);
        self.workspace_call(Some(message), move |s| s.add_decision(&w, &decision))
            .await
    }

    async fn delete_item(
        &self,
        workspace: &okbot_core::Workspace,
        id: &str,
        by: &str,
    ) -> Result<okbot_core::WorkItem, okbot_core::WorkspaceError> {
        let (w, id) = (workspace.clone(), id.to_string());
        let message = format!("workspaces: {} delete {id} ({by})", w.id);
        self.workspace_call(Some(message), move |s| s.delete(&w, &id))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_is_stripped() {
        assert_eq!(strip_frontmatter("---\na: 1\n---\nBody"), "Body");
        assert_eq!(strip_frontmatter("No frontmatter"), "No frontmatter");
    }

    #[test]
    fn search_patterns() {
        assert_eq!(
            search_pattern("Chính sách đổi trả là gì?").as_deref(),
            Some("chính|sách|đổi|trả")
        );
        assert_eq!(search_pattern("a b ?"), None);
    }
}
