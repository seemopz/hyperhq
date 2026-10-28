//! The per-run sandbox (spec §7): on Linux, runs execute inside bubblewrap and see only their task
//! folder, their agent's memory, their private run directory (prompt, settings, token, secrets,
//! CLI config), GuildHQ's MCP socket and a read-only system. Verified flags: docs/spikes/sandbox.md.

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
    /// Extra read-only paths, e.g. the CLI's install directory and the guildhq binary.
    pub ro_paths: Vec<PathBuf>,
    /// Extra writable paths: the project's bare repository (worktrees write into it) or folder.
    pub rw_paths: Vec<PathBuf>,
    /// Read-only views laid over writable paths: a bare repository's `config` and `hooks`, which
    /// the worker's own git would otherwise run with the agent's changes.
    pub ro_overlays: Vec<PathBuf>,
    /// Directories hidden behind an empty read-only tmpfs: `.claude/` in the folders the agent
    /// writes, so no run loads settings (hooks, env) another agent planted there.
    pub masks: Vec<PathBuf>,
    pub workdir: PathBuf,
}

/// System paths every run may read.
const SYSTEM_RO: &[&str] = &[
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
    for p in &plan.ro_overlays {
        push(&mut a, &[&"--ro-bind-try", p, p]);
    }
    for m in &plan.masks {
        push(&mut a, &[&"--tmpfs", m, &"--remount-ro", m]);
    }
    push(&mut a, &[&"--chdir", &plan.workdir, &"--"]);
    a.push(program.as_os_str().to_owned());
    a.extend(program_args.iter().cloned());
    a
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
            mcp_socket: Some("/run/guildhq/home.mcp.sock".into()),
            ro_paths: vec!["/opt/claude/2.1.312".into()],
            rw_paths: vec![],
            ro_overlays: vec!["/r/p.git/config".into()],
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
                "/run/guildhq/home.mcp.sock"
            ],
            "the only writable paths"
        );
        let ro = pairs(&args, "--ro-bind-try");
        assert!(
            ro.iter()
                .all(|p| !p.contains("company.db") && !p.contains("secret.key") && !p.contains("/var/lib/gh"))
        );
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
        // The overlay and the mask come after the writable binds, so they win.
        let pos = |x: &str| args.iter().position(|a| a == x).unwrap();
        assert!(pos("/r/p.git/config") > args.iter().rposition(|a| a == "--bind").unwrap());
        assert_eq!(pairs(&args, "--remount-ro"), ["/t/.claude"]);
        assert!(pos("--tmpfs") < pos("--remount-ro"));
    }
}
