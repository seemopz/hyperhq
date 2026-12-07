use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use hyperhq::config::Config;

#[derive(Parser)]
#[command(name = "hyperhq", version = hyperhq::VERSION, about = "A workplace for people and Claude agents")]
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
    /// The MCP server the claude CLI starts for each run (stdio, bridged to the worker socket, or
    /// on a remote runner to the front's `…/api/company/mcp` URL).
    McpStdio {
        #[arg(long, required_unless_present = "url", conflicts_with = "url")]
        socket: Option<PathBuf>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        token_file: PathBuf,
    },
    /// The runner on a remote machine (a macOS VM): polls HyperHQ and runs agents' CLIs here.
    Runner {
        /// The home folder whose `hyperhq/` holds runner.toml, the token and the runs ($HOME).
        #[arg(long)]
        home: Option<PathBuf>,
        /// Run without a sandbox (tests; a server only gives such a runner work with `dev = true`).
        #[arg(long)]
        no_sandbox: bool,
        /// The launcher that started the runner: the runner stops when this is no longer its parent.
        #[arg(long)]
        launcher_pid: Option<i32>,
        /// Run the root helper instead, which runs the commands people allow (as root, from launchd).
        #[arg(long, conflicts_with_all = ["no_sandbox", "launcher_pid"])]
        root: bool,
        /// Tests only: the root helper runs commands as the current user; needs --home.
        #[arg(long, requires_all = ["root", "home"])]
        unprivileged: bool,
    },
    /// Read, click and type in the apps of a macOS runner: `hyperhq ui` alone prints the commands.
    #[command(disable_help_flag = true)]
    Ui {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// The macOS VM agents run in, from the owner's Mac.
    Mac {
        #[command(flatten)]
        opts: hyperhq::mac::Opts,
        #[command(subcommand)]
        cmd: hyperhq::mac::Cmd,
    },
    /// First-run wizard on a fresh host (as root): company, account, admin, agent token, first agent.
    Setup,
    /// Administrative commands (accounts, companies, users, CLI versions, updates, snapshots).
    Admin {
        #[command(subcommand)]
        cmd: AdminCmd,
    },
}

#[derive(Subcommand)]
#[allow(clippy::enum_variant_names)] // the names are the CLI subcommands (cli-install, …)
enum AdminCmd {
    /// Install a claude CLI version, probe it, and activate it if the probe passes.
    CliInstall { version: String },
    /// Run a short test against the active claude CLI with the token in the environment
    /// (CLAUDE_CODE_OAUTH_TOKEN or ANTHROPIC_API_KEY).
    CliProbe,
    /// Print the newest published claude CLI version (empty when version checks are off).
    CliLatest,
    /// Re-activate the previous claude CLI version.
    CliRollback,
    /// Store the credential probe runs use (a `claude setup-token` token or an API key), read from stdin.
    CliTokenSet,
    /// Keep the company on an installed claude CLI version; without a version it follows the active one again.
    CliPin { version: Option<String> },
    /// Add a local user and print its id. The password is read from the first line of stdin.
    UserAdd {
        username: String,
        #[arg(long)]
        email: String,
        #[arg(long)]
        name: String,
        /// Instance admins administer the company.
        #[arg(long)]
        instance_admin: bool,
    },
    /// Give a user a new username; their sessions stay.
    UserRename { old: String, new: String },
    /// Set a local user's password and end their sessions. The password is read from the first line
    /// of stdin.
    PasswordSet { username: String },
    /// Add the company this instance runs (one per instance).
    CompanyAdd { slug: String },
    /// Make a person a member of a company (run as the company's user, hq-<slug>).
    MemberAdd {
        company: String,
        /// The id `user-add` printed.
        user_id: String,
        #[arg(long)]
        name: String,
        #[arg(long, value_parser = ["member", "admin"])]
        role: String,
    },
    /// Store a company secret; the value is read from the first line of stdin (run as hq-<slug>).
    SecretSet { company: String, name: String },
    /// Append a Claude credential to the company's list; the value is read from the first line of
    /// stdin (run as hq-<slug>).
    CredentialAdd {
        company: String,
        #[arg(long, value_parser = ["subscription", "api_key"])]
        kind: String,
    },
    /// Create an agent from an AGENT.md read from stdin (run as hq-<slug>).
    AgentAdd { company: String },
    /// How long people waited for chat answers: medians per cold/warm start and per agent (run as
    /// hq-<slug>; reads the company database only).
    ChatTimings {
        company: String,
        /// Answers of chats started in the last this many days.
        #[arg(long, default_value_t = 14)]
        days: u32,
        /// Also one tab-separated line per answer.
        #[arg(long)]
        each: bool,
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

/// The first line of stdin, without its line ending (passwords and secrets never go on argv).
fn stdin_line() -> anyhow::Result<String> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Logs go to stderr: stdout is the JSON-RPC channel of `mcp-stdio`.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let cli = Cli::parse();
    // The Accessibility calls need `unsafe`, so a Swift helper does them (mac/ui).
    if let Cmd::Ui { args } = &cli.cmd {
        let helper = std::env::current_exe()?.with_file_name("hyperhq-ui");
        let error = std::process::Command::new(&helper).args(args).exec();
        anyhow::bail!("{}: {error} (only a macOS runner has it)", helper.display());
    }
    // The bridge runs inside agent runs and needs no config file.
    if let Cmd::McpStdio {
        socket,
        url,
        token_file,
    } = &cli.cmd
    {
        use hyperhq::mcp_stdio::Transport;
        let transport = match (socket, url) {
            (Some(s), _) => Transport::socket(s.clone()),
            (None, Some(u)) => Transport::url(u)?,
            (None, None) => unreachable!("clap requires one"),
        };
        return hyperhq::mcp_stdio::run(transport, token_file).await;
    }
    // The client on the owner's Mac has its own state: no server config.
    if let Cmd::Mac { opts, cmd } = &cli.cmd {
        return hyperhq::mac::run(cmd.clone(), opts.clone()).await;
    }
    // The runner lives on another machine: it has no server config either.
    if let Cmd::Runner {
        home,
        no_sandbox,
        launcher_pid,
        root,
        unprivileged,
    } = &cli.cmd
    {
        if *root {
            // As root, the home comes from the user database only.
            anyhow::ensure!(
                *unprivileged || home.is_none(),
                "--root takes --home only with --unprivileged"
            );
            return hyperhq::runner::root::run(home.as_deref(), shutdown_signal()).await;
        }
        let home = match home {
            Some(h) => h.clone(),
            None => std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or_else(|| anyhow::anyhow!("no --home and no $HOME"))?,
        };
        return hyperhq::runner::run(&home, *no_sandbox, *launcher_pid, shutdown_signal()).await;
    }
    let cfg = Config::load(&cli.config).unwrap_or_else(|e| hyperhq::config::exit(e));
    match cli.cmd {
        Cmd::Front => {
            cfg.check_front().unwrap_or_else(|e| hyperhq::config::exit(e));
            let db = hyperhq::front::open_instance(&cfg)?;
            hyperhq::front::serve(Arc::new(hyperhq::front::FrontState::new(cfg, db)?), shutdown_signal()).await
        }
        Cmd::Worker { company } => hyperhq::worker::run(cfg, company, shutdown_signal()).await,
        Cmd::McpStdio { .. } | Cmd::Runner { .. } | Cmd::Ui { .. } | Cmd::Mac { .. } => unreachable!("handled above"),
        Cmd::Setup => hyperhq::setup::run(&cfg, &cli.config).await,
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
            cmd: AdminCmd::CliProbe,
        } => {
            let path = hyperhq::cli::probe_active(&cfg).await?;
            println!("probe passed: {path}");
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
            cmd: AdminCmd::CliLatest,
        } => {
            println!("{}", hyperhq::cli::latest(&cfg).await?.unwrap_or_default());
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
            cmd:
                AdminCmd::UserAdd {
                    username,
                    email,
                    name,
                    instance_admin,
                },
        } => {
            let password = stdin_line()?;
            println!(
                "{}",
                hyperhq::front::add_user(&cfg, &username, &email, &name, &password, instance_admin)?
            );
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::UserRename { old, new },
        } => hyperhq::front::rename_user(&cfg, &old, &new),
        Cmd::Admin {
            cmd: AdminCmd::PasswordSet { username },
        } => {
            hyperhq::front::reset_password(&cfg, &username, &stdin_line()?)?;
            println!(
                "password of {} set; their sessions ended",
                username.trim().to_lowercase()
            );
            Ok(())
        }
        Cmd::Admin {
            cmd:
                AdminCmd::MemberAdd {
                    company,
                    user_id,
                    name,
                    role,
                },
        } => hyperhq::setup::member_add(&cfg, &company, &user_id, &name, &role),
        Cmd::Admin {
            cmd: AdminCmd::SecretSet { company, name },
        } => hyperhq::setup::secret_set(&cfg, &company, &name, &stdin_line()?),
        Cmd::Admin {
            cmd: AdminCmd::CredentialAdd { company, kind },
        } => hyperhq::setup::credential_add(&cfg, &company, &kind, &stdin_line()?),
        Cmd::Admin {
            cmd: AdminCmd::AgentAdd { company },
        } => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
            let name = hyperhq::setup::agent_add(&cfg, &company, &text)?;
            println!("agent {name} added to {company}");
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::ChatTimings { company, days, each },
        } => {
            print!("{}", hyperhq::worker::chat_timings::admin(&cfg, &company, days, each)?);
            Ok(())
        }
        Cmd::Admin {
            cmd: AdminCmd::CompanyAdd { slug },
        } => hyperhq::front::add_company(&cfg, &slug),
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
