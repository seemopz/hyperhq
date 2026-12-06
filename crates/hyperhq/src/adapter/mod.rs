//! The narrow runtime-adapter interface (spec §6.1). Only the Claude CLI adapter ships.

use std::path::PathBuf;

use crate::worker::store::PermissionMode;

pub mod claude;

/// Everything an adapter needs to start one run.
#[derive(Debug, Clone)]
pub struct RunSpec {
    pub run_id: String,
    pub workdir: PathBuf,
    /// Piped to stdin, never passed through the environment (Linux caps one variable at 128 KiB).
    pub briefing: Vec<u8>,
    pub model: String,
    pub effort: String,
    /// The agent prompt, appended to the CLI's default system prompt.
    pub prompt_file: PathBuf,
    /// The complete environment of the run; the supervisor clears everything else.
    pub env: Vec<(String, String)>,
    /// MCP server config giving the run HyperHQ's tools (and the permission-prompt tool).
    pub mcp_config: Option<PathBuf>,
    /// Claude Code settings for this run (permission rules, memory directory).
    pub settings_file: Option<PathBuf>,
    /// Live chat: stdin carries stream-json user messages (`--input-format stream-json`).
    pub chat: bool,
    /// Task run that takes messages while it works (spec §6.4): stdin carries stream-json user
    /// messages and the CLI echoes each back (`--replay-user-messages`) as its confirmation.
    pub steer: bool,
    /// Continue this session instead of starting fresh (`run::resume`).
    pub resume: Option<String>,
    /// Run inside bubblewrap with this plan.
    pub sandbox: Option<crate::run::sandbox::SandboxPlan>,
    /// A directory with `.claude/skills/` holding the agent's skills (`--add-dir`).
    pub skills_dir: Option<PathBuf>,
    /// `--permission-mode`, already capped for this kind of run (`Scheduler::process_setup`).
    pub permission_mode: PermissionMode,
}

pub trait RuntimeAdapter: Send + Sync {
    /// The command to spawn. Stdio, environment and process group are set by the supervisor.
    fn command(&self, spec: &RunSpec) -> tokio::process::Command;

    /// The CLI version runs use, when pinned (a remote runner must have the same one).
    fn version(&self) -> Option<String> {
        None
    }
}
