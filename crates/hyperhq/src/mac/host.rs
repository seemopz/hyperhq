//! The Mac the client runs on, and the way from it into the VM.

use std::cell::Cell;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use super::render::{self, quote};

/// What the client remembers about one VM (`~/.config/hyperhq/mac/<vm>/mac.toml`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: String,
    pub image: String,
    /// `Some(false)`: the owner declined Softnet.
    pub softnet: Option<bool>,
    /// This client created the VM, or the owner said yes to setting it up.
    pub ours: bool,
    /// The VM was cloned and not yet sized.
    pub unsized_vm: bool,
}

pub struct Host {
    pub home: PathBuf,
    pub vm: String,
    /// `~/.config/hyperhq/mac/<vm>`: config, SSH key and the VM's host key.
    pub dir: PathBuf,
    pub files: PathBuf,
    pub grant_timeout: Duration,
    pub config: Config,
}

/// Text from the VM before it reaches the owner's terminal: no escape sequences.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// What a program printed; its error output is part of the failure.
fn finish(program: &str, out: Output) -> anyhow::Result<Vec<u8>> {
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = if said.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout)
        } else {
            said
        };
        bail!("{program} failed ({}): {}", out.status, printable(said.trim()));
    }
    Ok(out.stdout)
}

/// Runs a program with `stdin` and returns the bytes it printed.
pub fn output(program: &str, args: &[&str], stdin: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let mut pipe = child.stdin.take().context("no stdin")?;
    let out = std::thread::scope(|s| {
        // A program that reads nothing closes the pipe: its exit status says what happened.
        s.spawn(move || {
            let _ = pipe.write_all(stdin);
        });
        child.wait_with_output()
    })?;
    finish(program, out)
}

pub fn feed(program: &str, args: &[&str], stdin: &[u8]) -> anyhow::Result<String> {
    Ok(String::from_utf8_lossy(&output(program, args, stdin)?).into_owned())
}

pub fn run(program: &str, args: &[&str]) -> anyhow::Result<String> {
    feed(program, args, b"")
}

pub fn succeeds(program: &str, args: &[&str]) -> bool {
    run(program, args).is_ok()
}

/// For programs the owner watches or answers (`sudo` asks for a password on the terminal).
pub fn show(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("starting {program}"))?;
    anyhow::ensure!(status.success(), "{program} failed ({status})");
    Ok(())
}

/// One line the owner types; `None` at the end of input.
pub fn ask(question: &str) -> anyhow::Result<Option<String>> {
    print!("{question} ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line)?;
    Ok((read > 0).then(|| line.trim().to_owned()))
}

/// Only a typed `yes` is one.
pub fn confirm(question: &str) -> anyhow::Result<bool> {
    Ok(ask(&format!("{question} Type yes:"))?.as_deref() == Some("yes"))
}

/// Polls until `done` says so.
pub fn wait(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) -> anyhow::Result<()> {
    let begun = Instant::now();
    loop {
        if done() {
            return Ok(());
        }
        anyhow::ensure!(begun.elapsed() < timeout, "gave up waiting for {what}");
        std::thread::sleep(Duration::from_secs(2));
    }
}

impl Host {
    pub fn open(opts: super::Opts) -> anyhow::Result<Host> {
        let vm = opts.vm;
        anyhow::ensure!(
            !nix::unistd::geteuid().is_root(),
            "run this as yourself, not with sudo: it asks for your password where it needs it"
        );
        anyhow::ensure!(
            !vm.is_empty()
                && !vm.starts_with('-')
                && vm.len() <= 40
                && vm.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "a VM name has letters, digits and `-` only: {vm:?}"
        );
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        let dir = home.join(".config/hyperhq/mac").join(&vm);
        let config = match std::fs::read_to_string(dir.join("mac.toml")) {
            Ok(text) => toml::from_str(&text).context("reading mac.toml")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).context("reading mac.toml"),
        };
        let files = match opts.files {
            Some(f) => f,
            // Resolved: a link to the program (in ~/.local/bin, say) is not the release's folder.
            None => std::env::current_exe()?
                .canonicalize()?
                .parent()
                .context("no program folder")?
                .to_owned(),
        };
        Ok(Host {
            home,
            vm,
            dir,
            files,
            grant_timeout: Duration::from_secs(opts.grant_timeout),
            config,
        })
    }

    pub fn save(&self) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join("mac.toml"), toml::to_string(&self.config)?)?;
        Ok(())
    }

    pub fn path(&self, relative: &str) -> String {
        self.home.join(relative).display().to_string()
    }

    /// The client's own Tart, whatever else is installed.
    pub fn tart(&self) -> String {
        self.path(".local/bin/tart")
    }

    pub fn tart_list(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        Ok(serde_json::from_str(&run(
            &self.tart(),
            &["list", "--format", "json"],
        )?)?)
    }

    /// `running`, `stopped`, `suspended`; `None`: there is no such VM.
    pub fn state(&self) -> anyhow::Result<Option<String>> {
        Ok(self
            .tart_list()?
            .iter()
            .find(|v| v["Source"] == "local" && v["Name"] == self.vm.as_str())
            .map(|v| v["State"].as_str().unwrap_or("unknown").to_owned()))
    }

    pub fn ip(&self, wait_secs: u32) -> anyhow::Result<String> {
        let ip = run(&self.tart(), &["ip", &self.vm, "--wait", &wait_secs.to_string()])
            .with_context(|| format!("the VM has no address (see {})", self.dir.join("vm.log").display()))?;
        let ip = ip.trim().to_owned();
        ip.parse::<std::net::IpAddr>()
            .with_context(|| format!("tart ip printed {ip:?}"))?;
        Ok(ip)
    }

    pub fn agent_file(&self) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", render::agent_label(&self.vm)))
    }

    /// Whether the LaunchAgent that starts the VM does so behind Softnet.
    pub fn filtered(&self) -> bool {
        std::fs::read_to_string(self.agent_file()).is_ok_and(|p| p.contains("--net-softnet-allow"))
    }

    fn service(&self) -> (String, String) {
        let domain = format!("gui/{}", nix::unistd::getuid());
        let service = format!("{domain}/{}", render::agent_label(&self.vm));
        (domain, service)
    }

    /// What the VM may reach besides the internet: the server and Tailscale's DNS.
    fn allowed(&self) -> anyhow::Result<Vec<String>> {
        use std::net::ToSocketAddrs;
        let url = reqwest::Url::parse(&self.config.server).context("the server's address")?;
        let name = url.host_str().context("the server has no host name")?;
        let mut allow: Vec<String> = (name, url.port_or_known_default().unwrap_or(443))
            .to_socket_addrs()
            .with_context(|| format!("looking up {name}"))?
            .filter(|a| a.is_ipv4())
            .map(|a| format!("{}/32", a.ip()))
            .collect();
        anyhow::ensure!(!allow.is_empty(), "{name} has no IPv4 address");
        allow.dedup();
        allow.push("100.100.100.100/32".to_owned());
        Ok(allow)
    }

    /// Writes the LaunchAgent and starts the VM with it. The server's address is looked up again
    /// each time.
    pub fn launch(&self, window: bool) -> anyhow::Result<()> {
        let allow = match self.config.softnet {
            Some(true) => Some(self.allowed()?),
            _ => None,
        };
        let log = self.dir.join("vm.log").display().to_string();
        let plist = render::launch_agent(&self.vm, &self.tart(), &log, allow.as_deref(), window);
        let file = self.agent_file();
        std::fs::create_dir_all(file.parent().context("no LaunchAgents folder")?)?;
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(&file, plist)?;
        let (domain, service) = self.service();
        let _ = run("launchctl", &["bootout", &service]);
        run("launchctl", &["enable", &service])?;
        run("launchctl", &["bootstrap", &domain, &file.display().to_string()])?;
        Ok(())
    }

    /// Takes the LaunchAgent out of launchd, so the VM does not start at the next login either.
    pub fn unlaunch(&self) {
        let (_, service) = self.service();
        let _ = run("launchctl", &["disable", &service]);
        let _ = run("launchctl", &["bootout", &service]);
    }

    fn keychain_item(&self) -> String {
        format!("dev.hyperhq.mac.{}", self.vm)
    }

    pub fn stored_password(&self) -> Option<String> {
        let item = self.keychain_item();
        let out = run("security", &["find-generic-password", "-a", "admin", "-s", &item, "-w"]).ok()?;
        Some(out.trim_end_matches('\n').to_owned()).filter(|p| !p.is_empty())
    }

    /// Into the login keychain, through stdin: an argument could be read with `ps`.
    pub fn store_password(&self, password: &str) -> anyhow::Result<()> {
        let line = format!(
            "add-generic-password -U -a admin -s {} -w {password}\n",
            self.keychain_item()
        );
        feed("security", &["-i"], line.as_bytes())?;
        anyhow::ensure!(
            self.stored_password().as_deref() == Some(password),
            "the keychain did not keep the VM's password"
        );
        Ok(())
    }

    pub fn forget_password(&self) {
        let item = self.keychain_item();
        let _ = run("security", &["delete-generic-password", "-a", "admin", "-s", &item]);
    }

    pub fn ssh_key(&self) -> PathBuf {
        self.dir.join("id_ed25519")
    }
}

/// The VM over SSH, as `admin`.
pub struct Vm<'a> {
    host: &'a Host,
    pub ip: String,
    /// The image's passwordless sudo is still there.
    free_sudo: Cell<bool>,
}

impl<'a> Vm<'a> {
    pub fn new(host: &'a Host, ip: String) -> Vm<'a> {
        Vm {
            host,
            ip,
            free_sudo: Cell::new(false),
        }
    }

    /// Looks whether `sudo` still works without a password.
    pub fn look_at_sudo(&self) {
        self.free_sudo.set(self.test("/usr/bin/sudo -n /usr/bin/true"));
    }

    fn ssh(&self, remote: &str, stdin: &[u8]) -> anyhow::Result<String> {
        let key = self.host.ssh_key().display().to_string();
        // Options are split at spaces: a home folder with one needs the quotes.
        let known = format!("UserKnownHostsFile=\"{}\"", self.host.dir.join("known_hosts").display());
        let alias = format!("HostKeyAlias={}", self.host.vm);
        let target = format!("admin@{}", self.ip);
        let mut args = vec!["-F", "/dev/null", "-i", &key];
        for o in [
            "BatchMode=yes",
            "IdentitiesOnly=yes",
            "ForwardAgent=no",
            "StrictHostKeyChecking=accept-new",
            "ConnectTimeout=10",
            "ServerAliveInterval=15",
            &known,
            &alias,
        ] {
            args.extend(["-o", o]);
        }
        args.extend([target.as_str(), remote]);
        feed("ssh", &args, stdin)
    }

    /// Runs a script as `admin`.
    pub fn sh(&self, script: &str) -> anyhow::Result<String> {
        self.ssh(&format!("/bin/sh -c {}", quote(script)), b"")
    }

    pub fn test(&self, script: &str) -> bool {
        self.sh(script).is_ok()
    }

    /// Runs a script as root. The password goes through stdin, ahead of `stdin`.
    pub fn root(&self, script: &str, stdin: &[u8]) -> anyhow::Result<String> {
        let script = quote(script);
        if self.free_sudo.get() {
            return self.ssh(&format!("/usr/bin/sudo -n /bin/sh -c {script}"), stdin);
        }
        let password = self
            .host
            .stored_password()
            .context("the VM's password is not in the keychain: hyperhq mac reset")?;
        let mut input = format!("{password}\n").into_bytes();
        input.extend_from_slice(stdin);
        self.ssh(&format!("/usr/bin/sudo -k -S -p '' /bin/sh -c {script}"), &input)
    }
}

/// The names in a folder that must be there before anything starts.
pub fn require_files(folder: &Path, names: &[&str]) -> anyhow::Result<()> {
    for name in names {
        anyhow::ensure!(
            folder.join(name).exists(),
            "{} is not in {}: run the `hyperhq` from the unpacked macOS release",
            name,
            folder.display()
        );
    }
    Ok(())
}
