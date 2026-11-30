//! Group workspaces in the bundle (ADR 0022): `workspaces/rooms/<channel>/<room>/` holds the
//! workspace's record (`workspace.json`) and one OKF document per work item (`items/w-….md`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use okbot_core::{
    ApplyPolicy, ConversationKey, Decision, Member, NewWorkItem, Priority, Project, WorkChange,
    WorkEvent, WorkItem, WorkStatus, Workspace, WorkspaceError, WorkspaceMode,
};
use serde_json::{Value, json};

use crate::memory::{quote, reindex, truncate, write_atomic};
use crate::paths;

/// Items in one workspace, at most.
pub(crate) const MAX_ITEMS: usize = 2000;
/// Longest title, in characters.
const MAX_TITLE_CHARS: usize = 200;
/// Longest description, in characters.
const MAX_DESCRIPTION_CHARS: usize = 8000;
/// History lines kept per item; older ones are dropped.
const MAX_HISTORY: usize = 200;
/// Subtasks nest this deep at most (an item, its subtasks).
const MAX_DEPTH: usize = 2;
/// Assignees and labels per item, at most.
const MAX_NAMES: usize = 10;

fn backend(e: impl std::error::Error + Send + Sync + 'static) -> WorkspaceError {
    WorkspaceError::Backend(Box::new(e))
}

fn invalid(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::Invalid(message.into())
}

/// A fresh short id: `prefix-` and six characters without look-alikes.
pub(crate) fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    let bytes = rand::random::<[u8; 6]>();
    let tail: String = bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
        .collect();
    format!("{prefix}-{tail}")
}

/// The folder of the workspace of `room`.
pub(crate) fn folder(room: &ConversationKey) -> String {
    paths::in_area("workspaces", &paths::room_dir(&room.channel, &room.room))
}

/// Workspaces and their items in one bundle. Writes are serialized by the caller.
#[derive(Debug, Clone)]
pub(crate) struct Workspaces {
    root: PathBuf,
    tz: TimeZone,
}

fn time(t: Timestamp) -> String {
    t.to_string()
}

fn parse_time(v: Option<&Value>) -> Option<Timestamp> {
    v.and_then(Value::as_str).and_then(|s| s.parse().ok())
}

fn workspace_json(w: &Workspace) -> Value {
    json!({
        "id": w.id,
        "name": w.name,
        "room": w.room.to_string(),
        "state": w.state.as_str(),
        "mode": w.mode.as_str(),
        "apply": w.apply.as_str(),
        "trial_until": w.trial_until.map(time),
        "reminders": w.reminders,
        "morning": w.morning,
        "admins": w.admins,
        "projects": w.projects.iter().map(|p| json!({"key": p.key, "name": p.name, "own_room": p.own_room})).collect::<Vec<_>>(),
        "members": w.members.iter().map(|m| json!({"account": m.account, "name": m.name})).collect::<Vec<_>>(),
        "enabled_by": w.enabled_by,
        "created": time(w.created),
        "updated": time(w.updated),
        "last_morning": w.last_morning.map(|d| d.to_string()),
    })
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn pairs(v: Option<&Value>, a: &str, b: &str) -> Vec<(String, String)> {
    v.and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|x| {
                    Some((
                        x.get(a)?.as_str()?.to_string(),
                        x.get(b)?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_workspace(v: &Value) -> Option<Workspace> {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    Some(Workspace {
        id: s("id")?.to_string(),
        name: s("name").unwrap_or_default().to_string(),
        room: s("room")?.parse().ok()?,
        state: s("state")?.parse().ok()?,
        mode: s("mode")
            .and_then(|m| m.parse().ok())
            .unwrap_or(WorkspaceMode::Mention),
        apply: s("apply")
            .and_then(|m| m.parse().ok())
            .unwrap_or(ApplyPolicy::Suggest),
        trial_until: parse_time(v.get("trial_until")),
        reminders: v.get("reminders").and_then(Value::as_bool).unwrap_or(true),
        morning: s("morning").map(str::to_string),
        admins: strings(v.get("admins")),
        projects: v
            .get("projects")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|p| {
                        Some(Project {
                            key: p.get("key")?.as_str()?.to_string(),
                            name: p.get("name")?.as_str()?.to_string(),
                            own_room: p.get("own_room").and_then(Value::as_bool).unwrap_or(true),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        members: pairs(v.get("members"), "account", "name")
            .into_iter()
            .map(|(account, name)| Member { account, name })
            .collect(),
        enabled_by: s("enabled_by").unwrap_or_default().to_string(),
        created: parse_time(v.get("created")).unwrap_or(Timestamp::UNIX_EPOCH),
        updated: parse_time(v.get("updated")).unwrap_or(Timestamp::UNIX_EPOCH),
        last_morning: s("last_morning").and_then(|d| d.parse().ok()),
    })
}

/// A list as a YAML flow sequence of quoted strings.
fn list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|i| quote(i)).collect();
    format!("[{}]", quoted.join(", "))
}

/// Trims, drops empties and duplicates, and bounds a list of names.
fn names(raw: Vec<String>, what: &str) -> Result<Vec<String>, WorkspaceError> {
    let mut out: Vec<String> = Vec::new();
    for name in raw {
        let name = name.trim().trim_start_matches('@').trim().to_string();
        if name.is_empty() || out.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            continue;
        }
        if name.chars().count() > 80 {
            return Err(invalid(format!("a {what} is longer than 80 characters")));
        }
        out.push(name);
    }
    if out.len() > MAX_NAMES {
        return Err(invalid(format!("at most {MAX_NAMES} {what}s")));
    }
    Ok(out)
}

fn check_text(title: &str, description: &str) -> Result<(), WorkspaceError> {
    if title.trim().is_empty() {
        return Err(invalid("the item needs a title"));
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(invalid(format!(
            "the title is longer than {MAX_TITLE_CHARS} characters"
        )));
    }
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(invalid(format!(
            "the description is longer than {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(())
}

/// A history line kept on one line.
fn one_line(text: &str) -> String {
    truncate(text, 300)
}

impl Workspaces {
    pub(crate) fn new(root: &Path, tz: TimeZone) -> Self {
        Self {
            root: root.to_path_buf(),
            tz,
        }
    }

    fn record_path(&self, room: &ConversationKey) -> PathBuf {
        self.root.join(folder(room)).join("workspace.json")
    }

    /// Every workspace in the bundle.
    pub(crate) fn all(&self) -> Vec<Workspace> {
        let base = self.root.join("workspaces/rooms");
        let mut out = Vec::new();
        let Ok(channels) = std::fs::read_dir(&base) else {
            return out;
        };
        for channel in channels.filter_map(Result::ok) {
            let Ok(rooms) = std::fs::read_dir(channel.path()) else {
                continue;
            };
            for room in rooms.filter_map(Result::ok) {
                let path = room.path().join("workspace.json");
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                match serde_json::from_str::<Value>(&text)
                    .ok()
                    .as_ref()
                    .and_then(parse_workspace)
                {
                    // A record copied into another room's folder is not that room's.
                    Some(w) if self.record_path(&w.room) == path => out.push(w),
                    _ => tracing::warn!(path = %path.display(), "unreadable workspace record"),
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        out
    }

    /// Writes a workspace's record.
    pub(crate) fn save(&self, w: &Workspace) -> Result<(), WorkspaceError> {
        if w.room.thread.is_some() {
            return Err(invalid("a workspace is a whole group, not a thread"));
        }
        if w.name.trim().is_empty() || w.name.chars().count() > 80 {
            return Err(invalid("a workspace name has 1 to 80 characters"));
        }
        let path = self.record_path(&w.room);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(backend)?;
        }
        let text = serde_json::to_string_pretty(&workspace_json(w)).map_err(backend)?;
        write_atomic(&path, &(text + "\n")).map_err(backend)?;
        self.ensure_ignored()
    }

    /// Keeps `workspace.json` out of the knowledge index (it is a record, not a document).
    fn ensure_ignored(&self) -> Result<(), WorkspaceError> {
        let path = self.root.join(okbase::core::IGNORE_FILE);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let line = "workspaces/**/workspace.json";
        if text.lines().any(|l| l.trim() == line) {
            return Ok(());
        }
        let mut text = text.trim_end().to_string();
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
        text.push('\n');
        write_atomic(&path, &text).map_err(backend)
    }

    fn items_dir(w: &Workspace) -> String {
        format!("{}/items", folder(&w.room))
    }

    fn render(&self, w: &Workspace, item: &WorkItem) -> String {
        let tz = &self.tz;
        let day = item.updated.to_zoned(tz.clone()).strftime("%Y-%m-%d");
        let mut about = vec![item.status.as_str().to_string()];
        if !item.assignees.is_empty() {
            about.push(item.assignees.join(", "));
        }
        if let Some(due) = item.due {
            about.push(format!("due {due}"));
        }
        let description = truncate(&format!("{} ({})", item.title, about.join(", ")), 160);
        let mut doc = String::new();
        let _ = writeln!(doc, "---");
        let _ = writeln!(doc, "type: WorkItem");
        let _ = writeln!(doc, "title: {}", quote(&item.title));
        let _ = writeln!(doc, "description: {}", quote(&description));
        let _ = writeln!(doc, "tags: [task]");
        let _ = writeln!(doc, "lang: {}", crate::memory::language(&item.title));
        let _ = writeln!(doc, "status: stable");
        let _ = writeln!(doc, "updated: {day}");
        let _ = writeln!(doc, "id: {}", item.id);
        let _ = writeln!(doc, "workspace: {}", w.id);
        let _ = writeln!(doc, "state: {}", item.status.as_str());
        if let Some(p) = item.progress {
            let _ = writeln!(doc, "progress: {p}");
        }
        let _ = writeln!(doc, "priority: {}", item.priority.as_str());
        let _ = writeln!(doc, "assignees: {}", list(&item.assignees));
        if let Some(due) = item.due {
            let _ = writeln!(doc, "due: \"{due}\"");
        }
        if let Some(starts) = item.starts {
            let _ = writeln!(doc, "starts: {}", quote(&time(starts)));
        }
        if let Some(parent) = &item.parent {
            let _ = writeln!(doc, "parent: {}", quote(parent));
        }
        if let Some(project) = &item.project {
            let _ = writeln!(doc, "project: {}", quote(project));
        }
        let _ = writeln!(doc, "labels: {}", list(&item.labels));
        if let Some(spec) = &item.spec {
            let _ = writeln!(doc, "spec: {}", quote(spec));
        }
        let _ = writeln!(doc, "author: {}", quote(&item.author));
        let _ = writeln!(doc, "created: {}", quote(&time(item.created)));
        let _ = writeln!(doc, "changed: {}", quote(&time(item.updated)));
        let _ = writeln!(doc, "generated: {{by: okbot, at: \"{day}\"}}");
        let _ = writeln!(doc, "---\n\n# {}\n", item.title);
        if !item.description.trim().is_empty() {
            let _ = writeln!(doc, "{}\n", item.description.trim());
        }
        let _ = writeln!(doc, "## History\n");
        for e in &item.history {
            let _ = writeln!(
                doc,
                "- {} · {} · {}",
                time(e.at),
                one_line(&e.by),
                one_line(&e.text)
            );
        }
        doc
    }

    fn read(path: &Path) -> Option<WorkItem> {
        let text = std::fs::read_to_string(path).ok()?;
        let (fm, body) = okbase::core::Frontmatter::split(&text);
        if fm.get_str("type") != Some("WorkItem") {
            return None;
        }
        let stem = path.file_stem()?.to_string_lossy().into_owned();
        let title = fm.get_str("title").unwrap_or(&stem).to_string();
        let body = body.trim_start();
        let body = body.strip_prefix(&format!("# {title}")).unwrap_or(body);
        let (description, history) = match body.split_once("\n## History") {
            Some((d, h)) => (d, h),
            None => (body, ""),
        };
        let history = history
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .filter_map(|l| {
                let mut parts = l.splitn(3, " · ");
                Some(WorkEvent {
                    at: parts.next()?.parse().ok()?,
                    by: parts.next()?.to_string(),
                    text: parts.next()?.to_string(),
                })
            })
            .collect();
        let get = |k: &str| fm.get_str(k).map(str::to_string);
        Some(WorkItem {
            id: stem,
            title,
            description: description.trim().to_string(),
            status: fm.get_str("state")?.parse().ok()?,
            progress: fm
                .get("progress")
                .and_then(Value::as_u64)
                .and_then(|p| u8::try_from(p.min(100)).ok()),
            priority: fm
                .get_str("priority")
                .and_then(|p| p.parse().ok())
                .unwrap_or(Priority::Normal),
            assignees: strings(fm.get("assignees")),
            due: fm.get_str("due").and_then(|d| d.parse::<Date>().ok()),
            starts: parse_time(fm.get("starts")),
            parent: get("parent"),
            project: get("project"),
            labels: strings(fm.get("labels")),
            spec: get("spec"),
            author: get("author").unwrap_or_default(),
            created: parse_time(fm.get("created")).unwrap_or(Timestamp::UNIX_EPOCH),
            updated: parse_time(fm.get("changed")).unwrap_or(Timestamp::UNIX_EPOCH),
            history,
        })
    }

    /// The workspace's items, newest change first.
    pub(crate) fn items(&self, w: &Workspace) -> Vec<WorkItem> {
        let Ok(entries) = std::fs::read_dir(self.root.join(Self::items_dir(w))) else {
            return Vec::new();
        };
        let mut out: Vec<WorkItem> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md"))
            .filter(|p| p.file_name().is_some_and(|n| n != "index.md"))
            .filter_map(|p| Self::read(&p))
            .collect();
        out.sort_by_key(|i| std::cmp::Reverse(i.updated));
        out
    }

    fn write(&self, w: &Workspace, item: &WorkItem) -> Result<(), WorkspaceError> {
        let dir = Self::items_dir(w);
        std::fs::create_dir_all(self.root.join(&dir)).map_err(backend)?;
        write_atomic(
            &self.root.join(format!("{dir}/{}.md", item.id)),
            &self.render(w, item),
        )
        .map_err(backend)?;
        reindex(&self.root, &dir).map_err(backend)?;
        crate::areas::ensure(&self.root, &crate::areas::WORKSPACES).map_err(backend)
    }

    fn find(&self, w: &Workspace, id: &str) -> Result<WorkItem, WorkspaceError> {
        let id = id.trim().trim_start_matches('#');
        self.items(w)
            .into_iter()
            .find(|i| i.id == id)
            .ok_or_else(|| WorkspaceError::NotFound(format!("no item `{id}` in this workspace")))
    }

    /// Checks a parent: an item of this workspace that is not itself a subtask too deep.
    fn check_parent(
        w: &Workspace,
        items: &[WorkItem],
        parent: &str,
    ) -> Result<String, WorkspaceError> {
        let parent = parent.trim().trim_start_matches('#');
        let mut depth = 1;
        let mut at = items
            .iter()
            .find(|i| i.id == parent)
            .ok_or_else(|| WorkspaceError::NotFound(format!("no item `{parent}` in {}", w.name)))?;
        while let Some(up) = &at.parent {
            depth += 1;
            at = match items.iter().find(|i| &i.id == up) {
                Some(i) => i,
                None => break,
            };
        }
        if depth >= MAX_DEPTH {
            return Err(invalid(
                "subtasks cannot have subtasks of their own; add it to the parent item instead",
            ));
        }
        Ok(parent.to_string())
    }

    fn check_project(w: &Workspace, project: &str) -> Result<String, WorkspaceError> {
        w.project(project).map(|p| p.key.clone()).ok_or_else(|| {
            let known: Vec<&str> = w.projects.iter().map(|p| p.name.as_str()).collect();
            invalid(format!(
                "no project `{project}` in {}; known: {}",
                w.name,
                if known.is_empty() {
                    "none yet (projects are the group's threads)".to_string()
                } else {
                    known.join(", ")
                }
            ))
        })
    }

    /// Makes an item.
    pub(crate) fn create(
        &self,
        w: &Workspace,
        by: &str,
        new: NewWorkItem,
        now: Timestamp,
    ) -> Result<WorkItem, WorkspaceError> {
        check_text(&new.title, &new.description)?;
        let items = self.items(w);
        if items.len() >= MAX_ITEMS {
            return Err(invalid(format!(
                "this workspace already has {MAX_ITEMS} items; delete old ones first"
            )));
        }
        let parent = new
            .parent
            .as_deref()
            .map(|p| Self::check_parent(w, &items, p))
            .transpose()?;
        // A subtask lives in its parent's project unless told otherwise.
        let project = match (&new.project, &parent) {
            (Some(p), _) => Some(Self::check_project(w, p)?),
            (None, Some(parent)) => items
                .iter()
                .find(|i| &i.id == parent)
                .and_then(|i| i.project.clone()),
            (None, None) => None,
        };
        let mut id = new_id("w");
        while items.iter().any(|i| i.id == id) {
            id = new_id("w");
        }
        let item = WorkItem {
            id,
            title: new.title.trim().to_string(),
            description: new.description.trim().to_string(),
            status: new.status.unwrap_or(WorkStatus::Todo),
            progress: None,
            priority: new.priority.unwrap_or(Priority::Normal),
            assignees: names(new.assignees, "assignee")?,
            due: new.due,
            starts: new.starts,
            parent,
            project,
            labels: names(new.labels, "label")?,
            spec: None,
            author: by.to_string(),
            created: now,
            updated: now,
            history: vec![WorkEvent {
                at: now,
                by: by.to_string(),
                text: "created".into(),
            }],
        };
        self.write(w, &item)?;
        Ok(item)
    }

    /// Changes an item and records what changed in its history.
    #[allow(clippy::too_many_lines, reason = "one step per field, each recorded")]
    pub(crate) fn update(
        &self,
        w: &Workspace,
        id: &str,
        by: &str,
        change: WorkChange,
        now: Timestamp,
    ) -> Result<WorkItem, WorkspaceError> {
        if change.is_empty() {
            return Err(invalid("nothing to change"));
        }
        let mut item = self.find(w, id)?;
        let mut what: Vec<String> = Vec::new();
        if let Some(title) = change.title {
            let title = title.trim().to_string();
            if title != item.title {
                what.push(format!("title → {title}"));
                item.title = title;
            }
        }
        if let Some(description) = change.description {
            item.description = description.trim().to_string();
            what.push("description changed".into());
        }
        if let Some(status) = change.status
            && status != item.status
        {
            what.push(format!("status {} → {}", item.status, status));
            item.status = status;
            if status == WorkStatus::Done {
                item.progress = Some(100);
            }
        }
        if let Some(progress) = change.progress {
            let progress = progress.map(|p| p.min(100));
            if progress != item.progress {
                what.push(match progress {
                    Some(p) => format!("progress {p}%"),
                    None => "progress cleared".into(),
                });
                item.progress = progress;
            }
        }
        if let Some(priority) = change.priority
            && priority != item.priority
        {
            what.push(format!("priority {priority}"));
            item.priority = priority;
        }
        if let Some(assignees) = change.assignees {
            let assignees = names(assignees, "assignee")?;
            if assignees != item.assignees {
                what.push(if assignees.is_empty() {
                    "unassigned".into()
                } else {
                    format!("assigned to {}", assignees.join(", "))
                });
                item.assignees = assignees;
            }
        }
        if let Some(due) = change.due
            && due != item.due
        {
            what.push(match due {
                Some(d) => format!("due {d}"),
                None => "no due date".into(),
            });
            item.due = due;
        }
        if let Some(starts) = change.starts
            && starts != item.starts
        {
            what.push(match starts {
                Some(t) => format!(
                    "starts {}",
                    t.to_zoned(self.tz.clone()).strftime("%Y-%m-%d %H:%M")
                ),
                None => "no start time".into(),
            });
            item.starts = starts;
        }
        if let Some(project) = change.project {
            let project = project
                .as_deref()
                .map(|p| Self::check_project(w, p))
                .transpose()?;
            if project != item.project {
                what.push("moved to another project".into());
                item.project = project;
            }
        }
        if let Some(labels) = change.labels {
            item.labels = names(labels, "label")?;
            what.push("labels changed".into());
        }
        if let Some(spec) = change.spec {
            what.push(match &spec {
                Some(s) => format!("spec {s}"),
                None => "spec unlinked".into(),
            });
            item.spec = spec;
        }
        if let Some(comment) = change.comment.filter(|c| !c.trim().is_empty()) {
            what.push(format!("“{}”", comment.trim()));
        }
        check_text(&item.title, &item.description)?;
        if what.is_empty() {
            return Ok(item);
        }
        item.updated = now;
        item.history.push(WorkEvent {
            at: now,
            by: by.to_string(),
            text: what.join("; "),
        });
        let excess = item.history.len().saturating_sub(MAX_HISTORY);
        item.history.drain(..excess);
        self.write(w, &item)?;
        Ok(item)
    }

    fn decisions_dir(w: &Workspace) -> String {
        format!("{}/decisions", folder(&w.room))
    }

    /// The workspace's decisions, oldest first.
    pub(crate) fn decisions(&self, w: &Workspace) -> Vec<Decision> {
        let Ok(entries) = std::fs::read_dir(self.root.join(Self::decisions_dir(w))) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "md"))
            .filter(|p| p.file_name().is_some_and(|n| n != "index.md"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines().filter_map(|l| l.strip_prefix("- ")) {
                let mut parts = line.splitn(4, " · ");
                let (Some(at), Some(by), Some(project), Some(text)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let Ok(at) = at.parse() else { continue };
                out.push(Decision {
                    at,
                    by: by.to_string(),
                    project: (project != "-").then(|| project.trim_start_matches('#').to_string()),
                    text: text.to_string(),
                });
            }
        }
        out
    }

    /// Appends a decision to its month's file.
    pub(crate) fn add_decision(&self, w: &Workspace, d: &Decision) -> Result<(), WorkspaceError> {
        let text = one_line(&d.text);
        if text.is_empty() {
            return Err(invalid("a decision needs a text"));
        }
        let dir = Self::decisions_dir(w);
        std::fs::create_dir_all(self.root.join(&dir)).map_err(backend)?;
        let month = d.at.to_zoned(self.tz.clone()).strftime("%Y-%m").to_string();
        let path = self.root.join(format!("{dir}/{month}.md"));
        let mut doc = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            format!(
                "---\ntype: Decisions\ntitle: {}\ndescription: {}\ntags: [task]\nlang: en\n\
                 status: stable\nupdated: {month}-01\nworkspace: {}\n\
                 generated: {{by: okbot, at: \"{month}-01\"}}\n---\n\n# Decisions, {month}\n\n",
                quote(&format!("Decisions of {} in {month}", w.name)),
                quote(&format!("What the group {} agreed on in {month}.", w.name)),
                w.id
            )
        });
        let project = d
            .project
            .as_deref()
            .map_or_else(|| "-".to_string(), |p| format!("#{p}"));
        let _ = writeln!(
            doc,
            "- {} · {} · {project} · {text}",
            time(d.at),
            one_line(&d.by)
        );
        write_atomic(&path, &doc).map_err(backend)?;
        reindex(&self.root, &dir).map_err(backend)
    }

    /// Deletes an item and its subtasks.
    pub(crate) fn delete(&self, w: &Workspace, id: &str) -> Result<WorkItem, WorkspaceError> {
        let item = self.find(w, id)?;
        let dir = Self::items_dir(w);
        let children: Vec<String> = self
            .items(w)
            .into_iter()
            .filter(|i| i.parent.as_deref() == Some(item.id.as_str()))
            .map(|i| i.id)
            .collect();
        for gone in children.iter().chain(std::iter::once(&item.id)) {
            let path = self.root.join(format!("{dir}/{gone}.md"));
            if path.exists() {
                std::fs::remove_file(&path).map_err(backend)?;
            }
        }
        reindex(&self.root, &dir).map_err(backend)?;
        Ok(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okbot_core::WorkspaceState;

    fn setup() -> (tempfile::TempDir, Workspaces, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        crate::write_default_bundle(dir.path()).unwrap();
        let s = Workspaces::new(dir.path(), TimeZone::UTC);
        let room: ConversationKey = "discord:main|g1|c1|-".parse().unwrap();
        let w = Workspace {
            id: "ws-2345ab".into(),
            name: "ABC team".into(),
            room,
            state: WorkspaceState::Active,
            mode: WorkspaceMode::Mention,
            apply: ApplyPolicy::Auto,
            trial_until: Some(Timestamp::from_second(1000).unwrap()),
            reminders: true,
            morning: Some("08:30".into()),
            admins: vec!["discord:main/u9".into()],
            projects: vec![Project {
                key: "t1".into(),
                name: "Website".into(),
                own_room: true,
            }],
            members: vec![Member {
                account: "discord:main/u1".into(),
                name: "An".into(),
            }],
            enabled_by: "discord:main/u1".into(),
            created: Timestamp::UNIX_EPOCH,
            updated: Timestamp::UNIX_EPOCH,
            last_morning: Some("2026-12-01".parse().unwrap()),
        };
        s.save(&w).unwrap();
        (dir, s, w)
    }

    #[test]
    fn records_round_trip_and_stay_out_of_the_index() {
        let (dir, s, w) = setup();
        assert_eq!(s.all(), vec![w.clone()]);
        let ignore = std::fs::read_to_string(dir.path().join(".okbaseignore")).unwrap();
        assert!(ignore.contains("workspaces/**/workspace.json"), "{ignore}");
        // A record copied into another room's folder is not trusted.
        let other = dir.path().join("workspaces/rooms/discord-main/c2");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::copy(
            dir.path().join(folder(&w.room)).join("workspace.json"),
            other.join("workspace.json"),
        )
        .unwrap();
        assert_eq!(s.all().len(), 1);
    }

    #[test]
    fn items_keep_their_fields_and_history() {
        let (_dir, s, w) = setup();
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let item = s
            .create(
                &w,
                "An",
                NewWorkItem {
                    title: "Báo giá cho ABC".into(),
                    description: "Include hosting.".into(),
                    assignees: vec!["@Minh".into(), "minh".into()],
                    due: Some("2027-01-15".parse().unwrap()),
                    project: Some("#website".into()),
                    labels: vec!["sales".into()],
                    ..NewWorkItem::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(item.assignees, vec!["Minh"]);
        assert_eq!(item.project.as_deref(), Some("t1"));
        let sub = s
            .create(
                &w,
                "An",
                NewWorkItem {
                    title: "Hỏi giá hosting".into(),
                    parent: Some(item.id.clone()),
                    ..NewWorkItem::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(
            sub.project.as_deref(),
            Some("t1"),
            "a subtask joins its parent's project"
        );
        let deeper = s.create(
            &w,
            "An",
            NewWorkItem {
                title: "Too deep".into(),
                parent: Some(sub.id.clone()),
                ..NewWorkItem::default()
            },
            now,
        );
        assert!(matches!(deeper, Err(WorkspaceError::Invalid(_))));
        let later = now
            .checked_add(jiff::SignedDuration::from_secs(60))
            .unwrap();
        let changed = s
            .update(
                &w,
                &item.id,
                "Minh",
                WorkChange {
                    status: Some(WorkStatus::Doing),
                    progress: Some(Some(60)),
                    comment: Some("waiting for the hosting price".into()),
                    ..WorkChange::default()
                },
                later,
            )
            .unwrap();
        let read = s.find(&w, &item.id).unwrap();
        assert_eq!(read, changed);
        assert_eq!(read.description, "Include hosting.");
        assert_eq!(read.history.len(), 2);
        assert!(
            read.history[1].text.contains("status todo → doing")
                && read.history[1].text.contains("progress 60%"),
            "{:?}",
            read.history
        );
        assert_eq!(s.items(&w)[0].id, item.id, "newest change first");
        s.delete(&w, &item.id).unwrap();
        assert!(s.items(&w).is_empty(), "subtasks go with their parent");
    }

    #[test]
    fn decisions_are_kept_by_month() {
        let (_dir, s, w) = setup();
        let at = |t: i64| Timestamp::from_second(t).unwrap();
        for (t, text) in [
            (1_800_000_000, "Use supplier B"),
            (1_803_000_000, "Ship on Friday"),
        ] {
            s.add_decision(
                &w,
                &Decision {
                    at: at(t),
                    by: "An".into(),
                    project: Some("t1".into()),
                    text: text.into(),
                },
            )
            .unwrap();
        }
        let all = s.decisions(&w);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].text, "Use supplier B");
        assert_eq!(all[1].project.as_deref(), Some("t1"));
    }

    #[test]
    fn unknown_projects_and_parents_are_refused() {
        let (_dir, s, w) = setup();
        let now = Timestamp::UNIX_EPOCH;
        let new = |project: Option<&str>, parent: Option<&str>| NewWorkItem {
            title: "x".into(),
            project: project.map(str::to_string),
            parent: parent.map(str::to_string),
            ..NewWorkItem::default()
        };
        assert!(s.create(&w, "An", new(Some("nope"), None), now).is_err());
        assert!(
            s.create(&w, "An", new(None, Some("w-zzzzzz")), now)
                .is_err()
        );
    }
}
