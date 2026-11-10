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

/// A program outside every read-only mount cannot start, and bwrap would only report a failed
/// `execvp`. The worker leaves a CLI directory out when it holds the company's data.
pub fn check_program(plan: &SandboxPlan, program: &Path) -> anyhow::Result<()> {
    // shortcut: a relative path (a name found through PATH) is not checked, resolve it here when a host needs it
    let visible = !program.is_absolute()
        || SYSTEM_RO
            .iter()
            .chain(&["/bin", "/sbin", "/lib", "/lib64"])
            .map(Path::new)
            .chain(plan.ro_paths.iter().map(PathBuf::as_path))
            .any(|m| program.starts_with(m));
    anyhow::ensure!(
        visible,
        "the Claude CLI {} cannot start in the sandbox: its directory {} is not mounted into runs \
         (a directory that contains the company's data never is). Point claude_bin at a CLI \
         installed elsewhere, e.g. under /usr/local, or install one with `hyperhq admin cli-install`",
        program.display(),
        program.parent().and_then(Path::parent).unwrap_or(program).display()
    );
    Ok(())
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
        for ok in [
            "/srv/claude/bin/claude",
            "/usr/local/bin/claude",
            "/bin/claude",
            "claude",
        ] {
            assert!(check_program(&plan, Path::new(ok)).is_ok(), "{ok}");
        }
        let e = check_program(&plan, Path::new("/var/lib/gh/bin/claude")).unwrap_err();
        assert!(
            format!("{e:#}").contains("directory /var/lib/gh is not mounted"),
            "{e:#}"
        );
    }
}
