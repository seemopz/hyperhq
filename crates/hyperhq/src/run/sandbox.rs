//! The per-run sandbox (spec §7): on Linux, runs execute inside bubblewrap and see only their task
//! folder, their agent's memory, their private run directory (prompt, settings, token, secrets,
//! CLI config), HyperHQ's MCP socket and a read-only system. Verified flags: docs/spikes/sandbox.md.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// No isolation between agents of a company (dev machines, hosts without user namespaces).
    /// Reported in `/health`, never silent.
    #[default]
    Off,
    Bwrap,
}

#[derive(Debug, Clone)]
pub struct SandboxPlan {
    pub bwrap: PathBuf,
    pub task_dir: PathBuf,
    pub memory_dir: PathBuf,
    pub private_dir: PathBuf,
    pub mcp_socket: Option<PathBuf>,
    /// Extra read-only paths, e.g. the CLI's install directory and the hyperhq binary.
    pub ro_paths: Vec<PathBuf>,
    /// Extra writable paths: the project's folder.
    pub rw_paths: Vec<PathBuf>,
    /// Directories hidden behind an empty read-only tmpfs: `.claude/` in the folders the agent
    /// writes, so no run loads settings (hooks, env) another agent planted there.
    pub masks: Vec<PathBuf>,
    pub workdir: PathBuf,
}

/// System paths every run may read.
pub(crate) const SYSTEM_RO: &[&str] = &[
    "/usr",
    "/etc/ssl",
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
    "/etc/ca-certificates",
    // Debian links tools like awk through here (/usr/bin/awk -> /etc/alternatives/awk -> mawk).
    "/etc/alternatives",
    "/opt",
];

fn push(args: &mut Vec<OsString>, parts: &[&dyn AsRef<std::ffi::OsStr>]) {
    args.extend(parts.iter().map(|p| p.as_ref().to_owned()));
}

/// The bwrap arguments that run `program args…` inside the plan. Paths that do not exist on this
/// host are skipped (`--ro-bind-try`), so the same plan works on slightly different systems.
pub fn bwrap_args(plan: &SandboxPlan, program: &Path, program_args: &[OsString]) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    push(
        &mut a,
        // No --new-session: the CLI must stay in the process group the supervisor signals, so
        // SIGINT reaches it directly (bwrap does not forward signals). Runs have no terminal.
        &[&"--unshare-all", &"--share-net", &"--die-with-parent"],
    );
    for p in SYSTEM_RO {
        push(&mut a, &[&"--ro-bind-try", p, p]);
    }
    // Merged-/usr systems link these into /usr.
    for (link, target) in [
        ("/bin", "usr/bin"),
        ("/sbin", "usr/sbin"),
        ("/lib", "usr/lib"),
        ("/lib64", "usr/lib64"),
    ] {
        push(&mut a, &[&"--symlink", &target, &link]);
    }
    push(&mut a, &[&"--proc", &"/proc", &"--dev", &"/dev", &"--tmpfs", &"/tmp"]);
    for p in &plan.ro_paths {
        push(&mut a, &[&"--ro-bind-try", p, p]);
    }
    for p in [&plan.task_dir, &plan.memory_dir, &plan.private_dir]
        .into_iter()
        .chain(&plan.rw_paths)
    {
        push(&mut a, &[&"--bind", p, p]);
    }
    if let Some(sock) = &plan.mcp_socket {
        push(&mut a, &[&"--bind", sock, sock]);
    }
    for m in &plan.masks {
        push(&mut a, &[&"--tmpfs", m, &"--remount-ro", m]);
    }
    push(&mut a, &[&"--chdir", &plan.workdir, &"--"]);
    a.push(program.as_os_str().to_owned());
    a.extend(program_args.iter().cloned());
    a
}

/// The path bwrap will exec for `program`, refused when it cannot start: bwrap would only report a
/// failed `execvp`. The path and, for a link, its target must lie in a read-only mount. The worker
/// leaves a CLI directory out when it holds the company's data.
pub fn check_program(plan: &SandboxPlan, program: &Path, path_env: &str) -> anyhow::Result<PathBuf> {
    // As execvp does inside bwrap: a bare name goes through PATH, a relative path starts at the workdir.
    let exec = if program.components().count() > 1 {
        plan.workdir.join(program)
    } else {
        std::env::split_paths(path_env)
            .map(|d| d.join(program))
            .find(|c| c.is_file())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "the Claude CLI {} was not found in PATH ({path_env})",
                    program.display()
                )
            })?
    };
    let real = exec.canonicalize().unwrap_or_else(|_| exec.clone());
    for p in [&exec, &real] {
        // Resolved mounts as well: the host may reach a mount through a link (/home -> /var/home).
        let visible = SYSTEM_RO
            .iter()
            .chain(&["/bin", "/sbin", "/lib", "/lib64"])
            .map(Path::new)
            .chain(plan.ro_paths.iter().map(PathBuf::as_path))
            .any(|m| p.starts_with(m) || m.canonicalize().is_ok_and(|m| p.starts_with(m)));
        anyhow::ensure!(
            visible,
            "the Claude CLI {}{} cannot start in the sandbox: its directory {} is not mounted into runs \
             (a directory that contains the company's data never is). Point claude_bin at a CLI \
             installed elsewhere, e.g. under /usr/local, or install one with `hyperhq admin cli-install`",
            exec.display(),
            if p == &exec {
                String::new()
            } else {
                format!(" (a link to {})", real.display())
            },
            p.parent().and_then(Path::parent).unwrap_or(p).display()
        );
    }
    Ok(exec)
}

/// The paths of one run on a macOS runner, for its Seatbelt profile (mac remote runner design).
#[derive(Debug, Clone)]
pub struct MacPaths {
    /// The runner user's home; its `hyperhq/` holds the token and every run's folders.
    pub home: PathBuf,
    /// The run's private folder (prompt, settings, token, secrets, CLI config, tmp).
    pub run_dir: PathBuf,
    /// The task's (or chat's) folder.
    pub work_dir: PathBuf,
    /// Where the CLI works: the task folder or its `repo/`.
    pub workdir: PathBuf,
    pub memory_dir: PathBuf,
    /// Extra writable paths.
    pub rw_paths: Vec<PathBuf>,
}

/// Toolchains and caches below the home that runs may write (shared by all runs in the VM; spec:
/// accepted, `reset` restores the image). Homebrew is not one of them: login shells load it.
const MAC_TOOLCHAINS: &[&str] = &[
    "Library/Developer",
    "Library/Caches",
    ".cargo",
    ".rustup",
    ".npm",
    "Library/pnpm",
    ".cache",
    ".local/share/mise",
];

fn sbpl(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{s}\"")
}

/// The Seatbelt profile of one run: SBPL, where the last matching rule wins. Everything may be
/// read and run (Simulator, LaunchServices and the Accessibility API need the open default) except
/// other runs' folders, the runner token and `.ssh`; writes go only to the run's own folders, the
/// shared toolchains and caches, the user's temp and cache dirs (`TMP`/`CACHE` parameters) and
/// the terminals Xcode's tools open; `.claude` stays unwritable. Only SIGKILL leaves the sandbox:
/// `xcodebuild test` hangs when it cannot end `xctest`, which runs outside. The launcher
/// (slice S4b-2) starts a killed runner again, but not one frozen with SIGSTOP, which would also
/// stop no run any more.
pub fn seatbelt_profile(m: &MacPaths) -> String {
    let data = m.home.join("hyperhq");
    let sub = |p: &Path| format!("(subpath {})", sbpl(p));
    let own: Vec<String> = [&m.run_dir, &m.work_dir, &m.memory_dir]
        .into_iter()
        .chain(&m.rw_paths)
        .map(|p| sub(p))
        .collect();
    let tools: Vec<String> = MAC_TOOLCHAINS.iter().map(|t| sub(&m.home.join(t))).collect();
    let parents = ["runs", "tasks", "chats", "memory"].map(|d| data.join(d));
    let closed: Vec<String> = parents
        .iter()
        .map(|d| sub(d))
        .chain(
            ["token", "runner.toml", "runner.lock", "runner.log"]
                .iter()
                .map(|f| format!("(literal {})", sbpl(&data.join(f)))),
        )
        .chain(["pids", "clones", "baselines"].iter().map(|d| sub(&data.join(d))))
        // The runner user's own credentials (ssh, gh, git, netrc) stay out of reach of runs.
        .chain([sub(&m.home.join(".ssh")), sub(&m.home.join(".config/gh"))])
        .chain(
            [
                ".git-credentials",
                ".netrc",
                ".cargo/credentials",
                ".cargo/credentials.toml",
            ]
            .iter()
            .map(|f| format!("(literal {})", sbpl(&m.home.join(f)))),
        )
        .collect();
    let mut masks = vec![m.work_dir.join(".claude")];
    if m.workdir != m.work_dir {
        masks.push(m.workdir.join(".claude"));
    }
    let masks: Vec<String> = masks.iter().map(|p| sub(p)).collect();
    let mut p = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    p.push_str("(allow file-write*\n");
    for r in own.iter().chain(&tools) {
        p.push_str(&format!("    {r}\n"));
    }
    p.push_str("    (subpath (param \"TMP\")) (subpath (param \"CACHE\"))\n");
    p.push_str(
        "    (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\") (literal \"/dev/ptmx\")\n",
    );
    p.push_str("    (literal \"/dev/stdout\") (literal \"/dev/stderr\") (regex #\"^/dev/fd/[0-9]+$\")\n");
    p.push_str("    (regex #\"^/dev/ttys[0-9]+$\"))\n");
    p.push_str(&format!(
        "(deny file-read* file-write*\n    {})\n",
        closed.join("\n    ")
    ));
    // These four folders themselves, not what is in them: cd and realpath look at every parent of
    // the run's own folder.
    let parents: Vec<String> = parents.iter().map(|d| format!("(literal {})", sbpl(d))).collect();
    p.push_str(&format!("(allow file-read-metadata\n    {})\n", parents.join("\n    ")));
    p.push_str(&format!("(allow file-read* file-write*\n    {})\n", own.join("\n    ")));
    p.push_str(&format!("(deny file-write*\n    {})\n", masks.join("\n    ")));
    // Moved elsewhere, its login files would be under a path no rule names.
    p.push_str(&format!(
        "(deny file-write-unlink (literal {}))\n",
        sbpl(&m.home.join(".cargo"))
    ));
    p.push_str("(deny signal)\n(allow signal (target same-sandbox))\n(allow signal (signal-number SIGKILL))\n");
    p
}

/// The user's temp and cache folders as Seatbelt sees them (`/private/var/folders/…`): the values
/// of the profile's `TMP` and `CACHE` parameters. macOS only (`getconf`).
pub fn darwin_dirs() -> anyhow::Result<(PathBuf, PathBuf)> {
    let get = |name: &str| -> anyhow::Result<PathBuf> {
        // Not through PATH: this runs outside the sandbox.
        let out = std::process::Command::new("/usr/bin/getconf").arg(name).output()?;
        anyhow::ensure!(out.status.success(), "getconf {name} failed (not macOS?)");
        let v = String::from_utf8(out.stdout)?.trim().trim_end_matches('/').to_owned();
        anyhow::ensure!(v.starts_with('/'), "getconf {name}: {v:?}");
        Ok(PathBuf::from(format!("/private{v}")))
    };
    Ok((get("DARWIN_USER_TEMP_DIR")?, get("DARWIN_USER_CACHE_DIR")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> SandboxPlan {
        SandboxPlan {
            bwrap: "/usr/bin/bwrap".into(),
            task_dir: "/var/lib/gh/companies/home/tasks/t1".into(),
            memory_dir: "/var/lib/gh/companies/home/agents/a1/memory".into(),
            private_dir: "/var/lib/gh/companies/home/run-secrets/r1".into(),
            mcp_socket: Some("/run/hyperhq/home.mcp.sock".into()),
            ro_paths: vec!["/opt/claude/2.1.312".into()],
            rw_paths: vec![],
            masks: vec!["/t/.claude".into()],
            workdir: "/var/lib/gh/companies/home/tasks/t1/repo".into(),
        }
    }

    fn pairs(args: &[OsString], flag: &str) -> Vec<String> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn bwrap_argv_mounts_only_the_plan() {
        let args = bwrap_args(&plan(), Path::new("/opt/claude/2.1.312/bin/claude"), &["-p".into()]);
        let rw = pairs(&args, "--bind");
        assert_eq!(
            rw,
            [
                "/var/lib/gh/companies/home/tasks/t1",
                "/var/lib/gh/companies/home/agents/a1/memory",
                "/var/lib/gh/companies/home/run-secrets/r1",
                "/run/hyperhq/home.mcp.sock"
            ],
            "the only writable paths"
        );
        let ro = pairs(&args, "--ro-bind-try");
        // Mounting a parent would expose them as well, so check every mount source as an ancestor.
        let company = Path::new("/var/lib/gh/companies/home");
        for secret in [company.join("company.db"), company.join("secret.key")] {
            for src in rw.iter().chain(&ro) {
                assert!(!secret.starts_with(src), "{src} exposes {}", secret.display());
            }
        }
        assert!(ro.contains(&"/opt/claude/2.1.312".to_owned()));
        assert!(
            ro.contains(&"/etc/alternatives".to_owned()),
            "Debian's awk links through it"
        );
        assert!(args.contains(&"--unshare-all".into()) && args.contains(&"--die-with-parent".into()));
        assert!(
            !args.contains(&"--new-session".into()),
            "the CLI must stay in the signalled process group"
        );
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[sep + 1], "/opt/claude/2.1.312/bin/claude");
        assert_eq!(args[sep + 2], "-p");
        assert_eq!(pairs(&args, "--chdir"), ["/var/lib/gh/companies/home/tasks/t1/repo"]);
        // The mask comes after the writable binds, so it wins.
        let pos = |x: &str| args.iter().position(|a| a == x).unwrap();
        assert!(pos("/t/.claude") > args.iter().rposition(|a| a == "--bind").unwrap());
        assert_eq!(pairs(&args, "--remount-ro"), ["/t/.claude"]);
        assert!(pos("--tmpfs") < pos("--remount-ro"));
    }

    #[test]
    fn a_program_outside_the_mounts_is_refused_by_name() {
        let mut plan = plan();
        plan.ro_paths = vec!["/srv/claude".into()];
        for ok in ["/srv/claude/bin/claude", "/usr/local/bin/claude", "/bin/claude"] {
            assert_eq!(check_program(&plan, Path::new(ok), "").unwrap(), Path::new(ok));
        }
        // A relative path is looked up from the workdir, which is never a read-only mount.
        for (bad, dir) in [
            ("/var/lib/gh/bin/claude", "/var/lib/gh"),
            ("bin/claude", "/var/lib/gh/companies/home/tasks/t1/repo"),
        ] {
            let e = check_program(&plan, Path::new(bad), "").unwrap_err();
            assert!(
                format!("{e:#}").contains(&format!("directory {dir} is not mounted")),
                "{e:#}"
            );
        }
    }

    #[test]
    fn a_bare_name_is_checked_where_path_finds_it() {
        let d = tempfile::tempdir().unwrap();
        let (hidden, shown) = (d.path().join("hidden/bin"), d.path().join("shown/bin"));
        for bin in [&hidden, &shown] {
            std::fs::create_dir_all(bin).unwrap();
        }
        std::fs::write(shown.join("claude"), "").unwrap();
        let mut plan = plan();
        plan.ro_paths = vec![d.path().join("shown")];
        let path = std::env::join_paths([&hidden, &shown]).unwrap();
        let check = |path: &str| check_program(&plan, Path::new("claude"), path);
        // bwrap gets the path that was checked, not the bare name.
        assert_eq!(check(path.to_str().unwrap()).unwrap(), shown.join("claude"));

        std::fs::write(hidden.join("claude"), "").unwrap();
        let e = format!("{:#}", check(path.to_str().unwrap()).unwrap_err());
        let dir = format!("directory {} is not mounted", d.path().join("hidden").display());
        assert!(e.contains(&dir), "{e}");

        let e = format!("{:#}", check("/nowhere").unwrap_err());
        assert!(e.contains("not found in PATH (/nowhere)"), "{e}");
    }

    #[test]
    fn a_link_is_checked_at_its_target() {
        let d = tempfile::tempdir().unwrap();
        let local = d.path().join("home/.local");
        let (bin, versions) = (local.join("bin"), local.join("share/claude/versions"));
        let outside = d.path().join("elsewhere/lib");
        for dir in [&bin, &versions, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(versions.join("2.1.312"), "").unwrap();
        std::fs::write(outside.join("claude"), "").unwrap();
        let mut plan = plan();
        // What the worker mounts for `<prefix>/bin/claude`: the prefix.
        plan.ro_paths = vec![local.clone()];

        // The native install: the link's target lies inside the mounted prefix.
        std::os::unix::fs::symlink(versions.join("2.1.312"), bin.join("claude")).unwrap();
        assert_eq!(
            check_program(&plan, &bin.join("claude"), "").unwrap(),
            bin.join("claude")
        );

        std::os::unix::fs::symlink(outside.join("claude"), bin.join("stray")).unwrap();
        let e = format!("{:#}", check_program(&plan, &bin.join("stray"), "").unwrap_err());
        let real = d.path().canonicalize().unwrap().join("elsewhere");
        assert!(e.contains("stray (a link to "), "{e}");
        assert!(
            e.contains(&format!("directory {} is not mounted", real.display())),
            "{e}"
        );
    }

    fn mac() -> MacPaths {
        MacPaths {
            home: "/Users/admin".into(),
            run_dir: "/Users/admin/hyperhq/runs/r1".into(),
            work_dir: "/Users/admin/hyperhq/tasks/t1".into(),
            workdir: "/Users/admin/hyperhq/tasks/t1/repo".into(),
            memory_dir: "/Users/admin/hyperhq/memory/a1".into(),
            rw_paths: vec![],
        }
    }

    #[test]
    fn seatbelt_profile_orders_denies_and_allows() {
        let p = seatbelt_profile(&mac());
        let at = |needle: &str| p.find(needle).unwrap_or_else(|| panic!("{needle} missing in\n{p}"));
        assert!(p.starts_with("(version 1)\n(allow default)\n"), "{p}");
        let deny_writes = at("(deny file-write*)");
        let allow_writes = at("(allow file-write*");
        let deny_others = at("(deny file-read* file-write*");
        let allow_own = at("(allow file-read* file-write*");
        let masks = at("(deny file-write*\n");
        assert!(
            deny_writes < allow_writes && allow_writes < deny_others && deny_others < allow_own && allow_own < masks,
            "{p}"
        );
        // The last matching rule wins: other runs, tasks, chats, memory, the token and .ssh are
        // closed, then this run's own folders are opened again.
        for closed in [
            "/Users/admin/hyperhq/runs\"",
            "/Users/admin/hyperhq/tasks\"",
            "/Users/admin/hyperhq/chats\"",
            "/Users/admin/hyperhq/memory\"",
            "(literal \"/Users/admin/hyperhq/token\")",
            "/Users/admin/.ssh\"",
            "(literal \"/Users/admin/hyperhq/runner.toml\")",
            "/Users/admin/.config/gh\"",
            "(literal \"/Users/admin/.git-credentials\")",
            "(literal \"/Users/admin/.netrc\")",
            "(subpath \"/Users/admin/hyperhq/pids\")",
            "(subpath \"/Users/admin/hyperhq/clones\")",
            "(literal \"/Users/admin/hyperhq/runner.lock\")",
            "(subpath \"/Users/admin/hyperhq/baselines\")",
            "(literal \"/Users/admin/hyperhq/runner.log\")",
            "(literal \"/Users/admin/.cargo/credentials\")",
            "(literal \"/Users/admin/.cargo/credentials.toml\")",
        ] {
            let i = at(closed);
            assert!(i > deny_others && i < allow_own, "{closed} in the deny block\n{p}");
        }
        for own in [
            "/Users/admin/hyperhq/runs/r1\"",
            "/Users/admin/hyperhq/tasks/t1\"",
            "/Users/admin/hyperhq/memory/a1\"",
        ] {
            assert!(p[allow_own..masks].contains(own), "{own} reopened\n{p}");
        }
        assert!(p[masks..].contains("/Users/admin/hyperhq/tasks/t1/.claude"));
        assert!(p[masks..].contains("/Users/admin/hyperhq/tasks/t1/repo/.claude"));
        for w in [
            "(param \"TMP\")",
            "(param \"CACHE\")",
            "/Users/admin/Library/Developer",
            "/dev/ptmx",
            "#\"^/dev/ttys[0-9]+$\"",
            "(literal \"/dev/stdout\")",
            "(literal \"/dev/stderr\")",
            "#\"^/dev/fd/[0-9]+$\"",
        ] {
            assert!(p[allow_writes..deny_others].contains(w), "{w} writable\n{p}");
        }
        assert!(
            !p.contains("/opt/homebrew"),
            "no rule reopens Homebrew for writing\n{p}"
        );
        // The four parent folders: only their own metadata, so that cd and realpath work below
        // them, and never a whole subtree (that would open every other run).
        let metadata = at("(allow file-read-metadata");
        assert!(deny_others < metadata && metadata < allow_own, "{p}");
        let rule = &p[metadata..allow_own];
        for parent in ["runs", "tasks", "chats", "memory"] {
            assert!(
                rule.contains(&format!("(literal \"/Users/admin/hyperhq/{parent}\")")),
                "{parent}\n{p}"
            );
        }
        assert!(!rule.contains("subpath"), "{rule}");
        // SIGKILL goes out (xcodebuild ends xctest with it), everything else stays inside: a
        // run must not be able to freeze the runner, which would keep its lock and never restart.
        assert!(
            p.ends_with(
                "(deny signal)\n(allow signal (target same-sandbox))\n(allow signal (signal-number SIGKILL))\n"
            ),
            "{p}"
        );
        let mut odd = mac();
        odd.run_dir = "/Users/admin/hyperhq/runs/a\"b\\c".into();
        assert!(
            seatbelt_profile(&odd).contains(r#""/Users/admin/hyperhq/runs/a\"b\\c""#),
            "quoted"
        );
    }

    /// The real thing, on macOS: a profile for one run lets it write its own folders only.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_profile_lets_a_run_write_its_folders_only() {
        // Not below $TMPDIR: the user's temp folder is writable on purpose (`TMP`).
        let d = tempfile::Builder::new().prefix("ghsb").tempdir_in("/tmp").unwrap();
        let home = d.path().canonicalize().unwrap();
        let data = home.join("hyperhq");
        let m = MacPaths {
            home: home.clone(),
            run_dir: data.join("runs/r1"),
            work_dir: data.join("tasks/t1"),
            workdir: data.join("tasks/t1"),
            memory_dir: data.join("memory/a1"),
            rw_paths: vec![],
        };
        for dir in [
            &m.run_dir,
            &m.work_dir,
            &m.memory_dir,
            &data.join("runs/r2"),
            &data.join("tasks/t2"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(data.join("token"), "ghq_rk_x").unwrap();
        std::fs::write(data.join("runs/r2/token"), "other").unwrap();
        let profile = data.join("runs/r1/profile.sb");
        std::fs::write(&profile, seatbelt_profile(&m)).unwrap();
        let tmp = crate::run::sandbox::darwin_dirs().unwrap();
        let sh = |script: String| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-f")
                .arg(&profile)
                .args([
                    "-D",
                    &format!("TMP={}", tmp.0.display()),
                    "-D",
                    &format!("CACHE={}", tmp.1.display()),
                ])
                .args(["/bin/sh", "-c", &script])
                .output()
                .unwrap()
        };
        let ok = |p: &std::path::Path| sh(format!("echo x > '{}'", p.display())).status.success();
        assert!(ok(&m.work_dir.join("out.txt")), "its task folder");
        assert!(ok(&m.run_dir.join("tmp.txt")), "its run folder");
        assert!(ok(&m.memory_dir.join("MEMORY.md")), "its memory");
        assert!(!ok(&data.join("tasks/t2/x")), "another task");
        assert!(!ok(&data.join("token")), "the runner token");
        assert!(!ok(&home.join("x")), "the home folder");
        // A run reaches its own folder, though its parents are closed.
        let task = m.work_dir.display();
        let cd = sh(format!("cd '{task}' && /bin/pwd -P && /bin/realpath '{task}'"));
        assert_eq!(
            String::from_utf8_lossy(&cd.stdout),
            format!("{task}\n{task}\n"),
            "{}",
            String::from_utf8_lossy(&cd.stderr)
        );
        let t2 = data.join("tasks/t2");
        assert!(
            !sh(format!("/bin/ls '{}'", data.join("tasks").display()))
                .status
                .success(),
            "no list of tasks"
        );
        assert!(
            !sh(format!("/bin/ls '{}'", t2.display())).status.success(),
            "no look into another task"
        );
        assert!(
            !sh(format!("/usr/bin/stat '{}'", t2.display())).status.success(),
            "not even its metadata"
        );
        // The runner's own files: a run that could open the lock could take it and keep every new
        // runner out.
        let cargo = home.join(".cargo");
        for dir in [
            data.join("pids"),
            data.join("baselines"),
            data.join("clones/r2"),
            cargo.clone(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let closed = [
            data.join("runner.lock"),
            data.join("runner.log"),
            data.join("baselines/r2"),
            data.join("pids/r2"),
            data.join("clones/r2/file"),
            cargo.join("credentials.toml"),
            cargo.join("credentials"),
        ];
        for file in &closed {
            std::fs::write(file, "secret").unwrap();
            let f = file.display();
            assert!(!sh(format!("exec 3< '{f}'")).status.success(), "{f} opens for reading");
            assert!(!ok(file), "{f} opens for writing");
        }
        assert!(
            ok(&cargo.join("config.toml")),
            "the rest of the shared Cargo folder stays writable"
        );
        // Moving the folder would take the login files to a path the rules do not name.
        let moved = sh(format!("/bin/mv '{}' '{task}/cargo'", cargo.display()));
        assert!(!moved.status.success(), "the Cargo folder moves");
        // Only SIGKILL goes out: xcodebuild ends xctest, which runs outside the sandbox, with it.
        let mut helper = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        for signal in ["STOP", "TERM", "INT"] {
            let sent = sh(format!("kill -{signal} {}", helper.id())).status.success();
            if sent {
                let _ = helper.kill();
            }
            assert!(!sent, "SIG{signal} reached a process outside the sandbox");
        }
        // TERM comes last: it ends even a stopped process at once, and a later signal could miss it.
        let own =
            sh("/bin/sleep 30 & kill -STOP $! && kill -CONT $! && kill -TERM $! && wait $!; test $? = 143".into());
        assert!(
            own.status.success(),
            "a run signals its own processes: {}",
            String::from_utf8_lossy(&own.stderr)
        );
        let kill = sh(format!("kill -9 {}", helper.id()));
        if !kill.status.success() {
            let _ = helper.kill();
        }
        let ended = helper.wait().unwrap();
        assert!(kill.status.success(), "{}", String::from_utf8_lossy(&kill.stderr));
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&ended), Some(9));
        let read = sh(format!("cat '{}'", data.join("runs/r2/token").display()));
        assert!(!read.status.success(), "another run's token cannot be read");
        let read = sh(format!("cat '{}'", data.join("token").display()));
        assert!(!read.status.success(), "nor the runner's");
        assert!(
            sh("echo x > /dev/stderr && echo y > /dev/stdout".into())
                .status
                .success(),
            "build tools write to the terminal streams"
        );
        assert_eq!(std::fs::read_to_string(data.join("token")).unwrap(), "ghq_rk_x");
        // Homebrew is this machine's real one: only open an existing file for appending and write
        // nothing. Without the sandbox that works, so a refusal comes from the profile.
        let brew = std::path::Path::new("/opt/homebrew/bin/brew");
        if std::fs::OpenOptions::new().append(true).open(brew).is_ok() {
            let read = sh(format!("head -c 1 '{}'", brew.display()));
            assert!(read.status.success(), "Homebrew stays readable");
            let open = sh(format!(": >> '{}'", brew.display()));
            assert!(!open.status.success(), "Homebrew is read-only for runs");
        } else {
            eprintln!("no writable {} here: the Homebrew check was skipped", brew.display());
        }
    }
}
