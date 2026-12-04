//! `okbot http`: the paths a bot must make public, its `[http]` settings and a reverse-proxy
//! file that forwards those paths and nothing else.

use std::fmt::Write as _;
use std::io::IsTerminal;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use okbot_config::{CONFIG_FILE, Config, ConfigEditor, Delivery, GChatDelivery};

use crate::exit::CliError;

/// `okbot http` subcommands.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum HttpCommand {
    /// The paths this bot's features need on the public URL, and those that stay local.
    Routes {
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Set `[http] listen` and `public_url`, write a reverse-proxy file for the public paths and
    /// print the remaining steps.
    Setup(SetupArgs),
    /// Check through the public URL that each public path reaches the running bot and that the
    /// local ones do not.
    Check {
        /// Bot name; default: the bot in the current directory.
        #[arg(long)]
        bot: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

impl HttpCommand {
    pub(crate) fn json(&self) -> bool {
        match self {
            Self::Routes { json, .. } | Self::Check { json, .. } => *json,
            Self::Setup(_) => false,
        }
    }
}

/// The reverse proxy to write a file for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Proxy {
    Caddy,
    Nginx,
}

/// `okbot http setup`.
#[derive(Debug, clap::Args)]
pub(crate) struct SetupArgs {
    /// The public HTTPS address (`https://bot.example.com`); default: the current public_url.
    #[arg(long)]
    url: Option<String>,
    /// Local address to listen on (`127.0.0.1:8792`); default: the current one, or a free port
    /// on 127.0.0.1 that no other bot here uses.
    #[arg(long)]
    listen: Option<String>,
    /// The reverse proxy to write a file for.
    #[arg(long, value_enum, default_value = "caddy")]
    proxy: Proxy,
    /// TLS certificate file the proxy uses (Caddy gets one by itself when this is left out).
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<String>,
    /// TLS key file, with --tls-cert.
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<String>,
    /// Where to write the proxy file; default: `<bot dir>/proxy.caddy` or `proxy.nginx.conf`.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Bot name; default: the bot in the current directory.
    #[arg(long)]
    bot: Option<String>,
    /// Change okbot.toml without asking.
    #[arg(long, short = 'y')]
    yes: bool,
}

/// One path the bot serves.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Route {
    /// `/zalo/shop`, or `/apps` for everything under it when `prefix`.
    pub(crate) path: String,
    /// The path and everything below it.
    pub(crate) prefix: bool,
    /// What needs it.
    pub(crate) why: String,
}

impl Route {
    fn exact(path: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            prefix: false,
            why: why.into(),
        }
    }

    fn under(path: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            prefix: true,
            why: why.into(),
        }
    }

    /// A path to request when checking it.
    fn probe(&self) -> String {
        if self.prefix {
            format!("{}/", self.path)
        } else {
            self.path.clone()
        }
    }

    fn shown(&self) -> String {
        if self.prefix {
            format!("{}/*", self.path)
        } else {
            self.path.clone()
        }
    }
}

/// The paths that must be reachable from the internet for the bot's features.
pub(crate) fn public_routes(config: &Config) -> Vec<Route> {
    let mut routes = Vec::new();
    if config.apps.enabled {
        routes.push(Route::under("/apps", "apps and their Open buttons"));
    }
    let c = &config.channels;
    for (instance, z) in &c.zalo {
        if z.delivery == Delivery::Webhook {
            routes.push(Route::exact(
                format!("/zalo/{instance}"),
                format!("Zalo webhook of zalo:{instance}"),
            ));
        }
    }
    for (instance, t) in &c.telegram {
        if t.delivery == Delivery::Webhook {
            routes.push(Route::exact(
                format!("/telegram/{instance}"),
                format!("Telegram webhook of telegram:{instance}"),
            ));
        }
    }
    for (instance, g) in &c.gchat {
        if g.delivery == GChatDelivery::Http {
            routes.push(Route::exact(
                format!("/gchat/{instance}"),
                format!("Google Chat events of gchat:{instance}"),
            ));
        }
    }
    if config.mcp.iter().any(|m| m.oauth.is_some()) {
        routes.push(Route::exact(
            "/oauth/callback",
            "connecting OAuth accounts of [[mcp]] servers",
        ));
    }
    for a in config.automations.iter().filter(|a| a.webhook) {
        routes.push(Route::exact(
            format!("/automation/{}", a.name),
            format!(
                "webhook of automation {} (leave it out if only this machine posts to it)",
                a.name
            ),
        ));
    }
    for team in config.teams.keys() {
        routes.push(Route::exact(
            format!("/a2a/{team}"),
            format!(
                "team {team}: tasks from other members and relay polls (leave it out if this bot \
                 is reached only through a relay)"
            ),
        ));
    }
    if !config.a2a.client.is_empty() {
        routes.push(Route::exact(
            "/a2a/external",
            "tasks from [[a2a.client]] programs",
        ));
    }
    routes
}

/// The paths that stay on the local address.
pub(crate) fn local_routes(config: &Config) -> Vec<Route> {
    let mut routes = vec![
        Route::exact("/healthz", "health checks"),
        Route::exact("/metrics", "Prometheus metrics"),
    ];
    if config
        .mcp
        .iter()
        .any(|m| m.auth == okbot_config::McpAuth::Signed)
    {
        routes.push(Route::exact(
            "/interact",
            "buttons and forms of signed [[mcp]] servers on this machine",
        ));
    }
    for n in &config.notify {
        routes.push(Route::exact(
            format!("/notify/{}", n.name),
            "okbot send and local alert sources",
        ));
    }
    routes
}

pub(crate) async fn run(command: HttpCommand) -> anyhow::Result<()> {
    match command {
        HttpCommand::Routes { bot, json } => {
            routes(&load(&crate::registry::resolve(bot.as_deref())?)?, json);
            Ok(())
        }
        HttpCommand::Setup(args) => setup(&args),
        HttpCommand::Check { bot, json } => {
            check(&load(&crate::registry::resolve(bot.as_deref())?)?, json).await
        }
    }
}

fn load(dir: &Path) -> anyhow::Result<Config> {
    Config::load(dir).with_context(|| format!("cannot load {}", dir.join(CONFIG_FILE).display()))
}

fn routes(config: &Config, json: bool) {
    let public = public_routes(config);
    let local = local_routes(config);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "listen": config.http.listen,
                "public_url": config.http.public_url,
                "public": public,
                "local": local,
            })
        );
        return;
    }
    println!(
        "listen {} · public_url {}",
        config.http.listen.as_deref().unwrap_or("(not set)"),
        config.http.public_url.as_deref().unwrap_or("(not set)")
    );
    println!("\npublic (forward these from the proxy):");
    if public.is_empty() {
        println!("  none: no feature of this bot needs a public URL");
    }
    for r in &public {
        println!("  {:<24} {}", r.shown(), r.why);
    }
    println!("\nlocal only (never forward these):");
    for r in &local {
        println!("  {:<24} {}", r.shown(), r.why);
    }
}

/// Checks a public URL the way `[http] public_url` must be written.
fn check_url(url: &str) -> anyhow::Result<String> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("`{url}` is not a URL"))?;
    if parsed.scheme() != "https" {
        bail!("the public URL must start with https://");
    }
    let Some(host) = parsed.host_str() else {
        bail!("`{url}` has no host name");
    };
    if parsed.path() != "/" || parsed.query().is_some() {
        bail!(
            "the public URL is only scheme and host (`https://{host}`): okbot's paths start at /"
        );
    }
    Ok(url.trim_end_matches('/').to_string())
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            let host = u.host_str()?.to_string();
            Some(match u.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_default()
}

/// Ports the other bots on this machine listen on (stopped ones too).
fn taken_ports(this: &Path) -> Vec<u16> {
    crate::registry::all()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, dir)| dir != this)
        .filter_map(|(_, dir)| Config::load(&dir).ok()?.http.listen)
        .filter_map(|listen| listen.parse::<SocketAddr>().ok().map(|a| a.port()))
        .collect()
}

/// A free port on 127.0.0.1 from 8787 on, skipping `taken`.
fn free_listen(taken: &[u16]) -> anyhow::Result<String> {
    (8787..8900)
        .filter(|port| !taken.contains(port))
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .map(|port| format!("127.0.0.1:{port}"))
        .context("no free port between 8787 and 8899 on 127.0.0.1: give one with --listen")
}

fn setup(args: &SetupArgs) -> anyhow::Result<()> {
    let dir = crate::registry::resolve(args.bot.as_deref())?;
    let config = load(&dir)?;
    let name = crate::registry::name_of(&dir);
    let url = match args.url.as_deref().or(config.http.public_url.as_deref()) {
        Some(url) => check_url(url)?,
        None => {
            return Err(CliError::needs(
                "--url",
                "give the public HTTPS address with --url https://<host> (its DNS name must \
                 point at this machine or its tunnel)",
            )
            .into());
        }
    };
    let listen = match (&args.listen, &config.http.listen) {
        (Some(listen), _) | (None, Some(listen)) => listen.clone(),
        (None, None) => free_listen(&taken_ports(&dir))?,
    };
    let addr: SocketAddr = listen
        .parse()
        .with_context(|| format!("`{listen}` is not an address like 127.0.0.1:8792"))?;
    if !addr.ip().is_loopback() {
        println!(
            "note: {listen} is reachable from other machines; behind a proxy on this machine, \
             127.0.0.1 is enough"
        );
    }
    let upstream = upstream_of(addr);

    let changed = config.http.listen.as_deref() != Some(listen.as_str())
        || config.http.public_url.as_deref() != Some(url.as_str());
    let config = if changed {
        println!(
            "okbot.toml of {name}:\n  [http]\n  listen = \"{listen}\"\n  public_url = \"{url}\""
        );
        if !args.yes {
            if !std::io::stdin().is_terminal() {
                return Err(CliError::needs(
                    "--yes",
                    "confirm the change of okbot.toml with --yes",
                )
                .into());
            }
            if !inquire::Confirm::new("Write these settings?")
                .with_default(true)
                .prompt()?
            {
                bail!("nothing changed");
            }
        }
        let mut editor = ConfigEditor::open(&dir)?;
        editor.set_http(&listen, &url)?;
        let config = editor.save()?;
        println!("  [ok] okbot.toml updated");
        config
    } else {
        println!("  [ok] okbot.toml already has listen {listen} and public_url {url}");
        config
    };

    let public = public_routes(&config);
    if public.is_empty() {
        println!(
            "\nNo feature of {name} needs a public path yet (apps are off, no webhooks, OAuth or \
             teams). Nothing to forward."
        );
        return Ok(());
    }
    let tls = args.tls_cert.as_deref().zip(args.tls_key.as_deref());
    let host = host_of(&url);
    let (text, default_name) = match args.proxy {
        Proxy::Caddy => (caddy(&name, &host, &upstream, tls, &public), "proxy.caddy"),
        Proxy::Nginx => (
            nginx(&name, &host, &upstream, tls, &public),
            "proxy.nginx.conf",
        ),
    };
    let out = args.out.clone().unwrap_or_else(|| dir.join(default_name));
    std::fs::write(&out, &text).with_context(|| format!("cannot write {}", out.display()))?;
    println!("  [ok] {} written; it forwards:", out.display());
    for r in &public {
        println!("       {:<24} {}", r.shown(), r.why);
    }
    for (channel, configured) in channel_urls(&config) {
        if !configured.starts_with(&url) {
            println!(
                "  [!] {channel} public_url is {configured}: it should start with {url} for this \
                 proxy"
            );
        }
    }
    print!(
        "{}",
        next_steps(&name, &host, &out, args.proxy, tls.is_some())
    );
    Ok(())
}

/// Where the proxy sends requests: the listen address, on loopback when it listens everywhere.
fn upstream_of(addr: SocketAddr) -> String {
    if addr.ip().is_unspecified() {
        format!("127.0.0.1:{}", addr.port())
    } else {
        addr.to_string()
    }
}

/// Webhook channels with their own public URL.
fn channel_urls(config: &Config) -> Vec<(String, String)> {
    let c = &config.channels;
    let zalo = c
        .zalo
        .iter()
        .filter(|(_, z)| z.delivery == Delivery::Webhook)
        .filter_map(|(i, z)| Some((format!("[channels.zalo.{i}]"), z.public_url.clone()?)));
    let telegram = c
        .telegram
        .iter()
        .filter(|(_, t)| t.delivery == Delivery::Webhook)
        .filter_map(|(i, t)| Some((format!("[channels.telegram.{i}]"), t.public_url.clone()?)));
    zalo.chain(telegram).collect()
}

const HEADER: &str = "written by `okbot http setup`; run it again after turning on a feature \
                      that needs another public path (`okbot http routes` lists them).";

/// A Caddy site that forwards the public paths and answers 404 to everything else.
pub(crate) fn caddy(
    bot: &str,
    host: &str,
    upstream: &str,
    tls: Option<(&str, &str)>,
    routes: &[Route],
) -> String {
    let mut paths = Vec::new();
    for r in routes {
        paths.push(r.path.clone());
        if r.prefix {
            paths.push(format!("{}/*", r.path));
        }
    }
    let mut s = format!("# okbot bot `{bot}`: {HEADER}\nhttps://{host} {{\n");
    if let Some((cert, key)) = tls {
        let _ = writeln!(s, "\ttls {cert} {key}");
    }
    let _ = write!(
        s,
        "\theader {{\n\t\tReferrer-Policy no-referrer\n\t\tX-Robots-Tag \"noindex, nofollow\"\n\t}}\n\
         \t@okbot path {}\n\thandle @okbot {{\n\t\treverse_proxy {upstream}\n\t}}\n\
         \thandle {{\n\t\trespond 404\n\t}}\n}}\n",
        paths.join(" ")
    );
    s
}

/// An nginx server block that forwards the public paths and answers 404 to everything else.
pub(crate) fn nginx(
    bot: &str,
    host: &str,
    upstream: &str,
    tls: Option<(&str, &str)>,
    routes: &[Route],
) -> String {
    let server_name = host.split(':').next().unwrap_or(host);
    let mut s = format!(
        "# okbot bot `{bot}`: {HEADER}\nserver {{\n    listen 443 ssl;\n    listen [::]:443 ssl;\n    \
         server_name {server_name};\n"
    );
    match tls {
        Some((cert, key)) => {
            let _ = writeln!(
                s,
                "    ssl_certificate {cert};\n    ssl_certificate_key {key};"
            );
        }
        None => s.push_str(
            "    # ssl_certificate and ssl_certificate_key: add yours (or run certbot --nginx).\n",
        ),
    }
    s.push_str(
        "    add_header Referrer-Policy no-referrer always;\n    \
         add_header X-Robots-Tag \"noindex, nofollow\" always;\n",
    );
    let forward = format!(
        "        proxy_pass http://{upstream};\n        proxy_set_header Host $host;\n        \
         proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n        \
         proxy_set_header X-Forwarded-Proto $scheme;\n"
    );
    for r in routes {
        let _ = writeln!(s, "    location = {} {{\n{forward}    }}", r.path);
        if r.prefix {
            let _ = writeln!(s, "    location ^~ {}/ {{\n{forward}    }}", r.path);
        }
    }
    s.push_str("    location / {\n        return 404;\n    }\n}\n");
    s
}

fn next_steps(bot: &str, host: &str, out: &Path, proxy: Proxy, tls: bool) -> String {
    let mut s = String::from("\nNext steps:\n");
    let server = host.split(':').next().unwrap_or(host);
    let _ = writeln!(
        s,
        "  1. DNS: point {server} at this machine (behind Cloudflare: proxied, SSL mode \"Full\" \
         with an origin certificate{}).",
        if tls {
            ""
        } else {
            ", or \"Full (strict)\" once the proxy has a certificate"
        }
    );
    match proxy {
        Proxy::Caddy => {
            let site = format!("/etc/caddy/okbot-{bot}.caddy");
            let _ = writeln!(
                s,
                "  2. Install the site (needs sudo):\n     \
                 sudo cp {out} {site}\n     \
                 grep -qxF 'import {site}' /etc/caddy/Caddyfile || echo 'import {site}' | sudo tee -a /etc/caddy/Caddyfile\n     \
                 sudo caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile && sudo systemctl reload caddy",
                out = out.display()
            );
        }
        Proxy::Nginx => {
            let site = format!("/etc/nginx/sites-available/okbot-{bot}.conf");
            let _ = writeln!(
                s,
                "  2. Install the site (needs sudo):\n     \
                 sudo cp {out} {site}\n     \
                 sudo ln -sf {site} /etc/nginx/sites-enabled/\n     \
                 sudo nginx -t && sudo systemctl reload nginx",
                out = out.display()
            );
        }
    }
    let restart = match crate::service::other_program(bot) {
        // Its service runs another okbot (a bundle of its own): restart with that one, so the
        // service keeps it.
        Some(program) => format!("{} restart {bot}", program.display()),
        None => format!("okbot restart {bot}"),
    };
    let _ = writeln!(
        s,
        "  3. {restart}      # the bot reads [http] at start\n  \
         4. okbot http check --bot {bot}"
    );
    s
}

/// The result of requesting one path locally and through the public URL.
#[derive(Debug, serde::Serialize)]
struct Probe {
    path: String,
    public: bool,
    local_status: Option<u16>,
    public_status: Option<u16>,
    ok: bool,
    note: String,
}

async fn status(client: &reqwest::Client, url: &str) -> Result<u16, String> {
    client
        .get(url)
        .send()
        .await
        .map(|r| r.status().as_u16())
        .map_err(|e| {
            let mut text = e.to_string();
            let mut source = std::error::Error::source(&e);
            while let Some(inner) = source {
                let _ = write!(text, ": {inner}");
                source = inner.source();
            }
            text
        })
}

async fn check(config: &Config, json: bool) -> anyhow::Result<()> {
    let (Some(listen), Some(url)) = (&config.http.listen, &config.http.public_url) else {
        bail!(
            "[http] listen and public_url are not both set: run `okbot http setup --url https://…`"
        );
    };
    let addr: SocketAddr = listen
        .parse()
        .with_context(|| format!("bad [http] listen `{listen}`"))?;
    let local = format!("http://{}", upstream_of(addr));
    let client = reqwest::Client::builder()
        .user_agent(concat!("okbot/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    if let Err(error) = status(&client, &format!("{local}/healthz")).await {
        bail!(
            "the bot does not answer on {local} ({error}): is it running with this okbot.toml? (`okbot restart`)"
        );
    }
    let mut probes = Vec::new();
    for r in public_routes(config) {
        let path = r.probe();
        let here = status(&client, &format!("{local}{path}")).await.ok();
        let there = status(&client, &format!("{url}{path}")).await;
        let (ok, note) = match (&there, here) {
            (Ok(404), Some(404)) => (
                true,
                "the bot answers 404 here too, so this cannot tell whether it is forwarded"
                    .to_string(),
            ),
            (Ok(p), Some(l)) if *p == l => (true, "reaches the bot".to_string()),
            (Ok(p), _) => (
                false,
                format!(
                    "the proxy answers {p}, the bot itself would answer differently: is the path forwarded?"
                ),
            ),
            (Err(e), _) => (false, format!("cannot reach it: {e}")),
        };
        probes.push(Probe {
            path,
            public: true,
            local_status: here,
            public_status: there.ok(),
            ok,
            note,
        });
    }
    for r in local_routes(config) {
        let path = r.probe();
        let here = status(&client, &format!("{local}{path}")).await.ok();
        let there = status(&client, &format!("{url}{path}")).await.ok();
        let exposed =
            matches!((there, here), (Some(p), Some(l)) if p == l && (200..300).contains(&p));
        probes.push(Probe {
            path,
            public: false,
            local_status: here,
            public_status: there,
            ok: !exposed,
            note: if exposed {
                "public: forward only the paths of `okbot http routes`".into()
            } else {
                "closed".into()
            },
        });
    }
    let failed = probes.iter().filter(|p| !p.ok).count();
    if json {
        println!(
            "{}",
            serde_json::json!({ "public_url": url, "listen": listen, "checks": probes })
        );
    } else {
        println!("{url} -> {local}");
        for p in &probes {
            let show = |s: Option<u16>| s.map_or_else(|| "-".to_string(), |s| s.to_string());
            println!(
                "  {} {:<7} {:<24} public {:<4} local {:<4} {}",
                if p.ok { "✓" } else { "✗" },
                if p.public { "public" } else { "local" },
                p.path,
                show(p.public_status),
                show(p.local_status),
                p.note
            );
        }
    }
    if failed > 0 {
        return Err(CliError::reported_findings(format!("{failed} check(s) failed")).into());
    }
    if !json {
        println!("all good");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(extra: &str) -> Config {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(CONFIG_FILE),
            format!(
                "config_version = 1\n[bot]\nname = \"shop\"\n[http]\nlisten = \"127.0.0.1:8792\"\n\
                 public_url = \"https://bot.example.com\"\n{extra}"
            ),
        )
        .unwrap();
        Config::load(dir.path()).unwrap()
    }

    #[test]
    fn routes_follow_the_features() {
        let c = config(
            "[channels.zalo.shop]\ntoken_env = \"Z\"\ndelivery = \"webhook\"\n\
             public_url = \"https://bot.example.com/zalo/shop\"\nsecret_env = \"S\"\n\
             [channels.zalo.cafe]\ntoken_env = \"Y\"\n",
        );
        let paths: Vec<String> = public_routes(&c).iter().map(Route::shown).collect();
        assert_eq!(paths, ["/apps/*", "/zalo/shop"]);
        let local: Vec<String> = local_routes(&c).iter().map(Route::shown).collect();
        assert_eq!(local, ["/healthz", "/metrics"]);

        let c = config("[apps]\nenabled = false\n");
        assert_eq!(public_routes(&c), []);
    }

    #[test]
    fn urls_are_scheme_and_host() {
        assert_eq!(
            check_url("https://a.example.com/").unwrap(),
            "https://a.example.com"
        );
        assert!(check_url("http://a.example.com").is_err());
        assert!(check_url("https://a.example.com/bot").is_err());
        assert_eq!(host_of("https://a.example.com:8443"), "a.example.com:8443");
    }

    #[test]
    fn free_ports_skip_other_bots() {
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        let listen = free_listen(&[8787]).unwrap();
        assert_ne!(listen, "127.0.0.1:8787");
        assert_ne!(listen, format!("127.0.0.1:{port}"));
    }

    #[test]
    fn proxy_files_forward_only_the_public_paths() {
        let routes = vec![
            Route::under("/apps", "apps"),
            Route::exact("/zalo/shop", "zalo"),
        ];
        let tls = Some(("/etc/caddy/c.pem", "/etc/caddy/c.key"));
        insta::assert_snapshot!(caddy("shop", "bot.example.com", "127.0.0.1:8792", tls, &routes), @r#"
        # okbot bot `shop`: written by `okbot http setup`; run it again after turning on a feature that needs another public path (`okbot http routes` lists them).
        https://bot.example.com {
        	tls /etc/caddy/c.pem /etc/caddy/c.key
        	header {
        		Referrer-Policy no-referrer
        		X-Robots-Tag "noindex, nofollow"
        	}
        	@okbot path /apps /apps/* /zalo/shop
        	handle @okbot {
        		reverse_proxy 127.0.0.1:8792
        	}
        	handle {
        		respond 404
        	}
        }
        "#);
        let n = nginx("shop", "bot.example.com", "127.0.0.1:8792", None, &routes);
        assert!(n.contains("location = /apps {") && n.contains("location ^~ /apps/ {"));
        assert!(n.contains("location = /zalo/shop {") && !n.contains("/zalo/shop/"));
        assert!(
            n.contains("server_name bot.example.com;") && n.ends_with("return 404;\n    }\n}\n")
        );
    }
}
