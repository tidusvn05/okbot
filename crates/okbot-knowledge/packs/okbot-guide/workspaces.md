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

New workspaces start in `mention` mode: the bot acts when someone mentions it ("@bot Minh sends
the quote by Friday", "@bot who is late?", "@bot split the website into three steps"). A mode
that reads every message (`always`) is planned; until then `/workspace mode … always` is refused.

`apply` decides what happens to changes the bot will propose from the conversation in `always`
mode: `suggest` (shown with buttons, nothing changes until someone accepts), `auto` (confident,
low-risk changes such as an assignee saying "done" are applied with an Undo; new items, new
assignees and due dates are still suggested) or `log` (nothing posted, proposals wait in the app).
A new workspace suggests for its first 7 days and then switches to `auto`; setting `apply` ends
that trial.

## In the group

- Mention the bot to add, change, split or list items. In a thread, new items join its project.
- `/board` shows the open items (of this thread's project, in a thread) with the overdue ones
  first, and a button that opens the **Workspace app**. `/board mine` shows only yours.

## The Workspace app

A board with a column per status (drag a card to change it), a list with subtasks under their
item, and each item with every field, its subtasks and its history. It shows only the workspace of
the group it was opened from. A paused or turned-off workspace is read-only there. Only an item's
author or a workspace admin deletes it; others set it to `dropped`.

## In the terminal

`okbot workspace list [--json]`, `okbot workspace show <workspace> [--all] [--json]`,
`okbot workspace pause|resume|off <workspace>`, `okbot workspace set <workspace> apply=auto
reminders=off morning=08:30 name=…`.

## Where it is stored

`kb/workspaces/rooms/<channel>/<room>/`: `workspace.json` (the record: state, mode, settings,
projects, members) and `items/w-….md`, one document per item with its history. Every change is a
commit in the bundle's history. Knowledge search in the group finds its items.

## Good to know

- The bot learns members from who writes in the group; assignees are written by name.
- On a personal bot only the owner is answered, also in a workspace group; use a team bot for a
  team (`okbot profile set team`).
- `workspace`, `workspaces` and `board` are built-in command names.
