# 0022 — Group workspaces: tracked tasks, meetings and docs for a team chat

Status: Accepted (2026-11-30)

## Context
Teams agree on work in group chats, with a thread per project, and nobody keeps the list. okbot
already has room tasks, reminders, apps and artifacts, but room tasks have no status, assignees or
subtasks, the bot reads only messages addressed to it, and it cannot mention people. Reading every
message of a group with the main agent would be slow and expensive. Full design:
[`docs/design-workspaces.md`](../design-workspaces.md).

## Decision
- **A workspace is one group** with tracking turned on; its threads are projects. Its state
  (`active`, `paused`, `off`), mode and settings are a record file (`workspace.json`) next to its
  items. An admin changes them from a direct chat (`/workspace enable <room address>`); never
  from a group message alone.
- **Work lives in files** under `kb/workspaces/rooms/<channel>/<room>/` (items, meetings, decisions,
  notes); specs, agendas and minutes are room artifacts (ADR 0021). `okbot-core` gains a
  `WorkspaceStore` port implemented by `okbot-knowledge`. Visibility is the workspace's `Scope`.
- **Two modes.** `mention` answers asks with workspace tools. `always` captures every message into
  a durable queue, drops chatter with a rule-based prefilter, batches per project, and runs a
  **triage profile** (a small model, no tools) that returns JSON proposals. okbot validates and
  applies, suggests or drops each proposal by a decision table; the model never writes.
  `always` is refused where the platform does not deliver unmentioned messages (Zalo, Google Chat).
- **Budgets** per workspace and per bot bound triage and escalation runs; triage runs yield to
  people's questions.
- **Reminders go to the person's direct chat first**; the group gets one team summary a day, meeting
  reminders and escalations. `ChannelCaps` gains `mentions` so the renderer can mention members.
- **A personal bot admits a workspace group's members to that workspace only.**
- **A built-in `workspace` app** (`workspace:read`, `workspace:write`) shows the board, list, items,
  schedule, docs, suggestions and settings.

## Consequences
- New reserved command names: `workspace`, `workspaces`, `board`.
- `[agent.profiles]` lets a bot run a second agent chain with another model; triage is its first
  user.
- Members are told when a group switches to `always`; captured messages are deleted after triage.
- Google Chat and Zalo workspaces work in `mention` mode only until those platforms deliver more.
