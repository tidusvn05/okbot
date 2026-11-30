//! `okbot workspace`: the groups whose work the bot tracks (ADR 0022), from the terminal.
//! Turning one on posts a notice in the group, so that happens in chat (`/workspace enable`).

use std::fmt::Write as _;

use anyhow::{Context, bail};
use okbot_core::{ApplyPolicy, WorkItem, Workspace, WorkspaceState, WorkspaceStore as _};
use serde_json::{Value, json};

/// `okbot workspace` subcommands.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum WorkspaceCommand {
    /// List the workspaces with their state, mode and open items.
    List {
        /// Bot name; default: the bot in the current directory.
        name: Option<String>,
        /// Print a JSON array (for scripts; the text output may change).
        #[arg(long)]
        json: bool,
    },
    /// Show one workspace and its open items.
    Show {
        /// Workspace id (`ws-…`) or name.
        workspace: String,
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
        /// Every item, also done and dropped ones.
        #[arg(long)]
        all: bool,
        /// Print the workspace and its items as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stop reading, changing and sending anything in a workspace until resumed.
    Pause {
        /// Workspace id or name.
        workspace: String,
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
    },
    /// Make a paused or turned-off workspace active again.
    Resume {
        /// Workspace id or name.
        workspace: String,
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
    },
    /// Turn a workspace off; its items stay readable.
    Off {
        /// Workspace id or name.
        workspace: String,
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
    },
    /// Change settings: `apply=suggest|auto|log`, `reminders=on|off`, `morning=08:30|off`,
    /// `name=…`.
    Set {
        /// Workspace id or name.
        workspace: String,
        /// `key=value` pairs.
        #[arg(required = true)]
        settings: Vec<String>,
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
    },
}

impl WorkspaceCommand {
    /// Whether errors should be reported as JSON.
    pub(crate) fn json(&self) -> bool {
        match self {
            Self::List { json, .. } | Self::Show { json, .. } => *json,
            _ => false,
        }
    }
}

fn workspace_json(w: &Workspace, items: &[WorkItem]) -> Value {
    json!({
        "id": w.id,
        "name": w.name,
        "room": w.room.to_string(),
        "state": w.state.as_str(),
        "mode": w.mode.as_str(),
        "apply": w.apply.as_str(),
        "trial_until": w.trial_until.map(|t| t.to_string()),
        "reminders": w.reminders,
        "morning": w.morning,
        "admins": w.admins,
        "projects": w.projects.iter().map(|p| json!({"key": p.key, "name": p.name})).collect::<Vec<_>>(),
        "members": w.members.iter().map(|m| json!({"account": m.account, "name": m.name})).collect::<Vec<_>>(),
        "open": items.iter().filter(|i| i.status.is_open()).count(),
        "items": items.len(),
    })
}

fn item_json(i: &WorkItem) -> Value {
    json!({
        "id": i.id,
        "title": i.title,
        "status": i.status.as_str(),
        "progress": i.progress,
        "priority": i.priority.as_str(),
        "assignees": i.assignees,
        "due": i.due.map(|d| d.to_string()),
        "parent": i.parent,
        "project": i.project,
        "labels": i.labels,
        "updated": i.updated.to_string(),
    })
}

fn pick(all: Vec<Workspace>, wanted: &str) -> anyhow::Result<Workspace> {
    let wanted = wanted.trim();
    let by_id = all.iter().position(|w| w.id == wanted);
    let index = by_id
        .or_else(|| all.iter().position(|w| w.name.eq_ignore_ascii_case(wanted)))
        .with_context(|| format!("no workspace `{wanted}`; `okbot workspace list` shows them"))?;
    Ok(all
        .into_iter()
        .nth(index)
        .expect("the index was just found"))
}

fn apply_text(w: &Workspace, now: jiff::Timestamp) -> String {
    match w.trial_until {
        Some(until) if now < until && w.apply == ApplyPolicy::Auto => {
            format!("suggest until {}, then auto", until.strftime("%Y-%m-%d"))
        }
        _ => w.apply.to_string(),
    }
}

fn set(w: &mut Workspace, settings: &[String]) -> anyhow::Result<()> {
    for setting in settings {
        let (key, value) = setting
            .split_once('=')
            .with_context(|| format!("`{setting}`: write key=value"))?;
        match key {
            "apply" => {
                w.apply = value.parse().map_err(anyhow::Error::msg)?;
                w.trial_until = None;
            }
            "reminders" => {
                w.reminders = match value {
                    "on" => true,
                    "off" => false,
                    _ => bail!("reminders: on or off"),
                };
            }
            "morning" => {
                w.morning = if value == "off" {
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
                        .with_context(|| format!("`{value}`: a time like 08:30, or off"))?;
                    Some(t.strftime("%H:%M").to_string())
                };
            }
            "name" => {
                let name = value.trim();
                if name.is_empty() || name.chars().count() > 80 {
                    bail!("a name has 1 to 80 characters");
                }
                w.name = name.to_string();
            }
            other => bail!(
                "unknown setting `{other}`: apply, reminders, morning or name (admins and mode \
                 are set in chat)"
            ),
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines, reason = "one arm per subcommand")]
pub(crate) async fn run(command: WorkspaceCommand) -> anyhow::Result<()> {
    let now = jiff::Timestamp::now();
    match command {
        WorkspaceCommand::List { name, json } => {
            let (_, k) = crate::memory::open(name.as_deref()).await?;
            let all = k.workspaces().await?;
            let mut rows = Vec::new();
            for w in &all {
                rows.push((w, k.items(w).await?));
            }
            if json {
                let list: Vec<Value> = rows.iter().map(|(w, i)| workspace_json(w, i)).collect();
                println!("{}", Value::Array(list));
                return Ok(());
            }
            if rows.is_empty() {
                println!(
                    "no workspaces; an admin turns one on in chat: `/workspace enable <room \
                     address>` in a direct chat with the bot"
                );
            }
            for (w, items) in rows {
                let open = items.iter().filter(|i| i.status.is_open()).count();
                println!(
                    "{}  {}  [{}, {} mode, {}] {open} open\n    room:{}",
                    w.id,
                    w.name,
                    w.state,
                    w.mode,
                    apply_text(w, now),
                    w.room
                );
            }
            Ok(())
        }
        WorkspaceCommand::Show {
            workspace,
            bot,
            all,
            json,
        } => {
            let (_, k) = crate::memory::open(bot.as_deref()).await?;
            let w = pick(k.workspaces().await?, &workspace)?;
            let items = k.items(&w).await?;
            let shown: Vec<&WorkItem> =
                items.iter().filter(|i| all || i.status.is_open()).collect();
            if json {
                let mut out = workspace_json(&w, &items);
                out["items"] = shown.iter().map(|i| item_json(i)).collect();
                println!("{out}");
                return Ok(());
            }
            println!(
                "{}  {}  [{}, {} mode, {}]",
                w.id,
                w.name,
                w.state,
                w.mode,
                apply_text(&w, now)
            );
            println!("    room:{}", w.room);
            let projects: Vec<&str> = w.projects.iter().map(|p| p.name.as_str()).collect();
            let members: Vec<&str> = w.members.iter().map(|m| m.name.as_str()).collect();
            println!("    projects: {}", projects.join(", "));
            println!("    members: {}", members.join(", "));
            if shown.is_empty() {
                println!("no items");
            }
            for i in shown {
                let mut row = format!("  {}  [{}] {}", i.id, i.status, i.title);
                if !i.assignees.is_empty() {
                    let _ = write!(row, "  @{}", i.assignees.join(", @"));
                }
                if let Some(due) = i.due {
                    let _ = write!(row, "  due {due}");
                }
                if let Some(parent) = &i.parent {
                    let _ = write!(row, "  (subtask of {parent})");
                }
                println!("{row}");
            }
            Ok(())
        }
        WorkspaceCommand::Pause { workspace, bot } => {
            change(bot, &workspace, now, |w| {
                w.state = WorkspaceState::Paused;
                Ok(())
            })
            .await
        }
        WorkspaceCommand::Resume { workspace, bot } => {
            change(bot, &workspace, now, |w| {
                w.state = WorkspaceState::Active;
                Ok(())
            })
            .await
        }
        WorkspaceCommand::Off { workspace, bot } => {
            change(bot, &workspace, now, |w| {
                w.state = WorkspaceState::Off;
                Ok(())
            })
            .await
        }
        WorkspaceCommand::Set {
            workspace,
            settings,
            bot,
        } => change(bot, &workspace, now, |w| set(w, &settings)).await,
    }
}

async fn change(
    bot: Option<String>,
    workspace: &str,
    now: jiff::Timestamp,
    what: impl FnOnce(&mut Workspace) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let (_, k) = crate::memory::open(bot.as_deref()).await?;
    let mut w = pick(k.workspaces().await?, workspace)?;
    what(&mut w)?;
    w.updated = now;
    k.save_workspace(&w).await?;
    println!(
        "{}  {}  [{}, {} mode, {}]",
        w.id,
        w.name,
        w.state,
        w.mode,
        apply_text(&w, now)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_and_end_the_trial() {
        let mut w = Workspace {
            id: "ws-1".into(),
            name: "x".into(),
            room: "discord:main|g|c|-".parse().unwrap(),
            state: WorkspaceState::Active,
            mode: okbot_core::WorkspaceMode::Mention,
            apply: ApplyPolicy::Auto,
            trial_until: Some(jiff::Timestamp::MAX),
            reminders: true,
            morning: None,
            admins: Vec::new(),
            projects: Vec::new(),
            members: Vec::new(),
            enabled_by: String::new(),
            created: jiff::Timestamp::UNIX_EPOCH,
            updated: jiff::Timestamp::UNIX_EPOCH,
            last_morning: None,
        };
        set(
            &mut w,
            &[
                "apply=auto".into(),
                "morning=8:05".into(),
                "reminders=off".into(),
            ],
        )
        .unwrap();
        assert_eq!(w.trial_until, None, "an admin's choice ends the trial");
        assert_eq!(w.morning.as_deref(), Some("08:05"));
        assert!(!w.reminders);
        assert!(set(&mut w, &["mode=always".into()]).is_err());
    }
}
