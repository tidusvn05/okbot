//! The agent's work-item tools on the `bot` server (ADR 0022), offered only in an active
//! workspace: a group the bot tracks, or one of its threads.

use std::fmt::Write as _;

use jiff::civil::Date;
use okbot_core::{
    NewWorkItem, Priority, Requester, WorkChange, WorkItem, WorkStatus, Workspace, WorkspaceState,
    WorkspaceStore as _,
};
use rmcp::model::Tool;
use serde_json::{Map, Value, json};

use crate::Knowledge;
use crate::bot_mcp::{str_arg, tool};

/// Items `work_list` returns at most.
const MAX_LISTED: usize = 60;

/// What the `bot` server's instructions say about workspaces.
pub(crate) const INSTRUCTIONS: &str = "- work_list / work_get / work_create / work_update: only in a \
workspace (a group whose work the bot tracks; its threads are projects). Use them, not task_add, for \
the group's work: tasks and subtasks with status (todo, doing, blocked, review, done, dropped), \
progress, assignees (members' names), due dates and priority. Create an item only when someone asks \
or clearly agrees on one; check work_list first so nothing is added twice. Due dates are \
YYYY-MM-DD in the workspace's time zone. A meeting is an item with `starts` (its assignees attend). \
decision_add records what the group agreed on. Answer with the items' ids and one line each.";

/// The workspace tools' definitions.
pub(crate) fn tools() -> Vec<Tool> {
    let status: Vec<&str> = WorkStatus::ALL.iter().map(|s| s.as_str()).collect();
    let priority: Vec<&str> = Priority::ALL.iter().map(|s| s.as_str()).collect();
    vec![
        tool(
            "work_list",
            "List this workspace's work items (open ones unless `status` says otherwise), with ids, status, assignees and due dates.",
            json!({
                "type": "object",
                "properties": {
                    "status": {"type": "string", "description": "open (default), all, or one status."},
                    "assignee": {"type": "string", "description": "A member's name."},
                    "project": {"type": "string", "description": "A project (thread) name; `here` for this thread."},
                    "query": {"type": "string", "description": "Words in the title."}
                }
            }),
        ),
        tool(
            "work_get",
            "Read one work item with its description, subtasks and history.",
            json!({
                "type": "object",
                "properties": {"id": {"type": "string", "description": "`w-…`"}},
                "required": ["id"]
            }),
        ),
        tool(
            "work_create",
            "Add a work item (or a subtask with `parent`) to this workspace. In a thread it joins that thread's project.",
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "Short, in the group's language."},
                    "description": {"type": "string"},
                    "assignees": {"type": "array", "items": {"type": "string"}, "description": "Members' names."},
                    "due": {"type": "string", "description": "YYYY-MM-DD."},
                    "starts": {"type": "string", "description": "For a meeting: YYYY-MM-DD HH:MM; its assignees attend. The bot drafts its agenda the day before and reminds them an hour before."},
                    "priority": {"type": "string", "enum": priority},
                    "status": {"type": "string", "enum": status},
                    "parent": {"type": "string", "description": "The item (`w-…`) this is a subtask of."},
                    "project": {"type": "string", "description": "A project (thread) name, to file it elsewhere than here."},
                    "labels": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["title"]
            }),
        ),
        tool(
            "work_update",
            "Change a work item: status, progress, assignees, due date, title, description, priority, labels, spec; or add a comment.",
            json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "status": {"type": "string", "enum": status},
                    "progress": {"type": "integer", "minimum": 0, "maximum": 100},
                    "assignees": {"type": "array", "items": {"type": "string"}, "description": "The whole new list."},
                    "due": {"type": "string", "description": "YYYY-MM-DD, or empty to clear."},
                    "starts": {"type": "string", "description": "A meeting's YYYY-MM-DD HH:MM, or empty to clear."},
                    "title": {"type": "string"},
                    "description": {"type": "string"},
                    "priority": {"type": "string", "enum": priority},
                    "labels": {"type": "array", "items": {"type": "string"}},
                    "spec": {"type": "string", "description": "An artifact id (`a-…`) with the item's spec, or empty to unlink."},
                    "comment": {"type": "string", "description": "A note for the history."}
                },
                "required": ["id"]
            }),
        ),
        tool(
            "decision_add",
            "Record something the group agreed on (one line), for the workspace's decision log and meeting agendas.",
            json!({
                "type": "object",
                "properties": {"text": {"type": "string", "description": "What was decided, in the group's language."}},
                "required": ["text"]
            }),
        ),
    ]
}

/// The active workspace `who` writes in, if any.
pub(crate) async fn active(k: &Knowledge, who: &Requester) -> Option<Workspace> {
    if who.personal {
        return None;
    }
    k.workspace_of(&who.conversation)
        .await
        .ok()
        .flatten()
        .filter(|w| w.state == WorkspaceState::Active)
}

fn strings(args: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

fn date(value: &str) -> Result<Date, String> {
    value
        .trim()
        .parse::<Date>()
        .map_err(|_| format!("`{value}` is not a date; write YYYY-MM-DD"))
}

/// `YYYY-MM-DD HH:MM` in the bot's time zone.
fn start_time(k: &Knowledge, value: &str) -> Result<jiff::Timestamp, String> {
    let value = value.trim().replace('T', " ");
    let civil: jiff::civil::DateTime = value
        .parse()
        .map_err(|_| format!("`{value}` is not a time; write YYYY-MM-DD HH:MM"))?;
    civil
        .to_zoned(k.timezone().clone())
        .map(|z| z.timestamp())
        .map_err(|e| e.to_string())
}

fn parsed<T: std::str::FromStr<Err = String>>(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<T>, String> {
    str_arg(args, key).map(str::parse).transpose()
}

/// One line about an item.
pub(crate) fn line(w: &Workspace, item: &WorkItem) -> String {
    let mut parts = vec![format!("{} [{}]", item.id, item.status)];
    if let Some(p) = item.progress.filter(|p| *p > 0 && *p < 100) {
        parts.push(format!("{p}%"));
    }
    parts.push(item.title.clone());
    if !item.assignees.is_empty() {
        parts.push(format!("@{}", item.assignees.join(", @")));
    }
    if let Some(due) = item.due {
        parts.push(format!("due {due}"));
    }
    if let Some(starts) = item.starts {
        parts.push(format!("🗓 meeting {starts}"));
    }
    if item.priority != Priority::Normal {
        parts.push(item.priority.to_string());
    }
    if let Some(project) = item
        .project
        .as_deref()
        .and_then(|p| w.projects.iter().find(|x| x.key == p))
    {
        parts.push(format!("#{}", project.name));
    }
    if let Some(parent) = &item.parent {
        parts.push(format!("subtask of {parent}"));
    }
    parts.join(" · ")
}

/// Runs a workspace tool for `who`.
#[allow(clippy::too_many_lines, reason = "one arm per tool, each short")]
pub(crate) async fn call(
    k: &Knowledge,
    who: &Requester,
    name: &str,
    args: &Map<String, Value>,
) -> Result<String, String> {
    let w = active(k, who).await.ok_or(
        "this chat is not an active workspace; for the group's own to-dos use task_add with \
         scope room",
    )?;
    let here = w
        .place_of(&who.conversation)
        .flatten()
        .map(|p| p.key.clone());
    let by = who.user.display_name.clone();
    match name {
        "work_list" => {
            let items = k.items(&w).await.map_err(|e| e.to_string())?;
            let status = str_arg(args, "status").unwrap_or("open");
            let status: Option<WorkStatus> = match status {
                "open" | "all" => None,
                other => Some(other.parse()?),
            };
            let assignee = str_arg(args, "assignee").map(|a| a.trim_start_matches('@'));
            let project = match str_arg(args, "project") {
                None => None,
                Some("here") => Some(here.clone()),
                Some(p) => Some(Some(
                    w.project(p)
                        .map(|p| p.key.clone())
                        .ok_or_else(|| format!("no project `{p}`"))?,
                )),
            };
            let words: Vec<String> = str_arg(args, "query")
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_lowercase)
                .collect();
            let open_only = str_arg(args, "status").is_none_or(|s| s == "open");
            let shown: Vec<String> = items
                .iter()
                .filter(|i| !open_only || i.status.is_open())
                .filter(|i| status.is_none_or(|s| i.status == s))
                .filter(|i| {
                    assignee.is_none_or(|a| i.assignees.iter().any(|x| x.eq_ignore_ascii_case(a)))
                })
                .filter(|i| project.as_ref().is_none_or(|p| &i.project == p))
                .filter(|i| {
                    let t = i.title.to_lowercase();
                    words.iter().all(|w| t.contains(w.as_str()))
                })
                .take(MAX_LISTED)
                .map(|i| format!("- {}", line(&w, i)))
                .collect();
            if shown.is_empty() {
                return Ok(format!("No matching items in {}.", w.name));
            }
            Ok(format!("{} ({}):\n{}", w.name, w.id, shown.join("\n")))
        }
        "work_get" => {
            let id = str_arg(args, "id").unwrap_or_default().trim();
            let items = k.items(&w).await.map_err(|e| e.to_string())?;
            let item = items
                .iter()
                .find(|i| i.id == id)
                .ok_or_else(|| format!("no item `{id}` in {}", w.name))?;
            let mut text = line(&w, item);
            if !item.description.is_empty() {
                text.push_str("\n\n");
                text.push_str(&item.description);
            }
            let subtasks: Vec<String> = items
                .iter()
                .filter(|i| i.parent.as_deref() == Some(item.id.as_str()))
                .map(|i| format!("- {}", line(&w, i)))
                .collect();
            if !subtasks.is_empty() {
                text.push_str("\n\nSubtasks:\n");
                text.push_str(&subtasks.join("\n"));
            }
            if let Some(spec) = &item.spec {
                let _ = write!(text, "\n\nSpec: {spec} (artifact_get)");
            }
            text.push_str("\n\nHistory:\n");
            for e in item.history.iter().rev().take(15).rev() {
                let _ = writeln!(text, "- {} {}: {}", e.at, e.by, e.text);
            }
            Ok(text)
        }
        "work_create" => {
            let new = NewWorkItem {
                title: str_arg(args, "title").unwrap_or_default().to_string(),
                description: str_arg(args, "description").unwrap_or_default().to_string(),
                status: parsed(args, "status")?,
                priority: parsed(args, "priority")?,
                assignees: strings(args, "assignees").unwrap_or_default(),
                due: str_arg(args, "due")
                    .filter(|d| !d.trim().is_empty())
                    .map(date)
                    .transpose()?,
                starts: str_arg(args, "starts")
                    .filter(|d| !d.trim().is_empty())
                    .map(|d| start_time(k, d))
                    .transpose()?,
                parent: str_arg(args, "parent").map(str::to_string),
                project: str_arg(args, "project").map(str::to_string).or_else(|| {
                    // In a thread, an item without a parent joins that thread's project.
                    str_arg(args, "parent")
                        .is_none()
                        .then(|| here.clone())
                        .flatten()
                }),
                labels: strings(args, "labels").unwrap_or_default(),
            };
            let item = k
                .create_item(&w, &by, new)
                .await
                .map_err(|e| e.to_string())?;
            Ok(format!("Added {}", line(&w, &item)))
        }
        "work_update" => {
            let id = str_arg(args, "id").unwrap_or_default();
            let optional = |key: &str| {
                str_arg(args, key).map(|v| {
                    let v = v.trim();
                    (!v.is_empty()).then(|| v.to_string())
                })
            };
            let change = WorkChange {
                title: str_arg(args, "title").map(str::to_string),
                description: str_arg(args, "description").map(str::to_string),
                status: parsed(args, "status")?,
                progress: args
                    .get("progress")
                    .and_then(Value::as_u64)
                    .map(|p| u8::try_from(p.min(100)).ok()),
                priority: parsed(args, "priority")?,
                assignees: strings(args, "assignees"),
                due: optional("due")
                    .map(|d| d.as_deref().map(date).transpose())
                    .transpose()?,
                starts: optional("starts")
                    .map(|d| d.as_deref().map(|d| start_time(k, d)).transpose())
                    .transpose()?,
                project: None,
                labels: strings(args, "labels"),
                spec: optional("spec"),
                comment: str_arg(args, "comment").map(str::to_string),
            };
            let item = k
                .update_item(&w, id, &by, change)
                .await
                .map_err(|e| e.to_string())?;
            Ok(format!("Updated {}", line(&w, &item)))
        }
        "decision_add" => {
            let text = str_arg(args, "text").unwrap_or_default().trim().to_string();
            k.add_decision(
                &w,
                okbot_core::Decision {
                    at: jiff::Timestamp::now(),
                    by,
                    project: here,
                    text: text.clone(),
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(format!("Recorded the decision: {text}"))
        }
        other => Err(format!("unknown tool {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okbot_core::{ApplyPolicy, ConversationKey, Project, UserRef, WorkspaceMode};

    fn args(value: Value) -> Map<String, Value> {
        let Value::Object(map) = value else {
            unreachable!("test arguments are objects")
        };
        map
    }

    fn who(room: &str, personal: bool) -> Requester {
        Requester {
            conversation: ConversationKey {
                channel: "discord:main".parse().unwrap(),
                space: Some("g1".into()),
                room: room.into(),
                thread: None,
            },
            user: UserRef {
                id: "u1".into(),
                display_name: "An".into(),
                is_bot: false,
            },
            internal: false,
            person: None,
            personal,
        }
    }

    async fn open() -> (tempfile::TempDir, Knowledge) {
        let dir = tempfile::tempdir().unwrap();
        crate::write_default_bundle(dir.path()).unwrap();
        let k = Knowledge::open(crate::KnowledgeOptions::new(dir.path())).unwrap();
        let w = Workspace {
            id: "ws-2345ab".into(),
            name: "ABC".into(),
            room: who("c1", false).conversation,
            state: WorkspaceState::Active,
            mode: WorkspaceMode::Mention,
            apply: ApplyPolicy::Suggest,
            trial_until: None,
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
            created: jiff::Timestamp::UNIX_EPOCH,
            updated: jiff::Timestamp::UNIX_EPOCH,
            last_morning: None,
        };
        k.save_workspace(&w).await.unwrap();
        (dir, k)
    }

    #[tokio::test]
    async fn items_made_in_a_thread_join_its_project() {
        let (_dir, k) = open().await;
        let thread = who("t1", false);
        let made = call(
            &k,
            &thread,
            "work_create",
            &args(json!({"title": "Send the quote", "assignees": ["Minh"], "due": "2027-01-08"})),
        )
        .await
        .unwrap();
        assert!(
            made.contains("#Website") && made.contains("@Minh"),
            "{made}"
        );
        let id = made.split_whitespace().nth(1).unwrap().to_string();
        let changed = call(
            &k,
            &who("c1", false),
            "work_update",
            &args(json!({"id": id, "status": "doing", "progress": 50, "due": ""})),
        )
        .await
        .unwrap();
        assert!(
            changed.contains("[doing]") && changed.contains("50%"),
            "{changed}"
        );
        assert!(
            !changed.contains("due"),
            "the due date was cleared: {changed}"
        );
        let mine = call(
            &k,
            &thread,
            "work_list",
            &args(json!({"assignee": "@minh"})),
        )
        .await
        .unwrap();
        assert!(mine.contains("Send the quote"), "{mine}");
        let none = call(&k, &thread, "work_list", &args(json!({"status": "done"})))
            .await
            .unwrap();
        assert!(none.starts_with("No matching items"), "{none}");
        let bad = call(
            &k,
            &thread,
            "work_create",
            &args(json!({"title": "x", "due": "Friday"})),
        )
        .await
        .unwrap_err();
        assert!(bad.contains("YYYY-MM-DD"), "{bad}");
    }

    #[tokio::test]
    async fn other_rooms_and_paused_workspaces_have_no_items() {
        let (_dir, k) = open().await;
        let elsewhere = call(&k, &who("c2", false), "work_list", &args(json!({}))).await;
        assert!(elsewhere.unwrap_err().contains("not an active workspace"));
        let direct = call(&k, &who("c1", true), "work_list", &args(json!({}))).await;
        assert!(direct.is_err(), "a personal chat is never a workspace");
        let mut w = k.workspaces().await.unwrap().remove(0);
        w.state = WorkspaceState::Paused;
        k.save_workspace(&w).await.unwrap();
        let paused = call(
            &k,
            &who("c1", false),
            "work_create",
            &args(json!({"title": "x"})),
        )
        .await;
        assert!(paused.is_err());
    }
}
