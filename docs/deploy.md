# Running okbot on a VPS

## 1. Install

```sh
curl -fsSL https://raw.githubusercontent.com/tidusvn05/okbot/main/install.sh | sh
```

The installer checks the archive against the release's `SHA256SUMS` and puts `okbot` in
`~/.local/bin`. Before the first release, build from source: `cargo install --locked --git
https://github.com/tidusvn05/okbot okbot`.

To upgrade, run the installer again, then `okbot restart --all`: a running bot keeps the old binary
until it restarts.

Install and log in to at least one agent CLI that can restrict its tools: Claude Code
(`claude`, then log in) or Codex (`codex login`). `okbot doctor` checks both.

## 2. Create a bot

A bot is a directory. Choose one and follow the wizard:

```sh
okbot new shop /srv/bots/shop
```

It detects the agent CLIs, asks for the platform (Zalo: paste the bot token; it goes to `.env`),
writes `okbot.toml` and the default knowledge in `kb/`, and registers the bot. Put your own
knowledge in `kb/knowledge/` and check it with `okbot kb lint shop`.

```sh
okbot doctor shop          # everything green?
okbot chat                 # in /srv/bots/shop: try the bot in the terminal
```

## 3. Run it as a service

```sh
okbot start shop           # systemd user unit okbot-shop.service, restarts on failure
okbot status shop
okbot logs shop -f
okbot restart shop         # after editing okbot.toml or kb/persona
okbot reload shop          # access lists only (admins, allow_users, [people], [roles])
                           # after an upgrade, restart first: reload refuses an older running bot
okbot stop shop
```

`okbot start` asks systemd to keep user services running after logout
(`loginctl enable-linger`); if that needs root, it prints the command to run once. As root, okbot
installs a system unit instead. Without systemd (containers), run `okbot run` under your own
supervisor, or use the Docker image (see the `Dockerfile`).

## 4. More platforms, personal assistants

A bot can serve several platforms at once, with one knowledge bundle:

```sh
okbot channel add discord --bot me      # asks for the token, saves it to .env
okbot channel list --bot me
okbot channel remove slack:me --bot me
okbot restart me
```

**Personal assistant.** Choose the `personal` profile when the bot is only for you
(`okbot new me --profile personal`, or `okbot profile personal --bot me` for an existing bot). It
then answers only your paired accounts, and all of them share one profile and memory
(`kb/memory/people/owner/`), whatever platforms you add later. Pair each account once:

```sh
okbot pair me          # prints `/pair 483921`, valid 10 minutes, single use
```

Send that line to the bot in a direct message on Zalo, Discord, … Everyone else gets "This is a
private assistant". `okbot pair me --list` shows your accounts and `--remove <account>` unpairs one.
`okbot chat` in the bot's directory is always you (its `:as` users are not: see
[platforms/console.md](platforms/console.md)). Notes the bot saved for an account before it
was paired stay visible.

**Team bots** keep one memory per account. When a team member uses several platforms, the operator
can still link their accounts: `okbot people link ana zalo:shop/<id> discord:shop/<id>` (ids from
`/whoami`).

## 5. Many bots on one machine

Repeat `okbot new <name> <dir>` per bot; `okbot list` shows them all. Each bot is its own
process, with its own token, knowledge, history and service.

| Shared resource | Default | To separate |
|---|---|---|
| Agent CLI login and quota | the user's login, shared by all bots | `[agent] home = "agent-home"` in a bot's `okbot.toml`, then log in once with `HOME=/srv/bots/shop/agent-home claude` |
| Agent processes at once | `[agent] max_concurrent` per bot | a machine-wide cap in `~/.config/okbot/config.toml`: `[limits]` `max_agents = 4` |
| HTTP port | the wizard picks a free one from 8787 | only bots with webhook delivery need one |

## 6. Webhooks behind a reverse proxy

Webhook delivery, apps, teams and OAuth callbacks need a public HTTPS URL that reaches the bot's
`[http] listen` address. `okbot http setup --bot <bot> --url https://bot.example.com` writes
`[http]` and a Caddy (or `--proxy nginx`) file that forwards only the paths the bot's features need
(`okbot http routes` lists them), then prints the sudo commands to install it. `okbot http check`
tests each path through the public URL. Several bots can share one host, each under a path
(`--url https://bots.example.com/shop`): the proxy removes the path, each bot gets its own part of
the site and the host's site includes them all (`okbot-guide` pack, `deploy.md`). By hand, with
Caddy:

```
bot.example.com {
    reverse_proxy /zalo/shop 127.0.0.1:8787
    reverse_proxy /zalo/cafe 127.0.0.1:8788
}
```

`okbot doctor shop --test-webhook` asks Zalo to call the URL (Zalo rate-limits this check).
