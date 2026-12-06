---
type: Guide
title: Running on a VPS
description: Running bots as services, several bots on one machine, webhooks behind a reverse proxy, containers, backups and upgrades.
tags: [onboarding]
lang: en
status: stable
updated: 2026-12-06
aliases: [triển khai, deploy, vps, server, systemd, docker, reverse proxy, caddy, nginx, cloudflare tunnel, nhiều bot, backup, nâng cấp]
generated: {by: okbot-guide-pack, at: "2026-10-23"}
---

# Running on a VPS

## Services

```sh
okbot new shop /srv/bots/shop
okbot start shop          # systemd user unit okbot-shop.service; restarts on failure and at boot
okbot status shop
okbot logs shop -f
okbot restart shop
okbot stop shop
okbot list                # every bot on this machine
```

`okbot start` enables lingering so user services survive logout; if that needs root it prints the
command. As root, okbot installs a system unit. Without systemd, run `okbot run` under your own
supervisor, or use the image `ghcr.io/tidusvn05/okbot`.

## Several bots on one machine

Each bot is its own directory and process, with its own tokens, knowledge and history.

| Shared | Default | To separate |
|---|---|---|
| Agent CLI login and quota | the user's login | `[agent] home = "agent-home"`, then `HOME=<bot>/agent-home claude` once |
| Agent processes | `[agent] max_concurrent` per bot | machine-wide `[limits] max_agents` in `~/.config/okbot/config.toml` |
| HTTP port | the wizard picks a free one from 8787 | only bots with webhooks, OAuth callbacks, notify or automation webhooks need one |

## Webhooks and public URLs

Apps, webhook delivery (Zalo, Telegram, Google Chat HTTP), teams and `/connect` for people on other
machines need a public HTTPS URL that reaches `[http] listen`. `okbot http` sets it up step by step:

```sh
okbot http routes --bot shop      # the paths this bot's features need, and those that stay local
okbot http setup --bot shop --url https://bot.example.com
okbot http check --bot shop       # after DNS, the proxy and a restart
```

`setup` picks a free port on 127.0.0.1 (one no other bot here uses), writes `[http] listen` and
`public_url` (it asks first; `--yes` does not), and writes a proxy file into the bot's directory
that forwards only those paths and answers 404 to the rest: `proxy.caddy`, or `proxy.nginx.conf`
with `--proxy nginx`. `--tls-cert` and `--tls-key` name a certificate, such as a Cloudflare origin
certificate. It never runs sudo: it prints the commands that install the file and reload the
proxy, then the restart (with the okbot its service runs, when that is another one) and
`okbot http check`.

Several bots on one machine can share one host name, each under its own path:

```sh
okbot http setup --bot shop --url https://bots.example.com/shop
okbot http setup --bot cafe --url https://bots.example.com/cafe
```

`public_url` then holds the path, and the proxy removes it before the bot sees the request: links,
cookies and OAuth callbacks follow it, while webhook channels keep their own full `public_url`
(`https://bots.example.com/shop/zalo/main`). Each bot gets its own part of the site
(`/etc/caddy/okbot/<host>/<bot>.caddy`, or `/etc/nginx/okbot/<host>/<bot>.conf`); the site of the
host, written once as `proxy-site.caddy`, includes them all. When the host already has a site (the
host of another web application), put the printed `import` (or `include`) line into that site
instead. `setup` refuses a URL that another bot here already uses, or the whole host while another
bot uses a path of it. Bots on one host share a browser origin; their apps still run in sandboxed
frames.

`check` asks for each public path through the public URL and on the local port; the answers must
match. It also fails when `/healthz`, `/metrics`, `/interact` or `/notify` answer from outside.
Run `setup` again after turning on a feature that needs another path (a webhook, OAuth, a team).

Use a Cloudflare Tunnel when the machine has no public IP. Keep `/notify` and `/automation` on
loopback when the callers are local.

## Monitoring

`okbot doctor` checks everything; `/healthz` and Prometheus `/metrics` are on the HTTP port. Logs
are structured and secrets are redacted.

## Backups

Back up the whole bot directory: `okbot.toml`, `.env`, `kb/` (or its git remote) and `state/`.
`state/secrets.key` and the database go together: without the key, people must reconnect their
services.

If the bot directory is inside a git repository (for example next to the knowledge base), keep
`state/` out of it: set `state_dir` to a path outside the repository. `state/` is gitignored, so
`git clean -fdx` deletes history, pairing and keys. `okbot doctor` warns about this.

## Upgrades

Install the new version the same way, then `okbot restart <bot>`. After an upgrade, run `okbot kb
upgrade` to add new default files, and `okbot kb pack add okbot-guide` to refresh this guide.
