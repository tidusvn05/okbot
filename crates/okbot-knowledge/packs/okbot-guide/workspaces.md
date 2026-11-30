---
type: Guide
title: Group workspaces
description: Tracking a team group's tasks, subtasks, status, progress and due dates, with one project per thread, the /board summary and the Workspace app.
tags: [onboarding]
lang: en
status: stable
updated: 2026-11-30
aliases: [workspace, workspaces, board, /board, /workspace, project, dự án, công việc nhóm, quản lý công việc, task board, kanban, subtask, việc con, tiến độ, progress, assignee, giao việc]
generated: {by: okbot-guide-pack, at: "2026-11-30"}
---

# Group workspaces

A **workspace** is a group chat whose work the bot tracks: tasks and subtasks with a status
(`todo`, `doing`, `blocked`, `review`, `done`, `dropped`), progress in percent, assignees, a due
date, a priority and labels. Each thread of the group is a **project**: items made in a thread
belong to it. On Discord a thread or a forum post becomes a project the first time someone writes
there.

## Turning one on

An admin of the bot (`[bot] admins`) does it in a **direct chat** with the bot, never from the
group itself:

1. In the group, send `/whoami` and copy its `room:` address (admins see it).
2. In the direct chat: `/workspace enable room:<address> name="ABC team"`.

The bot posts a notice in the group and answers with the workspace's id (`ws-…`). If it cannot
post there (not a member, no permission), the workspace is not turned on.

| Command (direct chat) | |
|---|---|
| `/workspace enable <room address> [name="…"]` | turn it on, or on again |
| `/workspace pause <workspace>`, `/workspace resume <workspace>` | stop everything and keep it; start again |
| `/workspace off <workspace>` | turn it off; items stay readable in the app |
| `/workspace set <workspace> apply=suggest\|auto\|log` | how changes the bot proposes from the conversation are handled |
| `/workspace set <workspace> reminders=on\|off morning=08:30\|off name="…"` | other settings |
| `/workspace set <workspace> admin=+<account>` or `admin=-<account>` | who else may change it (bot admins only) |
| `/workspaces` | every workspace with its state, mode and open items |

`<workspace>` is the id or the name. In the group, `/workspace` says whether it is a workspace.

## Modes

- `mention` (the default): the bot acts when someone mentions it ("@bot Minh sends the quote by
  Friday", "@bot who is late?", "@bot split the website into three steps", "@bot we agreed to use
  supplier B").
- `always`: the bot also reads the messages nobody addressed to it and proposes changes:
  `/workspace mode <workspace> always` in a direct chat, or `enable … mode=always`. The group is
  told first. It needs a platform that delivers every group message: on Discord set
  `message_content = true` under `[channels.discord.<name>]` and turn on the **Message Content**
  intent in the Developer Portal. Zalo and Google Chat deliver mentions only, so they stay in
  `mention` mode.

How `always` stays fast and cheap: chatter ("ok", stickers, greetings) is dropped by fixed rules
without any model; the rest waits per thread and is read in one batch when the thread is quiet
for 2 minutes (30 seconds after a "done" or a mention with a date), by a small model without tools
(`[workspaces] triage_model`), at most every 10 minutes per thread and
`max_triage_runs_per_day` (200) batches per workspace. Answers to people are never delayed by it.
A batch without anything that looks like work is dropped unread.

## Suggest, auto and log

`apply` decides what happens to what the bot finds in `always` mode:

| | |
|---|---|
| `suggest` | each change is posted with **Add** and **Ignore** buttons; nothing changes until someone presses Add |
| `auto` | an assignee's own "done" or progress, notes and clear decisions are applied at once, with an **Undo** button; new items, new assignees and due dates are still suggested |
| `log` | nothing is posted; nothing is applied |

A new workspace suggests for its first 7 days and then switches to `auto`; the admin who turned it
on gets a direct message when that happens. `/workspace set <workspace> apply=auto` (or `suggest`,
`log`) chooses at any time and ends the trial. A change someone made by hand in the last 10
minutes always wins over what the bot read. Buttons work for 48 hours and not after a restart.

## Reminders and meetings

The rule: what concerns one person goes to their direct chat, what concerns several goes to the
group.

- **Morning list** (`morning = 08:30` on working days, in the bot's time zone): each assignee gets
  their items that are overdue, due today, or in progress without news for 3 days, in their direct
  chat with the bot. Someone who never wrote to the bot directly gets only the group summary.
- **Team summary** at the same time in the group: overdue (⚠️ after 2 days), due today, blocked and
  today's meetings, mentioning each person once.
- **Meetings** are items with a start time ("@bot meeting with ABC Thursday 15:00 with Minh and
  Lan"); their assignees attend. The day before, the bot drafts an **agenda** from the project's
  items and recent decisions and saves it as an artifact (`/app artifacts <id>`); an hour before,
  it reminds the attendees in the thread.
- `/workspace set <workspace> reminders=off` stops the morning list and summary; `morning=off`
  too.

## Decisions

"We agreed…" is recorded in the workspace's decision log: by the agent (`decision_add`) when
someone asks, or found by `always` mode. Agendas list recent decisions; the app shows them all.

## In the group

- Mention the bot to add, change, split or list items. In a thread, new items join its project.
- `/board` shows the open items (of this thread's project, in a thread) with the overdue ones
  first, and a button that opens the **Workspace app**. `/board mine` shows only yours.

## The Workspace app

A board with a column per status (drag a card to change it), a list with subtasks under their
item, each item with every field (a meeting's start time too), its subtasks and its history, and
the decisions. It shows only the workspace of
the group it was opened from. A paused or turned-off workspace is read-only there. Only an item's
author or a workspace admin deletes it; others set it to `dropped`.

## In the terminal

`okbot workspace list [--json]`, `okbot workspace show <workspace> [--all] [--json]`,
`okbot workspace pause|resume|off <workspace>`, `okbot workspace set <workspace> apply=auto
reminders=off morning=08:30 name=…`.

## Settings

```toml
[workspaces]
enabled = true                   # false: no workspaces at all
triage_agent = "claude"          # the CLI that reads always workspaces (claude or codex)
triage_model = "haiku"           # a small, fast model for it
max_triage_runs_per_day = 200    # batches per workspace and day
```

`okbot doctor` lists every workspace and warns when an `always` one cannot read its group.

## Where it is stored

`kb/workspaces/rooms/<channel>/<room>/`: `workspace.json` (the record: state, mode, settings,
projects, members), `items/w-….md`, one document per item with its history, and
`decisions/YYYY-MM.md`. Every change is a
commit in the bundle's history. Knowledge search in the group finds its items.

## Good to know

- The bot learns members from who writes in the group; assignees are written by name.
- On a personal bot only the owner is answered, also in a workspace group; use a team bot for a
  team (`okbot profile set team`).
- `workspace`, `workspaces` and `board` are built-in command names.
