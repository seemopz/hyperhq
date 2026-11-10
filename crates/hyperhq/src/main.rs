use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use hyperhq::config::Config;

#[derive(Parser)]
#[command(name = "hyperhq", version, about = "A workplace for people and Claude agents")]
struct Cli {
    #[arg(long, global = true, default_value = "/etc/hyperhq/hyperhq.toml")]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the front server (UI, API, health).
    Front,
    /// Run the worker of one company.
    Worker {
        #[arg(long)]
        company: String,
    },
    /// The MCP server the claude CLI starts for each run (stdio, bridged to the worker socket).
    McpStdio {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        token_file: PathBuf,
    },
    /// Administrative commands (accounts, companies, users, CLI versions, updates, snapshots).
    Admin {
        #[command(subcommand)]
        cmd: AdminCmd,
    },
}

#[derive(Subcommand)]
#[allow(clippy::enum_variant_names)] // the names are the CLI subcommands (account-add, …)
enum AdminCmd {
    /// Add a billing account (a subscription login or an API key).
    AccountAdd {
        id: String,
        #[arg(long, value_parser = ["subscription", "api_key"])]
        kind: String,
    },
    /// End a rate-limit pause of a billing account now.
    AccountUnpause { id: String },
    /// Install a claude CLI version, probe it, and activate it if the probe passes.
    CliInstall { version: String },
    /// Re-activate the previous claude CLI version.
    CliRollback,
    /// Store the credential probe runs use (a `claude setup-token` token or an API key), read from stdin.
    CliTokenSet,
    /// Keep the company on an installed claude CLI version; without a version it follows the active one again.
    CliPin { version: Option<String> },
    /// Add a local user. The password is read from the first line of stdin.
    UserAdd {
        email: String,
        #[arg(long)]
        name: String,
        /// Instance admins administer the company.
        #[arg(long)]
        instance_admin: bool,
    },
    /// Add the company this instance runs (one per instance) on an existing billing account.
    CompanyAdd {
        slug: String,
        #[arg(long)]
        account: String,
    },
    /// Install a new hyperhq binary: snapshot, swap, restart, and roll back if /health fails.
    Update {
        binary: PathBuf,
        /// The installed binary (default: this one).
        #[arg(long)]
        target: Option<PathBuf>,
    },
    /// Go back to the binary before the last update.
    Rollback {
        /// Also put back the databases from this snapshot directory (units are stopped meanwhile).
        #[arg(long)]
        restore: Option<PathBuf>,
        #[arg(long)]
        target: Option<PathBuf>,
    },
    /// Import skill folders (each with a SKILL.md, as in ~/.claude/skills) into the company.
    SkillsImport { from: PathBuf },
    /// Copy every database into data_dir/admin-snapshots/<label>/ (kept until removed by hand).
    Snapshot {
        #[arg(long, default_value = "manual")]
        label: String,
    },
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs go to stderr: stdout is the JSON-RPC channel of `mcp-stdio`.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let cli = Cli::parse();
    // The bridge runs inside agent runs and needs no config file.
    if let Cmd::McpStdio { socket, token_file } = &cli.cmd {
        return hyperhq::mcp_stdio::run(socket, token_file).await;
    }
    let cfg = Config::load(&cli.config)?;
    match cli.cmd {
        Cmd::Front => {
            let db = hyperhq::front::open_instance(&cfg)?;
            hyperhq::front::serve(Arc::new(hyperhq::front::FrontState::new(cfg, db)?), shutdown_signal()).await
        }
        Cmd::Worker { company } => hyperhq::worker::run(cfg, company, shutdown_signal()).await,
        Cmd::McpStdio { .. } => unreachable!("handled above"),
        Cmd::Admin {
            cmd: AdminCmd::AccountAdd { id, kind },
        } => hyperhq::front::add_account(&cfg, &id, &kind),
        Cmd::Admin {
            cmd: AdminCmd::CliInstall { version },
        } => {
            let path = hyperhq::cli::install(&cfg, &version, "system:admin-cli").await?;
            println!("active: {version} ({path}); workers switch within a minute");
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::CliPin { version },
        } => {
            let company = only_company(&cfg).await?;
            hyperhq::cli::pin(&cfg, &company, version.as_deref())?;
            match version {
                Some(v) => println!("{company} stays on {v}; its worker switches within a minute"),
                None => println!("{company} follows the active version again"),
            }
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::CliRollback,
        } => {
            let v = hyperhq::cli::rollback(&cfg, "system:admin-cli")?;
            println!("active again: {v}; workers switch within a minute");
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::CliTokenSet,
        } => {
            let mut token = String::new();
            std::io::stdin().read_line(&mut token)?;
            hyperhq::cli::set_probe_token(&cfg, &token, "system:admin-cli")?;
            println!(
                "probe token stored in {}",
                hyperhq::cli::probe_token_file(&cfg).display()
            );
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::AccountUnpause { id },
        } => hyperhq::front::unpause_account(&cfg, &id).await,
        Cmd::Admin {
            cmd:
                AdminCmd::UserAdd {
                    email,
                    name,
                    instance_admin,
                },
        } => {
            let mut password = String::new();
            std::io::stdin().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            hyperhq::front::add_user(&cfg, &email, &name, password, instance_admin)
        }
        Cmd::Admin {
            cmd: AdminCmd::CompanyAdd { slug, account },
        } => hyperhq::front::add_company(&cfg, &slug, &account),
        Cmd::Admin {
            cmd: AdminCmd::Update { binary, target },
        } => {
            let plan = hyperhq::ops::UpdatePlan::new(&cfg, &binary, target.as_deref())?;
            let snaps = hyperhq::ops::update(&cfg, &plan).await?;
            println!("updated and healthy; snapshots taken before: {}", snaps.display());
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::Rollback { restore, target },
        } => {
            let plan = hyperhq::ops::UpdatePlan::new(&cfg, std::path::Path::new(""), target.as_deref())?;
            hyperhq::ops::rollback(&cfg, &plan, restore.as_deref()).await?;
            println!("the previous binary runs and is healthy");
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::SkillsImport { from },
        } => {
            let company = only_company(&cfg).await?;
            for line in hyperhq::ops::import_skills(&cfg, &company, &from).await? {
                println!("{line}");
            }
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::Snapshot { label },
        } => {
            let dir = hyperhq::ops::snapshot_all(&cfg, &label)?;
            println!("snapshots in {}", dir.display());
            Ok(())
        }
    }
}

/// The slug of this instance's one company, for commands that act on it.
async fn only_company(cfg: &Config) -> anyhow::Result<String> {
    let db = hyperhq::front::open_instance(cfg)?;
    hyperhq::front::the_company(&db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no company yet: run hyperhq admin company-add"))
}
