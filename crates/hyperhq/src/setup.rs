//! `hyperhq setup`: the first-run wizard (docs/superpowers/specs/2026-11-09-onboarding-design.md).
//!
//! Runs as root on a host where `ops/install.sh --binary … --web …` has run. It asks everything
//! first, then prepares and checks (OS user, sandbox, CLI with the token) and only then writes:
//! every database write is a `hyperhq admin …` child run as the file's owner (`runuser`), so no
//! file in the data directory ends up owned by root. Secrets reach those children on stdin or in
//! their environment, never on argv.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, bail};
use rusqlite::{Connection, OpenFlags};

use crate::auth;
use crate::config::{Config, validate_slug};
use crate::db::{COMPANY_MIGRATIONS, open};
use crate::run::sandbox::SandboxMode;
use crate::worker::agents::{self, AgentDoc};
use crate::worker::audit::Who;
use crate::worker::departments;
use crate::worker::secrets::Vault;
use crate::worker::store::AgentConfig;

const ADMIN_CLI: Who<'static> = Who {
    kind: "system",
    id: "admin-cli",
};

const SANDBOX_CHECK: &str = include_str!("../../../ops/spikes/sandbox-check.sh");

const BANNER: &str = r"
 ██╗  ██╗██╗   ██╗██████╗ ███████╗██████╗ ██╗  ██╗ ██████╗
 ██║  ██║╚██╗ ██╔╝██╔══██╗██╔════╝██╔══██╗██║  ██║██╔═══██╗
 ███████║ ╚████╔╝ ██████╔╝█████╗  ██████╔╝███████║██║   ██║
 ██╔══██║  ╚██╔╝  ██╔═══╝ ██╔══╝  ██╔══██╗██╔══██║██║▄▄ ██║
 ██║  ██║   ██║   ██║     ███████╗██║  ██║██║  ██║╚██████╔╝
 ╚═╝  ╚═╝   ╚═╝   ╚═╝     ╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝ ╚══▀▀═╝";

const OPEN_SIGN: &str = r"
                    .-----------------.
                    |  H Y P E R H Q  |
              ______|_________________|______
             |  ___   ___   ___   ___   ___  |
             | |[#]| |[#]| |[#]| |[#]| |[#]| |
             |  ___   ___   ___   ___   ___  |
             | |[#]| |[#]| |[#]| |[#]| |[#]| |
             |             _____             |
             |            | OPEN|            |
      _______|____________|_____|____________|_______";

// ---------------------------------------------------------------------------------------------
// Admin commands on a company database. They run as the company's OS user (`hq-<slug>`), the
// owner of `company.db` and `secret.key`.

/// Adds (or updates) a person as a member of a company. The id and name are passed in because
/// the company's user cannot read `instance.db`.
pub fn member_add(cfg: &Config, company: &str, user_id: &str, name: &str, role: &str) -> anyhow::Result<()> {
    validate_slug(company)?;
    anyhow::ensure!(matches!(role, "member" | "admin"), "role must be member or admin");
    anyhow::ensure!(
        !user_id.trim().is_empty() && !name.trim().is_empty(),
        "user id and name are required"
    );
    let mut c = open(&cfg.company_db(company), COMPANY_MIGRATIONS)?;
    let tx = c.transaction()?;
    tx.execute(
        "INSERT INTO members(user_id, name, role, created_ms) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(user_id) DO UPDATE SET name=?2, role=?3",
        rusqlite::params![user_id, name.trim(), role, crate::db::now_ms()],
    )?;
    departments::join_default(&tx, user_id)?;
    // The first admin added is the Owner (the wizard adds them right after `company-add`): they
    // lead the first department, "General".
    if role == "admin" {
        tx.execute(
            "UPDATE departments SET lead_user_id=?1 WHERE id=?2 AND lead_user_id IS NULL AND lead_agent_id IS NULL
               AND (SELECT COUNT(*) FROM members WHERE role='admin')=1",
            rusqlite::params![user_id, departments::first(&tx)?],
        )?;
    }
    crate::worker::audit::record(
        &tx,
        ADMIN_CLI,
        "member.set",
        user_id,
        &serde_json::json!({"name": name.trim(), "role": role}),
    )?;
    tx.commit()?;
    Ok(())
}

/// Stores a company secret, encrypted with the company's key (created on first use).
pub fn secret_set(cfg: &Config, company: &str, name: &str, value: &str) -> anyhow::Result<()> {
    validate_slug(company)?;
    anyhow::ensure!(!value.is_empty(), "the secret's value is empty");
    let c = open(&cfg.company_db(company), COMPANY_MIGRATIONS)?;
    Vault::open(&cfg.company_dir(company).join("secret.key"))?.put(&c, name, value, ADMIN_CLI)
}

/// Creates an agent from an AGENT.md text; returns its name.
pub fn agent_add(cfg: &Config, company: &str, text: &str) -> anyhow::Result<String> {
    validate_slug(company)?;
    let doc = agents::parse(text).map_err(|e| anyhow::anyhow!("AGENT.md: {e}"))?;
    let c = open(&cfg.company_db(company), COMPANY_MIGRATIONS)?;
    match agents::save(&c, None, &doc, ADMIN_CLI) {
        Ok(a) => Ok(a.name),
        Err(agents::SaveError::Invalid(e)) => bail!("AGENT.md: {e}"),
        Err(agents::SaveError::Db(e)) => Err(e),
    }
}

// ---------------------------------------------------------------------------------------------
// The wizard.

/// No Debug: it holds the password and the token.
pub struct Answers {
    pub slug: String,
    pub account: String,
    /// `subscription` or `api_key`.
    pub kind: String,
    /// Normalized by `auth::valid_username`.
    pub username: String,
    pub email: String,
    pub name: String,
    pub password: String,
    pub token: String,
    /// The CLI version to install when none is active yet.
    pub cli_version: Option<String>,
    pub agent: String,
    pub agent_title: String,
    pub agent_role: String,
    pub agent_model: String,
}

impl Answers {
    /// The company secret the token is stored as, and the variable the CLI reads it from.
    pub fn token_name(&self) -> &'static str {
        if self.kind == "api_key" {
            "ANTHROPIC_API_KEY"
        } else {
            "CLAUDE_CODE_OAUTH_TOKEN"
        }
    }

    fn os_user(&self) -> String {
        format!("hq-{}", self.slug)
    }
}

/// The first agent's AGENT.md: reports to the admin, a short starter job description.
pub fn starter_agent(a: &Answers) -> String {
    let mut front = agents::front_from(&a.agent, &a.agent_model, None, &AgentConfig::default());
    front.description = format!("{} of {}", a.agent_title, a.slug);
    front.title = Some(a.agent_title.clone());
    front.role = Some(a.agent_role.clone());
    front.reports_to = Some(a.name.clone());
    let prompt = format!(
        "You are {agent}, the {title} of the company \"{slug}\" in HyperHQ. You report to {owner}.\n\n\
         - Turn what {owner} asks for into clear tasks, do the small ones yourself and hand the rest on.\n\
         - When something is unclear or a decision is not yours to make, ask {owner} instead of guessing.\n\
         - Keep answers short: the result first, then what is left open.\n\n\
         This is a starter description. {owner} will refine it in the Agents view.",
        agent = a.agent,
        title = a.agent_title,
        slug = a.slug,
        owner = a.name,
    );
    agents::render(&AgentDoc { front, prompt })
}

/// Refuses an instance that already has people or a company; `Ok(active CLI path)` otherwise.
pub fn fresh_instance(cfg: &Config) -> anyhow::Result<Option<String>> {
    let path = cfg.instance_db();
    if !path.exists() {
        return Ok(None);
    }
    // Read-only, no migrations: this runs as root and must not create files. (SQLite gives any
    // WAL/shm file it creates as root the database file's owner.)
    let c = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", path.display()))?;
    let count = |table: &str| -> i64 {
        c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap_or(0)
    };
    if count("users") > 0 || count("companies") > 0 {
        bail!(
            "this instance is set up already (it has people or a company); `hyperhq setup` only runs on a fresh one. \
             Add people in the UI; another company is another instance on its own host"
        );
    }
    Ok(crate::cli::active(&c).unwrap_or(None))
}

struct Term {
    color: bool,
}

impl Term {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }
    fn step(&self, n: u32, total: u32, title: &str) {
        let head = format!("── {n}/{total} · {title} ");
        let pad = "─".repeat(64usize.saturating_sub(head.chars().count()));
        println!("\n{}", self.paint("1;36", &format!("{head}{pad}")));
    }
    fn hint(&self, s: &str) {
        println!("{}", self.paint("2", &format!("   {s}")));
    }
    fn ok(&self, s: &str) {
        println!("   {} {s}", self.paint("32", "✓"));
    }
    fn warn(&self, s: &str) {
        println!("   {} {s}", self.paint("33", "!"));
    }
}

fn read_line() -> anyhow::Result<String> {
    let mut s = String::new();
    if std::io::stdin().lock().read_line(&mut s)? == 0 {
        bail!("input ended; setup aborted, nothing was written");
    }
    Ok(s.trim_end_matches(['\r', '\n']).to_owned())
}

/// Reads one line without echoing it (when stdin is a terminal).
fn read_hidden() -> anyhow::Result<String> {
    use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
    let stdin = std::io::stdin();
    let saved = if stdin.is_terminal() {
        tcgetattr(&stdin).ok()
    } else {
        None
    };
    if let Some(t) = &saved {
        let mut quiet = t.clone();
        quiet.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(&stdin, SetArg::TCSANOW, &quiet)?;
    }
    let line = read_line();
    if let Some(t) = &saved {
        let _ = tcsetattr(&stdin, SetArg::TCSANOW, t);
        println!();
    }
    line
}

fn ask(label: &str, default: Option<&str>, check: impl Fn(&str) -> Result<(), String>) -> anyhow::Result<String> {
    loop {
        match default {
            Some(d) => print!("   {label} [{d}]: "),
            None => print!("   {label}: "),
        }
        std::io::stdout().flush()?;
        let v = read_line()?.trim().to_owned();
        let v = if v.is_empty() {
            default.unwrap_or("").to_owned()
        } else {
            v
        };
        match check(&v) {
            Ok(()) => return Ok(v),
            Err(e) => println!("   ✗ {e}"),
        }
    }
}

fn ask_hidden(label: &str, check: impl Fn(&str) -> Result<(), String>) -> anyhow::Result<String> {
    loop {
        print!("   {label}: ");
        std::io::stdout().flush()?;
        let v = read_hidden()?;
        match check(&v) {
            Ok(()) => return Ok(v),
            Err(e) => println!("   ✗ {e}"),
        }
    }
}

fn not_empty(v: &str) -> Result<(), String> {
    if v.trim().is_empty() {
        Err("required".into())
    } else {
        Ok(())
    }
}

fn one_of(options: &'static [&'static str]) -> impl Fn(&str) -> Result<(), String> {
    move |v| {
        if options.contains(&v) {
            Ok(())
        } else {
            Err(format!("one of: {}", options.join(", ")))
        }
    }
}

fn agent_name(v: &str) -> Result<(), String> {
    let ok = !v.is_empty()
        && v.len() <= 64
        && v.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err("use a-z, 0-9 and '-' (people @mention the agent by it)".into())
    }
}

/// `latest_cli`: `None` when a CLI is active (nothing to install), else the suggested version.
fn ask_all(t: &Term, latest_cli: Option<Option<String>>) -> anyhow::Result<Answers> {
    t.step(1, 5, "Your company");
    t.hint("The slug becomes the company's address, folder and OS user (hq-<slug>).");
    let slug = ask("Company slug", None, |v| validate_slug(v).map_err(|e| e.to_string()))?;

    t.step(2, 5, "Claude account");
    t.hint("The billing account the company's agents run on.");
    let account = ask("Account name", Some("main"), |v| {
        if v.is_empty() || v.contains(char::is_whitespace) {
            Err("one word".into())
        } else {
            Ok(())
        }
    })?;
    let kind = match ask("Kind: [1] subscription  [2] API key", Some("1"), one_of(&["1", "2"]))?.as_str() {
        "2" => "api_key",
        _ => "subscription",
    }
    .to_owned();

    t.step(3, 5, "You, the admin");
    t.hint("You administer the instance and this company.");
    t.hint("Username: your local login. It keeps working when LDAP is down.");
    let username = auth::valid_username(&ask("Username", Some("admin"), |v| {
        auth::valid_username(v).map(|_| ()).map_err(|e| e.to_string())
    })?)?;
    let email = ask("E-mail", None, |v| {
        if v.contains('@') {
            Ok(())
        } else {
            Err("an e-mail address".into())
        }
    })?;
    let name = ask("Full name", None, not_empty)?;
    let password = loop {
        let p = ask_hidden("Password (12+ characters, hidden)", |v| {
            auth::check_new_password(v).map_err(|e| e.to_string())
        })?;
        if ask_hidden("Repeat password", |_| Ok(()))? == p {
            break p;
        }
        println!("   ✗ the two passwords differ, again please");
    };

    t.step(4, 5, "Agent token");
    let token = if kind == "api_key" {
        t.hint("An Anthropic API key (console.anthropic.com). Stored as company secret ANTHROPIC_API_KEY.");
        ask_hidden("API key (hidden)", not_empty)?
    } else {
        t.hint("On any machine with a browser run `claude setup-token` and paste the token here.");
        t.hint("Stored encrypted as company secret CLAUDE_CODE_OAUTH_TOKEN.");
        ask_hidden("Token (hidden)", not_empty)?
    };
    t.hint("You can add more credentials (API keys, subscription tokens) and set their order later under Admin → Claude access.");
    let cli_version = match latest_cli {
        None => None,
        Some(latest) => {
            t.hint("No claude CLI is installed yet. Enter takes the newest one; it stays until you update it.");
            Some(ask("claude CLI version", latest.as_deref(), not_empty)?)
        }
    };

    t.step(5, 5, "Your first agent");
    t.hint("It reports to you. You can rewrite its AGENT.md later in the Agents view.");
    let agent = ask("Agent name", Some("atlas"), agent_name)?;
    let agent_title = ask("Title", Some("CEO"), not_empty)?;
    let agent_role = ask(
        "Role (manager / reviewer / worker)",
        Some("manager"),
        one_of(agents::ROLES),
    )?;
    let agent_model = ask("Model (opus / sonnet / haiku)", Some("sonnet"), not_empty)?;

    Ok(Answers {
        slug,
        account,
        kind,
        username,
        email,
        name,
        password,
        token,
        cli_version,
        agent,
        agent_title,
        agent_role,
        agent_model,
    })
}

/// Runs a command; fails with its output when it does not succeed.
fn run_cmd(cmd: &mut Command, stdin: Option<&str>) -> anyhow::Result<String> {
    // Program and arguments only: Debug of a Command would also print its environment (the token).
    let what = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut child = cmd
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {what}"))?;
    if let Some(s) = stdin {
        let mut pipe = child.stdin.take().expect("piped");
        pipe.write_all(s.as_bytes())?;
        pipe.write_all(b"\n")?;
    }
    let out = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        bail!(
            "{what} failed ({}):\n{}{}",
            out.status,
            stdout,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(stdout)
}

fn user_add_args(a: &Answers) -> Vec<String> {
    [
        "user-add",
        &a.username,
        "--email",
        &a.email,
        "--name",
        &a.name,
        "--instance-admin",
    ]
    .map(String::from)
    .to_vec()
}

/// `hyperhq --config <path> admin <args>` as `user`.
fn admin_as(user: &str, config: &Path, args: &[&str]) -> Command {
    let exe = std::env::current_exe().unwrap_or_else(|_| "/usr/local/bin/hyperhq".into());
    let mut c = Command::new("runuser");
    c.args(["-u", user, "--"])
        .arg(exe)
        .arg("--config")
        .arg(config)
        .arg("admin")
        .args(args)
        // The children log to stderr, which is only shown when they fail.
        .env("RUST_LOG", "warn");
    c
}

/// The company's OS user and folder, as `ops/install.sh --company` makes them.
fn prepare_company_user(cfg: &Config, slug: &str) -> anyhow::Result<()> {
    let user = format!("hq-{slug}");
    let dir = cfg.company_dir(slug);
    let exists = Command::new("id")
        .arg(&user)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    if !exists {
        run_cmd(
            Command::new("useradd")
                .args(["--system", "--user-group", "--home-dir"])
                .arg(&dir)
                .args(["--shell", "/usr/sbin/nologin", &user]),
            None,
        )?;
    }
    let _ = run_cmd(Command::new("passwd").args(["--lock", &user]), None);
    run_cmd(
        Command::new("usermod").args(["--append", "--groups", "hyperhq-sock", &user]),
        None,
    )?;
    // The front reaches this worker's socket through the worker's own group.
    run_cmd(
        Command::new("usermod").args(["--append", "--groups", &user, "hyperhq"]),
        None,
    )?;
    run_cmd(
        Command::new("install")
            .args(["-d", "-m", "0700", "-o", &user, "-g", &user])
            .arg(&dir),
        None,
    )?;
    Ok(())
}

fn cleanup_hint(cfg: &Config, slug: &str) -> String {
    format!(
        "To start over: sudo systemctl disable --now hyperhq-front hyperhq-worker@{slug}; \
         sudo rm -rf {company}; sudo userdel hq-{slug}; sudo groupdel hq-{slug}; sudo rm -f {db}*  \
         (removes the instance database too; reinstall the CLI afterwards), then run `sudo hyperhq setup` again.",
        company = cfg.company_dir(slug).display(),
        db = cfg.instance_db().display(),
    )
}

pub async fn run(cfg: &Config, config_path: &Path) -> anyhow::Result<()> {
    let t = Term {
        color: std::io::stdout().is_terminal(),
    };
    println!("{}", t.paint("1;36", BANNER));
    println!(
        "{}",
        t.paint("2", "   a workplace for people and Claude agents · first-run setup\n")
    );
    // Before any question: with the sandbox off (and no `dev`) the company's worker would not start.
    cfg.check_sandbox()?;
    anyhow::ensure!(nix::unistd::geteuid().is_root(), "run it as root: sudo hyperhq setup");
    let config_path =
        std::fs::canonicalize(config_path).with_context(|| format!("reading {}", config_path.display()))?;
    let active_cli = fresh_instance(cfg)?;
    println!("   Five short steps: company, Claude account, you, the agent token, a first agent.");
    println!("   Nothing is written until you confirm at the end. Ctrl-C leaves without a trace.");

    let latest_cli = if active_cli.is_some() {
        None
    } else {
        // As `hyperhq`: the lookup keeps npm's files in the data directory.
        let out = run_cmd(&mut admin_as("hyperhq", &config_path, &["cli-latest"]), None);
        Some(out.ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
    };
    let a = ask_all(&t, latest_cli)?;

    println!("\n{}", t.paint("1", "   Summary"));
    println!("   company {}  ·  account {} ({})", a.slug, a.account, a.kind);
    println!("   admin   {} ({}) <{}>", a.name, a.username, a.email);
    println!(
        "   agent   {}, {} ({}, {})",
        a.agent, a.agent_title, a.agent_role, a.agent_model
    );
    match &a.cli_version {
        Some(v) => println!("   claude CLI {v} will be installed"),
        None => println!("   claude CLI: the installed one"),
    }
    let go = ask("Set it up? (y / n)", Some("y"), one_of(&["y", "n", "Y", "N"]))?;
    if go.eq_ignore_ascii_case("n") {
        println!("   Nothing was written.");
        return Ok(());
    }

    let user = a.os_user();
    t.step(1, 3, "Preparing and checking");
    prepare_company_user(cfg, &a.slug)?;
    t.ok(&format!("OS user {user} and {}", cfg.company_dir(&a.slug).display()));
    if cfg.sandbox == SandboxMode::Bwrap {
        let out = run_cmd(Command::new("sh").args(["-s", "--", &user]), Some(SANDBOX_CHECK))
            .context("the sandbox check failed; fix the host (see ops/README.md, Install)")?;
        anyhow::ensure!(
            out.contains("RESULT: sandbox feasible"),
            "the sandbox check did not pass:\n{out}"
        );
        t.ok("sandbox (bubblewrap) works for this company");
    } else {
        t.warn("dev = true with sandbox = \"off\": this company's agents are not isolated (development machines only)");
    }
    println!("   … a short test run with your token (up to a few minutes)");
    let mut cli = match &a.cli_version {
        Some(v) => admin_as("hyperhq", &config_path, &["cli-install", v]),
        None => admin_as("hyperhq", &config_path, &["cli-probe"]),
    };
    run_cmd(cli.env(a.token_name(), &a.token), None).context("the claude CLI test run with your token failed")?;
    t.ok("claude CLI answers with your token");

    t.step(2, 3, "Writing");
    let written = (|| -> anyhow::Result<()> {
        run_cmd(
            &mut admin_as("hyperhq", &config_path, &["account-add", &a.account, "--kind", &a.kind]),
            None,
        )?;
        t.ok(&format!("account {}", a.account));
        run_cmd(
            &mut admin_as(
                "hyperhq",
                &config_path,
                &["company-add", &a.slug, "--account", &a.account],
            ),
            None,
        )?;
        t.ok(&format!("company {}", a.slug));
        let out = run_cmd(
            &mut admin_as(
                "hyperhq",
                &config_path,
                &user_add_args(&a).iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            Some(&a.password),
        )?;
        let user_id = out.lines().last().unwrap_or("").trim().to_owned();
        anyhow::ensure!(!user_id.is_empty(), "user-add printed no id");
        t.ok(&format!("you ({}), instance admin", a.username));
        run_cmd(
            &mut admin_as(
                &user,
                &config_path,
                &["member-add", &a.slug, &user_id, "--name", &a.name, "--role", "admin"],
            ),
            None,
        )?;
        t.ok(&format!("you are admin of {}", a.slug));
        run_cmd(
            &mut admin_as(&user, &config_path, &["secret-set", &a.slug, a.token_name()]),
            Some(&a.token),
        )?;
        t.ok(&format!("secret {}", a.token_name()));
        // The same credential tests future CLI updates (System → claude CLI).
        run_cmd(
            &mut admin_as("hyperhq", &config_path, &["cli-token-set"]),
            Some(&a.token),
        )?;
        t.ok("token also checks future claude CLI updates");
        run_cmd(
            &mut admin_as(&user, &config_path, &["agent-add", &a.slug]),
            Some(&starter_agent(&a)),
        )?;
        t.ok(&format!("agent {} ({})", a.agent, a.agent_title));
        Ok(())
    })();
    if let Err(e) = written {
        println!("\n   {}", cleanup_hint(cfg, &a.slug));
        return Err(e);
    }

    t.step(3, 3, "Starting");
    let worker = format!("hyperhq-worker@{}", a.slug);
    run_cmd(
        Command::new("systemctl").args(["enable", "hyperhq-front", &worker]),
        None,
    )?;
    // The front joins the new worker's group only when it (re)starts.
    run_cmd(
        Command::new("systemctl").args(["restart", "hyperhq-front", &worker]),
        None,
    )?;
    let health = format!("http://{}/health", cfg.front.listen);
    let mut healthy = false;
    for _ in 0..30 {
        if reqwest::get(&health).await.is_ok_and(|r| r.status().is_success()) {
            healthy = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    if healthy {
        t.ok("front and worker are running");
    } else {
        t.warn(&format!(
            "{health} does not answer yet: journalctl -u hyperhq-front -u {worker}"
        ));
    }

    println!("{}", t.paint("1;33", OPEN_SIGN));
    println!();
    println!("   HyperHQ is open.");
    println!(
        "   UI      http://{} (or your https address, e.g. tailscale serve)",
        cfg.front.listen
    );
    println!("   Login   {}", a.username);
    println!("   Next    open Agents → {} → start a chat and say hello.", a.agent);
    println!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(dir: &Path) -> Config {
        toml::from_str(&format!(
            "data_dir = {:?}\nrun_dir = {:?}",
            dir.join("data"),
            dir.join("run")
        ))
        .unwrap()
    }

    /// A company set up with the sandbox off (and no `dev`) would get a worker that never starts.
    #[tokio::test]
    async fn setup_refuses_sandbox_off_before_asking() {
        let dir = tempfile::tempdir().unwrap();
        let e = run(&cfg(dir.path()), &dir.path().join("hyperhq.toml"))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("dev = true"), "{e:#}");
    }

    fn answers() -> Answers {
        Answers {
            slug: "home".into(),
            account: "main".into(),
            kind: "subscription".into(),
            username: "admin".into(),
            email: "ada@example.org".into(),
            name: "Ada Lovelace".into(),
            password: "correct horse battery".into(),
            token: "sk-test".into(),
            cli_version: None,
            agent: "atlas".into(),
            agent_title: "CEO".into(),
            agent_role: "manager".into(),
            agent_model: "sonnet".into(),
        }
    }

    #[test]
    fn user_add_args_carry_the_username() {
        assert_eq!(
            user_add_args(&answers()),
            [
                "user-add",
                "admin",
                "--email",
                "ada@example.org",
                "--name",
                "Ada Lovelace",
                "--instance-admin"
            ]
        );
    }

    #[test]
    fn starter_agent_is_a_valid_agent_md_reporting_to_the_admin() {
        let doc = agents::parse(&starter_agent(&answers())).unwrap();
        assert_eq!(doc.front.name, "atlas");
        assert_eq!(doc.front.title.as_deref(), Some("CEO"));
        assert_eq!(doc.front.role.as_deref(), Some("manager"));
        assert_eq!(doc.front.reports_to.as_deref(), Some("Ada Lovelace"));
        assert!(
            doc.front.secrets.is_empty(),
            "the CLI credential reaches runs without a listing"
        );
        assert!(doc.prompt.contains("ask Ada Lovelace"));
    }

    #[test]
    fn token_name_follows_the_account_kind() {
        let mut a = answers();
        assert_eq!(a.token_name(), "CLAUDE_CODE_OAUTH_TOKEN");
        a.kind = "api_key".into();
        assert_eq!(a.token_name(), "ANTHROPIC_API_KEY");
    }

    #[test]
    fn only_a_fresh_instance_is_set_up() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        assert_eq!(fresh_instance(&cfg).unwrap(), None, "no instance.db yet");
        crate::front::add_account(&cfg, "main", "subscription").unwrap();
        assert_eq!(fresh_instance(&cfg).unwrap(), None, "an account alone is still fresh");
        crate::front::add_company(&cfg, "home", "main").unwrap();
        assert!(fresh_instance(&cfg).is_err());
    }

    #[test]
    fn a_user_alone_makes_the_instance_not_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        crate::front::add_user(&cfg, "ada", "ada@example.org", "Ada", "correct horse battery", true).unwrap();
        assert!(fresh_instance(&cfg).is_err());
    }

    #[test]
    fn company_admin_commands_set_up_member_secret_and_agent() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        let a = answers();
        member_add(&cfg, "home", "u1", "Ada Lovelace", "admin").unwrap();
        assert!(member_add(&cfg, "home", "u1", "Ada", "boss").is_err());
        secret_set(&cfg, "home", "CLAUDE_CODE_OAUTH_TOKEN", "sk-test").unwrap();
        assert_eq!(agent_add(&cfg, "home", &starter_agent(&a)).unwrap(), "atlas");
        assert!(agent_add(&cfg, "home", &starter_agent(&a)).is_err(), "names are unique");

        let c = open(&cfg.company_db("home"), COMPANY_MIGRATIONS).unwrap();
        let role: String = c
            .query_row("SELECT role FROM members WHERE user_id='u1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(role, "admin");
        // The first admin (the Owner) leads "General"; a second admin joins it, nothing more.
        member_add(&cfg, "home", "u2", "Bob", "admin").unwrap();
        let general = departments::get(&c, "general").unwrap().unwrap();
        assert_eq!(
            (general.lead_user_id.as_deref(), general.members),
            (Some("u1"), vec!["u1".to_owned(), "u2".to_owned()])
        );
        let vault = Vault::open(&cfg.company_dir("home").join("secret.key")).unwrap();
        assert_eq!(
            vault
                .read(&c, "CLAUDE_CODE_OAUTH_TOKEN", Who::SYSTEM)
                .unwrap()
                .as_deref(),
            Some("sk-test")
        );
        let reports_to: String = c
            .query_row("SELECT reports_to FROM agents WHERE name='atlas'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(reports_to, "Ada Lovelace");
    }

    #[test]
    fn agent_names_follow_the_mention_rules() {
        assert!(agent_name("atlas-2").is_ok());
        assert!(agent_name("Atlas").is_err());
        assert!(agent_name("").is_err());
    }
}
