use std::path::PathBuf;

use super::{RunSpec, RuntimeAdapter};
use crate::worker::store::PermissionMode;

/// Runs `claude -p` with stream-json output (flags verified in docs/spikes/claude-cli.md).
pub struct ClaudeCli {
    pub bin: PathBuf,
}

impl RuntimeAdapter for ClaudeCli {
    fn command(&self, spec: &RunSpec) -> tokio::process::Command {
        let mode = match spec.permission_mode {
            PermissionMode::Manual => "manual",
            PermissionMode::Auto => "auto",
            PermissionMode::Bypass => "bypassPermissions",
        };
        let mut cmd = tokio::process::Command::new(&self.bin);
        cmd.arg("-p")
            .args(["--output-format", "stream-json", "--verbose"])
            .args(["--model", &spec.model])
            .args(["--effort", &spec.effort])
            .args(["--permission-mode", mode])
            .args(["--setting-sources", "project"])
            // Only MCP servers HyperHQ configures; never the OS user's own.
            .arg("--strict-mcp-config")
            .arg("--append-system-prompt-file")
            .arg(&spec.prompt_file)
            .current_dir(&spec.workdir);
        if let Some(session) = &spec.resume {
            cmd.arg("--resume").arg(session);
        }
        if spec.chat || spec.steer {
            cmd.args(["--input-format", "stream-json"]);
        }
        if spec.steer {
            cmd.arg("--replay-user-messages");
        }
        if let Some(dir) = &spec.skills_dir {
            cmd.arg("--add-dir").arg(dir);
        }
        if let Some(settings) = &spec.settings_file {
            cmd.arg("--settings").arg(settings);
        }
        if let Some(mcp) = &spec.mcp_config {
            cmd.arg("--mcp-config")
                .arg(mcp)
                .args(["--permission-prompt-tool", "mcp__hyperhq__approve"]);
        }
        cmd
    }
}

/// The company's pinned CLI (spec §6.10): the version the front reports as active, else the
/// configured fallback. Changes apply to runs started afterwards.
pub struct PinnedCli {
    fallback: PathBuf,
    active: std::sync::RwLock<Option<PathBuf>>,
}

impl PinnedCli {
    pub fn new(fallback: PathBuf) -> Self {
        PinnedCli {
            fallback,
            active: std::sync::RwLock::new(None),
        }
    }

    pub fn set_active(&self, path: Option<PathBuf>) {
        *self.active.write().unwrap_or_else(|p| p.into_inner()) = path;
    }

    pub fn bin(&self) -> PathBuf {
        self.active
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_else(|| self.fallback.clone())
    }
}

impl RuntimeAdapter for PinnedCli {
    fn command(&self, spec: &RunSpec) -> tokio::process::Command {
        ClaudeCli { bin: self.bin() }.command(spec)
    }

    /// From the active install's path, `<cli dir>/<version>/bin/claude` (`cli::install`).
    fn version(&self) -> Option<String> {
        let active = self.active.read().unwrap_or_else(|p| p.into_inner()).clone()?;
        Some(active.parent()?.parent()?.file_name()?.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_goes_through_a_file_not_argv() {
        let mut spec = RunSpec {
            run_id: "r".into(),
            workdir: "/w".into(),
            briefing: vec![],
            model: "m".into(),
            effort: "medium".into(),
            prompt_file: "/w/.hyperhq/prompt.md".into(),
            env: vec![],
            mcp_config: Some("/w/.hyperhq/mcp.json".into()),
            settings_file: Some("/w/.hyperhq/settings.json".into()),
            sandbox: None,
            skills_dir: Some("/p/skills".into()),
            chat: false,
            steer: false,
            resume: None,
            permission_mode: PermissionMode::Auto,
        };
        let args_of = |spec: &RunSpec| -> Vec<String> {
            ClaudeCli { bin: "claude".into() }
                .command(spec)
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        for (mode, flag) in [
            (PermissionMode::Manual, "manual"),
            (PermissionMode::Bypass, "bypassPermissions"),
            (PermissionMode::Auto, "auto"),
        ] {
            spec.permission_mode = mode;
            assert!(
                args_of(&spec).windows(2).any(|w| w == ["--permission-mode", flag]),
                "{flag}"
            );
        }
        let args = args_of(&spec);
        assert!(
            args.windows(2)
                .any(|w| w == ["--append-system-prompt-file", "/w/.hyperhq/prompt.md"])
        );
        assert!(!args.iter().any(|a| a == "--append-system-prompt"));
        assert!(args.windows(2).any(|w| w == ["--mcp-config", "/w/.hyperhq/mcp.json"]));
        assert!(
            args.windows(2).any(|w| w == ["--add-dir", "/p/skills"]),
            "the agent's skills"
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--settings", "/w/.hyperhq/settings.json"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--permission-prompt-tool", "mcp__hyperhq__approve"])
        );
        assert!(!args.iter().any(|a| a == "--input-format"), "plain text in");
        spec.steer = true;
        let args = args_of(&spec);
        assert!(args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(args.iter().any(|a| a == "--replay-user-messages"), "echo as receipt");
    }

    #[test]
    fn the_pinned_version_comes_from_the_cli_path() {
        let cli = PinnedCli::new("claude".into());
        assert_eq!(cli.version(), None, "the fallback has no version");
        cli.set_active(Some("/var/lib/hyperhq/cli/2.1.312/bin/claude".into()));
        assert_eq!(cli.version().as_deref(), Some("2.1.312"));
    }
}
