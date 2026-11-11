//! Instance configuration, read from one TOML file shared by the front and all workers.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub data_dir: PathBuf,
    pub run_dir: PathBuf,
    #[serde(default)]
    pub front: FrontConfig,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default = "default_claude_bin")]
    pub claude_bin: PathBuf,
    #[serde(default = "default_tick_ms")]
    pub tick_ms: u64,
    /// Length of one minute in agent limits (`silence_timeout_min`, `max_run_min`). Only tests change it.
    #[serde(default = "default_limit_minute_ms")]
    pub limit_minute_ms: u64,
    /// Days after `done`/`cancelled` before a task folder is removed (results are copied first).
    #[serde(default = "default_cleanup_days")]
    pub task_cleanup_days: u32,
    /// Days a finished run's full protocol (every stream line) is kept; its report, outcome and
    /// usage stay for good. 0 keeps protocols for ever.
    #[serde(default = "default_protocol_keep_days")]
    pub protocol_keep_days: u32,
    /// On stop, running runs get this long to finish before they are interrupted and requeued.
    /// Keep it below the worker unit's `TimeoutStopSec`.
    #[serde(default = "default_drain_secs")]
    pub drain_secs: u64,
    /// `bwrap` on servers (Linux with unprivileged user namespaces); `off` only together with `dev`.
    #[serde(default)]
    pub sandbox: crate::run::sandbox::SandboxMode,
    /// A development machine: allows `sandbox = "off"`. Never set on a server.
    #[serde(default)]
    pub dev: bool,
    #[serde(default = "default_bwrap")]
    pub bwrap_path: PathBuf,
    /// Group of the front's internal socket, so workers (other OS users) can reach it.
    #[serde(default)]
    pub front_socket_group: Option<String>,
    /// Shell command installing a CLI version; `{dir}` and `{version}` are replaced.
    #[serde(default = "default_cli_installer")]
    pub cli_installer: String,
    /// Shell command printing the newest published CLI version; the front runs it daily. Empty
    /// turns the check off.
    #[serde(default = "default_cli_latest")]
    pub cli_latest: String,
    /// Model of the probe run that must pass before a CLI version is activated.
    #[serde(default = "default_probe_model")]
    pub cli_probe_model: String,
    /// The built web UI (`web/dist`).
    #[serde(default = "default_web_dir")]
    pub web_dir: PathBuf,
    /// Notification channels of the instance (spec §12).
    #[serde(default)]
    pub notify: crate::notify::NotifyConfig,
    /// Sign-in through LDAP (LLDAP) besides local passwords (spec §14).
    #[serde(default)]
    pub ldap: Option<crate::ldap::LdapConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FrontConfig {
    pub listen: SocketAddr,
    /// Mark the session cookie `Secure`. On by default: behind `tailscale serve` the browser
    /// speaks HTTPS even though the front listens on loopback. Off only for plain-HTTP setups.
    pub secure_cookies: bool,
}

impl Default for FrontConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 8470)),
            secure_cookies: true,
        }
    }
}

/// Concurrency limits (spec §6.2): one run per agent, 4 task runs, 2 chats.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    pub per_agent: u32,
    pub global_tasks: u32,
    pub chat_pool: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_agent: 1,
            global_tasks: 4,
            chat_pool: 2,
        }
    }
}

fn default_claude_bin() -> PathBuf {
    PathBuf::from("claude")
}

fn default_tick_ms() -> u64 {
    1000
}

fn default_web_dir() -> PathBuf {
    PathBuf::from("/usr/local/share/hyperhq/web")
}

fn default_cli_installer() -> String {
    // -g puts the binary at {dir}/bin/claude. Scripts are allowed: the package may fetch its native
    // binary in a postinstall step.
    "npm install -g --prefix {dir} @anthropic-ai/claude-code@{version}".into()
}

fn default_cli_latest() -> String {
    "npm view @anthropic-ai/claude-code version".into()
}

fn default_probe_model() -> String {
    "claude-haiku-5-5".into()
}

fn default_bwrap() -> PathBuf {
    PathBuf::from("/usr/bin/bwrap")
}

fn default_cleanup_days() -> u32 {
    14
}

fn default_protocol_keep_days() -> u32 {
    60
}

fn default_drain_secs() -> u64 {
    120
}

fn default_limit_minute_ms() -> u64 {
    60_000
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if let Some(l) = &cfg.ldap {
            ensure!(
                l.groups.iter().all(|g| matches!(g.role.as_str(), "member" | "admin")),
                "ldap.groups: role must be member or admin"
            );
        }
        Ok(cfg)
    }

    /// Configuration errors the front would otherwise only hit while starting (and retry forever).
    pub fn check_front(&self) -> anyhow::Result<()> {
        crate::uds::check_path_len(&self.front_socket())?;
        if let Some(name) = &self.front_socket_group {
            // A failing lookup (e.g. NSS down) may heal: only a group that is not there is an error here.
            if matches!(nix::unistd::Group::from_name(name), Ok(None)) {
                bail!("front_socket_group {name:?} does not exist");
            }
        }
        let n = &self.notify;
        let smtp_pw = n.smtp.as_ref().and_then(|s| s.password_file.as_deref());
        for file in [n.telegram_bot_token_file.as_deref(), smtp_pw].into_iter().flatten() {
            crate::notify::read_secret(file)?;
        }
        Ok(())
    }

    /// Spec §11: an unsandboxed run can read `company.db` and `secret.key`, so a worker runs
    /// without the sandbox only on a machine marked `dev`.
    pub fn check_sandbox(&self) -> anyhow::Result<()> {
        ensure!(
            self.sandbox != crate::run::sandbox::SandboxMode::Off || self.dev,
            "sandbox is off: agent runs would not be isolated from each other or from company.db and \
             secret.key. Set sandbox = \"bwrap\" (run ops/spikes/sandbox-check.sh first), or dev = true \
             on a development machine"
        );
        if self.sandbox == crate::run::sandbox::SandboxMode::Bwrap {
            let dir = self.data_dir.canonicalize().unwrap_or_else(|_| self.data_dir.clone());
            if let Some(sys) = crate::run::sandbox::SYSTEM_RO.iter().find(|s| dir.starts_with(s)) {
                bail!(
                    "data_dir {} lies under {sys}, which the sandbox mounts read-only into every run: \
                     agents could read company.db and secret.key. Use a data_dir elsewhere, e.g. \
                     /var/lib/hyperhq",
                    self.data_dir.display()
                );
            }
        }
        Ok(())
    }

    pub fn instance_db(&self) -> PathBuf {
        self.data_dir.join("instance.db")
    }

    pub fn company_dir(&self, slug: &str) -> PathBuf {
        self.data_dir.join("companies").join(slug)
    }

    pub fn company_db(&self, slug: &str) -> PathBuf {
        self.company_dir(slug).join("company.db")
    }

    pub fn task_dir(&self, slug: &str, task_id: &str) -> PathBuf {
        self.company_dir(slug).join("tasks").join(task_id)
    }

    pub fn worker_socket(&self, slug: &str) -> PathBuf {
        self.run_dir.join(format!("{slug}.sock"))
    }

    /// The socket agents' MCP bridges use; the only HyperHQ socket inside the sandbox.
    pub fn worker_mcp_socket(&self, slug: &str) -> PathBuf {
        self.run_dir.join(format!("{slug}.mcp.sock"))
    }

    pub fn cli_dir(&self, version: &str) -> PathBuf {
        self.data_dir.join("cli").join(version)
    }

    pub fn front_socket(&self) -> PathBuf {
        self.run_dir.join("front.sock")
    }
}

/// Ends the process over a configuration the operator must fix: 78 (EX_CONFIG), which the units'
/// `RestartPreventExitStatus=` keeps systemd from restarting.
pub fn exit(e: impl std::fmt::Display) -> ! {
    eprintln!("Error: {e:#}");
    std::process::exit(78)
}

/// Company slugs become paths and OS user names, so they are kept strict.
pub fn validate_slug(slug: &str) -> anyhow::Result<()> {
    let mut chars = slug.chars();
    let ok = slug.len() <= 32
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        bail!("invalid slug {slug:?}: use a-z, 0-9 and '-', start with a letter, at most 32 characters");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let c: Config = toml::from_str("data_dir = \"/d\"\nrun_dir = \"/r\"").unwrap();
        assert_eq!(c.limits.per_agent, 1);
        assert_eq!(c.limits.global_tasks, 4);
        assert_eq!(c.limits.chat_pool, 2);
        assert_eq!(c.front.listen.to_string(), "127.0.0.1:8470");
        assert_eq!(c.company_db("home"), PathBuf::from("/d/companies/home/company.db"));
        assert_eq!(c.worker_socket("home"), PathBuf::from("/r/home.sock"));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Config>("data_dir='/d'\nrun_dir='/r'\nlisten_port=1").is_err());
    }

    #[test]
    fn example_config_parses_with_and_without_its_commented_sections() {
        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/hyperhq.toml.example")).unwrap();
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!(c.drain_secs, 120);
        let setting = |l: &str| {
            l.starts_with('[')
                || l.split_once(" = ")
                    .is_some_and(|(k, _)| k.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        };
        let uncommented: String = text
            .lines()
            .map(|l| l.strip_prefix("# ").filter(|r| setting(r)).unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        let c: Config = toml::from_str(&uncommented).unwrap();
        assert!(c.ldap.is_some() && c.notify.smtp.is_some(), "{uncommented}");
    }

    const LDAP_BASE: &str = "data_dir='/d'\nrun_dir='/r'\n[ldap]\nurl='ldap://x'\nbind_dn='uid=a'\nbind_password_file='/p'\nbase_dn='ou=p'\n[[ldap.groups]]\ngroup='cn=g'\n";

    fn load(text: &str) -> anyhow::Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("hyperhq.toml");
        std::fs::write(&f, text).unwrap();
        Config::load(&f)
    }

    #[test]
    fn ldap_viewer_role_is_rejected() {
        let e = load(&format!("{LDAP_BASE}role='viewer'")).unwrap_err();
        assert!(format!("{e:#}").contains("member or admin"), "{e:#}");
        assert!(load(&format!("{LDAP_BASE}role='admin'")).is_ok());
    }

    #[test]
    fn ldap_company_field_is_rejected() {
        assert!(load(&format!("{LDAP_BASE}company='x'\nrole='member'")).is_err());
    }

    #[test]
    fn sandbox_off_needs_dev() {
        let base = "data_dir='/d'\nrun_dir='/r'\n";
        let c: Config = toml::from_str(base).unwrap();
        assert!(!c.dev);
        let e = format!("{:#}", c.check_sandbox().unwrap_err());
        assert!(e.contains("sandbox = \"bwrap\"") && e.contains("dev = true"), "{e}");
        let c: Config = toml::from_str(&format!("{base}dev = true")).unwrap();
        assert!(c.check_sandbox().is_ok());
        let c: Config = toml::from_str(&format!("{base}sandbox = \"bwrap\"")).unwrap();
        assert!(c.check_sandbox().is_ok());
    }

    #[test]
    fn sandbox_refuses_a_data_dir_under_a_system_path() {
        let c: Config = toml::from_str("data_dir='/opt/hyperhq'\nrun_dir='/r'\nsandbox = \"bwrap\"").unwrap();
        let e = format!("{:#}", c.check_sandbox().unwrap_err());
        assert!(e.contains("/opt/hyperhq lies under /opt"), "{e}");
    }

    #[test]
    fn slug_rules() {
        assert!(validate_slug("home").is_ok());
        assert!(validate_slug("team-2").is_ok());
        for bad in ["", "Home", "1home", "a/b", "../x", &"a".repeat(33)] {
            assert!(validate_slug(bad).is_err(), "{bad}");
        }
    }
}
