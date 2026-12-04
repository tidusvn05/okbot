//! The `okbot` command line: creates, runs and manages bots.

mod access;
mod agent;
mod app;
mod artifact;
mod automation;
mod bot;
mod channel;
mod chat;
mod commands;
mod doctor;
mod exit;
mod history;
mod http;
mod init;
mod kb;
mod logging;
mod mcp;
mod memory;
mod operator;
mod owner;
mod people;
mod registry;
mod run;
mod send;
mod service;
mod task;
mod team;
mod workspace;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Chat assistants backed by your agent CLI and an okbase knowledge bundle.
#[derive(Debug, Parser)]
#[command(name = "okbot", version, about, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Detect, configure and test the agent CLIs behind a bot.
    #[command(subcommand)]
    Agent(agent::AgentCommand),
    /// Read retained conversations and agent-run audit records.
    #[command(subcommand)]
    History(history::HistoryCommand),
    /// Create a bot in a new directory and run the setup wizard.
    New {
        /// Bot name (also the registry name).
        #[arg(value_name = "NAME")]
        bot: String,
        /// Directory (default: ./NAME).
        dir: Option<PathBuf>,
        #[command(flatten)]
        args: init::InitArgs,
    },
    /// Run the setup wizard in the current directory.
    Init(init::InitArgs),
    /// Run a bot in the foreground.
    Run(run::RunArgs),
    /// Chat with the bot in this terminal.
    Chat(chat::ChatArgs),
    /// List the bots on this machine.
    List,
    /// Check a bot's configuration, agents, knowledge and channels.
    Doctor(doctor::DoctorArgs),
    /// List the bot's `[[command]]`s and the built-in names they cannot use (`--builtin`).
    Commands(commands::CommandsArgs),
    /// Maintain the knowledge bundle.
    #[command(subcommand)]
    Kb(kb::KbCommand),
    /// Install and start the bot as a service (systemd); it restarts on failure and at boot.
    Start(service::ServiceArgs),
    /// Stop the bot's service.
    Stop(service::ServiceArgs),
    /// Restart the bot's service (after editing okbot.toml or kb/persona).
    Restart(service::ServiceArgs),
    /// Apply access changes (`[bot] admins`, `allow_users`, `blocked_users`, `[people]`, `[roles]`)
    /// without a restart. A running bot also applies them by itself when okbot.toml changes.
    Reload(service::ServiceArgs),
    /// Show whether the bot's service is running.
    Status(service::ServiceArgs),
    /// Show the bot's service logs.
    Logs(service::LogsArgs),
    /// Review and undo what a bot remembers.
    #[command(subcommand)]
    Memory(memory::MemoryCommand),
    /// To-dos, reminders and routines.
    #[command(subcommand, alias = "tasks")]
    Task(task::TaskCommand),
    /// Pages and files the assistant made: list, show, export and delete them.
    #[command(subcommand, alias = "artifacts")]
    Artifact(artifact::ArtifactCommand),
    /// Group workspaces: the groups whose tasks and status the bot tracks (ADR 0022).
    #[command(subcommand, alias = "workspaces")]
    Workspace(workspace::WorkspaceCommand),
    /// Show or set who the bot serves: `personal` (only you) or `team`.
    Profile(owner::ProfileArgs),
    /// Personal assistants: get a code to pair one of your chat accounts (`/pair <code>`).
    Pair(owner::PairArgs),
    /// List, add and remove a bot's chat platforms.
    #[command(subcommand, alias = "channels")]
    Channel(channel::ChannelCommand),
    /// Link one person's accounts on several platforms (shared profile and memory).
    #[command(subcommand, alias = "person")]
    People(people::PeopleCommand),
    /// Send a message through the running bot to a `[[notify]]` target (cron jobs, scripts).
    Send(send::SendArgs),
    /// Roles for `[[mcp]]` rules: list them, grant one for a while, revoke a grant.
    #[command(subcommand, alias = "roles")]
    Role(access::RoleCommand),
    /// Calls of `[[mcp]]` tools by agents and commands (who, what, allowed or refused).
    Audit(access::AuditArgs),
    /// MCP servers: list them, add a preset (notion, google-workspace, linear), connect OAuth
    /// accounts from the terminal.
    #[command(subcommand)]
    Mcp(mcp::McpCommand),
    /// The public URL: which paths to forward, `[http]` settings, a reverse-proxy file and a
    /// check through the public address.
    #[command(subcommand)]
    Http(http::HttpCommand),
    /// Apps (ADR 0019): the bot's web pages behind chat summaries, and who is signed in.
    #[command(subcommand, alias = "apps")]
    App(app::AppCommand),
    /// Automations: their triggers, actions and latest runs.
    #[command(subcommand, alias = "automations")]
    Automation(automation::AutomationCommand),
    /// This bot's peer key and the tasks it delegated or received (ADR 0014).
    #[command(subcommand, alias = "peers")]
    Peer(team::PeerCommand),
    /// Teams of bots that delegate work to each other: members, links, people, signing.
    #[command(subcommand, alias = "teams")]
    Team(team::TeamCommand),
    /// Stop and forget a bot (its directory is kept).
    Remove {
        /// Bot name.
        name: String,
    },
    /// Print the contract for coding agents.
    #[command(name = "help-agent", alias = "agent-help")]
    HelpAgent,
}

fn list() -> anyhow::Result<()> {
    let bots = registry::all()?;
    if bots.is_empty() {
        println!("no bots yet: `okbot new <name>` creates one");
    }
    for (name, dir) in bots {
        let detail = match okbot_config::Config::load(&dir) {
            Ok(c) => {
                let channels: Vec<String> = c
                    .channels
                    .access()
                    .iter()
                    .map(|(platform, instance, _)| format!("{platform}:{instance}"))
                    .collect();
                format!(
                    "agents {}; channels {}",
                    c.agent.chain.join(","),
                    if channels.is_empty() {
                        "none".into()
                    } else {
                        channels.join(",")
                    }
                )
            }
            Err(e) => format!("invalid: {e}"),
        };
        println!("{name:<16} {}  ({detail})", dir.display());
    }
    Ok(())
}

fn remove(name: &str) -> anyhow::Result<()> {
    if service::uninstall(name)? {
        println!("stopped and removed the service of `{name}`");
    }
    if registry::unregister(name)? {
        println!("forgot `{name}` (its directory is kept)");
    } else {
        println!("no bot named `{name}`");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    // One TLS crypto provider for every client (reqwest, twilight, websockets): ring.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    let json = match &cli.command {
        Command::New { args, .. } | Command::Init(args) => args.json,
        Command::Doctor(args) => args.json,
        Command::Commands(args) => args.json,
        Command::Send(args) => args.json,
        Command::Agent(command) => command.json(),
        Command::History(command) => command.json(),
        Command::Task(command) => command.json(),
        Command::Artifact(command) => command.json(),
        Command::Workspace(command) => command.json(),
        Command::Http(command) => command.json(),
        Command::People(command) => command.json(),
        _ => false,
    };
    let result = match cli.command {
        Command::New { bot, dir, mut args } => {
            let dir = dir.unwrap_or_else(|| PathBuf::from(&bot));
            args.name = Some(bot);
            init::init(&dir, &args).await.map(drop)
        }
        Command::Init(args) => match std::env::current_dir() {
            Ok(dir) => init::init(&dir, &args).await.map(drop),
            Err(e) => Err(e.into()),
        },
        Command::Run(args) => run::run(args).await,
        Command::Chat(args) => chat::run(args).await,
        Command::List => list(),
        Command::Doctor(args) => doctor::run(args).await,
        Command::Commands(args) => commands::run(&args),
        Command::Agent(command) => agent::run(command).await,
        Command::History(command) => history::run(command).await,
        Command::Kb(command) => kb::run(command).await,
        Command::Memory(command) => memory::run(command).await,
        Command::Task(command) => task::run(command).await,
        Command::Artifact(command) => artifact::run(command).await,
        Command::Workspace(command) => workspace::run(command).await,
        Command::Channel(command) => channel::run(command).await,
        Command::Profile(args) => owner::profile(&args),
        Command::Pair(args) => owner::pair(&args).await,
        Command::People(command) => people::run(command),
        Command::Send(args) => send::run(args).await,
        Command::Role(command) => access::role(command).await,
        Command::Audit(args) => access::audit(args).await,
        Command::Mcp(command) => mcp::run(command).await,
        Command::Automation(command) => automation::run(command).await,
        Command::App(command) => app::run(command).await,
        Command::Http(command) => http::run(command).await,
        Command::Peer(command) => team::peer(command).await,
        Command::Team(command) => team::team(command),
        Command::Start(args) => service::run(service::Action::Start, &args),
        Command::Stop(args) => service::run(service::Action::Stop, &args),
        Command::Restart(args) => service::run(service::Action::Restart, &args),
        Command::Reload(args) => service::run(service::Action::Reload, &args),
        Command::Status(args) => service::run(service::Action::Status, &args),
        Command::Logs(args) => service::logs(&args),
        Command::Remove { name } => remove(&name),
        Command::HelpAgent => {
            print!("{}", include_str!("agent_contract.md"));
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => exit::report(&error, json),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cli_definition_is_valid() {
        <super::Cli as clap::CommandFactory>::command().debug_assert();
    }
}
