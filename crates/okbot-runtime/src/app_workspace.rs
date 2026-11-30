//! Workspaces in apps (ADR 0022): the `workspace.get` and `work.*` App API methods. An app sees
//! the workspace of the group (or thread) it was opened from, and nothing else.

use axum::http::StatusCode;
use okbot_core::{
    AppPermission, NewWorkItem, WorkChange, WorkItem, Workspace, WorkspaceError, WorkspaceState,
};
use serde_json::{Value, json};

use crate::app_api::{ApiError, Call};

/// The permission a method of this module needs; `None` for methods it does not have.
pub(crate) fn permission_of(method: &str) -> Option<AppPermission> {
    Some(match method {
        "workspace.get" | "workspace.decisions" | "work.list" | "work.get" => {
            AppPermission::WorkspaceRead
        }
        "work.create" | "work.update" | "work.delete" => AppPermission::WorkspaceWrite,
        _ => return None,
    })
}

/// Whether a method of this module changes data.
pub(crate) fn writes(method: &str) -> bool {
    matches!(method, "work.create" | "work.update" | "work.delete")
}

fn error(call: &Call<'_>, error: WorkspaceError) -> ApiError {
    match error {
        WorkspaceError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, "not_found", m),
        WorkspaceError::Backend(error) => {
            tracing::error!(%error, "a workspace call failed");
            ApiError::internal(call.shared)
        }
        other => ApiError::invalid(other.to_string()),
    }
}

/// The workspace the app was opened in.
async fn workspace(call: &Call<'_>) -> Result<Workspace, ApiError> {
    if call.shared.workspaces.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "workspaces are not enabled for this bot",
        ));
    }
    if call.context.direct {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no_workspace",
            "open this app from a workspace group (send /board there)",
        ));
    }
    crate::workspace::find(call.shared, &call.context.conversation)
        .await
        .map(|(w, _)| w)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "no_workspace",
                "this group is not a workspace",
            )
        })
}

/// The name the signed-in person has in `w`.
fn name_in(call: &Call<'_>, w: &Workspace) -> String {
    let account = call.account();
    w.members.iter().find(|m| m.account == account).map_or_else(
        || call.session.user.display_name.clone(),
        |m| m.name.clone(),
    )
}

async fn may_manage(call: &Call<'_>, w: &Workspace) -> bool {
    call.shared.is_admin(&call.admitted.event).await || w.admins.contains(&call.account())
}

fn item_json(
    w: &Workspace,
    item: &WorkItem,
    me: &str,
    history: bool,
    tz: &jiff::tz::TimeZone,
) -> Value {
    let project = item
        .project
        .as_deref()
        .and_then(|p| w.projects.iter().find(|x| x.key == p));
    let mut out = json!({
        "id": item.id,
        "title": item.title,
        "description": item.description,
        "status": item.status.as_str(),
        "progress": item.progress,
        "priority": item.priority.as_str(),
        "assignees": item.assignees,
        "due": item.due.map(|d| d.to_string()),
        "starts": item.starts.map(|t| t.to_zoned(tz.clone()).strftime("%Y-%m-%dT%H:%M").to_string()),
        "parent": item.parent,
        "project": item.project,
        "project_name": project.map(|p| p.name.clone()),
        "labels": item.labels,
        "spec": item.spec,
        "author": item.author,
        "mine": item.assignees.iter().any(|a| a.eq_ignore_ascii_case(me)),
        "created": item.created.to_string(),
        "updated": item.updated.to_string(),
    });
    if history {
        out["history"] = item
            .history
            .iter()
            .map(|e| json!({"at": e.at.to_string(), "by": e.by, "text": e.text}))
            .collect();
    }
    out
}

fn date(value: &str) -> Result<jiff::civil::Date, ApiError> {
    value
        .trim()
        .parse()
        .map_err(|_| ApiError::invalid(format!("`{value}` is not a date (YYYY-MM-DD)")))
}

/// A `datetime-local` value (`2026-12-04T15:00`) in the bot's time zone.
fn start_time(call: &Call<'_>, value: &str) -> Result<jiff::Timestamp, ApiError> {
    let civil: jiff::civil::DateTime = value
        .trim()
        .parse()
        .map_err(|_| ApiError::invalid(format!("`{value}` is not a time (YYYY-MM-DDTHH:MM)")))?;
    civil
        .to_zoned(call.shared.config.time_zone())
        .map(|z| z.timestamp())
        .map_err(|e| ApiError::invalid(e.to_string()))
}

fn names(call: &Call<'_>, key: &str) -> Result<Option<Vec<String>>, ApiError> {
    match call.params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => Ok(Some(
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        )),
        Some(_) => Err(ApiError::invalid(format!("`{key}` is a list of names"))),
    }
}

fn parse<T: std::str::FromStr<Err = String>>(
    call: &Call<'_>,
    key: &str,
) -> Result<Option<T>, ApiError> {
    call.str(key)
        .map(str::parse)
        .transpose()
        .map_err(ApiError::invalid)
}

/// A field that may be cleared: absent keeps it, `null` or `""` clears it.
#[allow(
    clippy::option_option,
    reason = "keep, clear or set, as in `WorkChange`"
)]
fn clearable(call: &Call<'_>, key: &str) -> Option<Option<String>> {
    match call.params.get(key) {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        ),
    }
}

/// Runs a `workspace.*` or `work.*` method.
#[allow(clippy::too_many_lines, reason = "one arm per method, each short")]
pub(crate) async fn run(call: &Call<'_>, method: &str) -> Result<Value, ApiError> {
    let w = workspace(call).await?;
    let Some(store) = call.shared.workspaces.clone() else {
        return Err(ApiError::internal(call.shared));
    };
    let me = name_in(call, &w);
    let tz = call.shared.config.time_zone();
    if writes(method) && w.state != WorkspaceState::Active {
        return Err(ApiError::forbidden(format!(
            "this workspace is {}; an admin resumes it with /workspace resume",
            w.state
        )));
    }
    match method {
        "workspace.get" => {
            let here = w
                .place_of(&call.context.conversation)
                .flatten()
                .map(|p| p.key.clone());
            let now = call.shared.clock.now();
            Ok(json!({
                "id": w.id,
                "name": w.name,
                "state": w.state.as_str(),
                "mode": w.mode.as_str(),
                "apply": w.apply_at(now).as_str(),
                "projects": w.projects.iter().map(|p| json!({"key": p.key, "name": p.name})).collect::<Vec<_>>(),
                "members": w.members.iter().map(|m| m.name.clone()).collect::<Vec<_>>(),
                "here": here,
                "me": me,
                "admin": may_manage(call, &w).await,
                "today": now.to_zoned(tz.clone()).date().to_string(),
            }))
        }
        "workspace.decisions" => {
            let decisions = store.decisions(&w).await.map_err(|e| error(call, e))?;
            let list: Vec<Value> = decisions
                .iter()
                .rev()
                .map(|d| {
                    json!({
                        "at": d.at.to_string(),
                        "by": d.by,
                        "text": d.text,
                        "project": d.project,
                        "project_name": d.project.as_deref().and_then(|p| w.projects.iter().find(|x| x.key == p)).map(|p| p.name.clone()),
                    })
                })
                .collect();
            Ok(json!({ "items": list }))
        }
        "work.list" => {
            let items = store.items(&w).await.map_err(|e| error(call, e))?;
            Ok(json!({
                "items": items.iter().map(|i| item_json(&w, i, &me, false, &tz)).collect::<Vec<_>>(),
            }))
        }
        "work.get" => {
            let id = call.required("id")?;
            let items = store.items(&w).await.map_err(|e| error(call, e))?;
            let item = items.iter().find(|i| i.id == id).ok_or_else(|| {
                ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such item here")
            })?;
            let mut out = item_json(&w, item, &me, true, &tz);
            out["subtasks"] = items
                .iter()
                .filter(|i| i.parent.as_deref() == Some(item.id.as_str()))
                .map(|i| item_json(&w, i, &me, false, &tz))
                .collect();
            Ok(out)
        }
        "work.create" => {
            let new = NewWorkItem {
                title: call.required("title")?.to_string(),
                description: call.str("description").unwrap_or_default().to_string(),
                status: parse(call, "status")?,
                priority: parse(call, "priority")?,
                assignees: names(call, "assignees")?.unwrap_or_default(),
                due: call.str("due").map(date).transpose()?,
                starts: call
                    .str("starts")
                    .map(|t| start_time(call, t))
                    .transpose()?,
                parent: call.str("parent").map(str::to_string),
                project: call.str("project").map(str::to_string),
                labels: names(call, "labels")?.unwrap_or_default(),
            };
            let item = store
                .create_item(&w, &me, new)
                .await
                .map_err(|e| error(call, e))?;
            Ok(item_json(&w, &item, &me, true, &tz))
        }
        "work.update" => {
            let id = call.required("id")?;
            let progress = match call.params.get("progress") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(v) => Some(Some(
                    v.as_u64()
                        .and_then(|p| u8::try_from(p.min(100)).ok())
                        .ok_or_else(|| ApiError::invalid("progress is 0 to 100"))?,
                )),
            };
            let change = WorkChange {
                title: call.str("title").map(str::to_string),
                description: call
                    .params
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                status: parse(call, "status")?,
                progress,
                priority: parse(call, "priority")?,
                assignees: names(call, "assignees")?,
                due: clearable(call, "due")
                    .map(|d| d.as_deref().map(date).transpose())
                    .transpose()?,
                starts: clearable(call, "starts")
                    .map(|t| t.as_deref().map(|t| start_time(call, t)).transpose())
                    .transpose()?,
                project: clearable(call, "project"),
                labels: names(call, "labels")?,
                spec: clearable(call, "spec"),
                comment: call.str("comment").map(str::to_string),
            };
            let item = store
                .update_item(&w, id, &me, change)
                .await
                .map_err(|e| error(call, e))?;
            Ok(item_json(&w, &item, &me, true, &tz))
        }
        "work.delete" => {
            let id = call.required("id")?;
            let items = store.items(&w).await.map_err(|e| error(call, e))?;
            let item = items.iter().find(|i| i.id == id).ok_or_else(|| {
                ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such item here")
            })?;
            if item.author != me && !may_manage(call, &w).await {
                return Err(ApiError::forbidden(
                    "only its author or a workspace admin deletes an item; set it to dropped",
                ));
            }
            let item = store
                .delete_item(&w, id, &me)
                .await
                .map_err(|e| error(call, e))?;
            Ok(json!({"deleted": item.id}))
        }
        other => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_method",
            format!("no method `{other}`"),
        )),
    }
}
