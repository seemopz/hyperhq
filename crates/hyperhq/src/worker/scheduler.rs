//! The company's run queue. All queued work lives in the database, so a restart loses nothing.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use anyhow::Context;

use super::audit::Who;
use super::domain;
use super::ratelimit::{DEFAULT_PAUSE_MS, MAX_PAUSE_MS, MIN_PAUSE_MS};
use super::store::{self, Finish, PermissionMode, Run};
use crate::adapter::{RunSpec, RuntimeAdapter};
use crate::config::Limits;
use crate::db::{Db, now_ms};
use crate::run::briefing::{self, BRIEFING_CAP, CommentView, LAST_COMMENTS, TaskView};
use crate::run::outcome::{Outcome, RunReport, StopReason, decide};
use crate::run::retry::{self, Next};
use crate::run::supervisor::{Input, Steer, Timeouts};
use crate::stream::{Progress, StreamEvent};

/// How the briefing names a comment's author: `you` for the agent's own, else by name.
fn comment_author(kind: &str, id: Option<&str>, me: &str, names: &HashMap<String, String>) -> String {
    match id {
        Some(id) if kind == "agent" && id == me => "you".to_owned(),
        Some(id) => names.get(id).cloned().unwrap_or_else(|| format!("{kind} {id}")),
        None => kind.to_owned(),
    }
}

pub struct SchedulerConfig {
    pub limits: Limits,
    /// `data_dir/companies/<slug>/tasks`
    pub tasks_dir: PathBuf,
    /// Environment passed to every run (the supervisor clears everything else).
    pub env: Vec<(String, String)>,
    /// Length of one "minute" in agent limits; shortened in tests.
    pub minute: Duration,
    pub sigint_grace: Duration,
    pub sigterm_grace: Duration,
    /// A live chat without messages for this long ends (spec §6.8).
    pub chat_idle: Duration,
    /// How runs reach HyperHQ's tools; `None` runs without them (unit tests).
    pub mcp: Option<McpSetup>,
    /// Encrypted secrets and where a run's secret files go; `None` gives runs no secrets.
    pub secrets: Option<SecretSetup>,
    /// bubblewrap per run (Linux); `None` runs agents unisolated, which `/health` reports.
    pub sandbox: Option<SandboxSetup>,
    /// A `dev` worker also sends runs to a runner without its sandbox (tests, `--no-sandbox`).
    pub allow_unsandboxed_runners: bool,
}

#[derive(Debug, Clone)]
pub struct SandboxSetup {
    pub bwrap: PathBuf,
    /// Read-only extras, e.g. the CLI install and the hyperhq binary.
    pub ro_paths: Vec<PathBuf>,
}

pub struct SecretSetup {
    pub vault: Arc<super::secrets::Vault>,
    /// Private (0700) directory holding one sub-directory per running run.
    pub root: PathBuf,
}

/// Bytes in the files below `dir`; links are not followed, unreadable parts count as empty.
fn tree_size(dir: &std::path::Path) -> u64 {
    let mut total = 0;
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() => todo.push(e.path()),
                Ok(m) => total += m.len(),
                Err(_) => {}
            }
        }
    }
    total
}

/// See [`Scheduler::process_setup`].
pub(super) struct ProcessSetup {
    pub private: PathBuf,
    pub env: super::secrets::EnvVars,
    /// Appended to the agent's prompt (where its secret files are).
    pub prompt_note: String,
    pub settings_file: PathBuf,
    pub memory: PathBuf,
    pub session_mode: Option<String>,
    /// The agent's `connectors:` list.
    pub connectors: Vec<String>,
    /// Whether the agent may merge (decides which GitHub token it gets).
    pub may_merge: bool,
    /// Whether the agent may push; without it `git push` is denied, and its prompt must say so.
    pub may_push: bool,
    /// The agent's skills, for `--add-dir` (spec §9).
    pub skills_dir: Option<PathBuf>,
    /// The Claude credential the run uses (a secret name, or `login`): see `credentials`.
    pub credential: String,
    /// The agent's permission mode as far as this run may use it.
    pub permission_mode: PermissionMode,
    /// The agent's shared Cargo build directory (`CARGO_TARGET_DIR`), writable in its local runs.
    pub cargo_target: Option<PathBuf>,
}

/// The `hyperhq` binary and the worker socket the `mcp-stdio` bridge connects to.
#[derive(Debug, Clone)]
pub struct McpSetup {
    pub exe: PathBuf,
    pub socket: PathBuf,
}

pub(super) struct Running {
    stop: watch::Sender<Option<StopReason>>,
    /// Messages for the run's stdin while it works (steer, spec §6.4).
    steer: mpsc::Sender<Steer>,
    handle: JoinHandle<()>,
    agent_id: String,
    task_id: Option<String>,
    trigger: String,
}

pub struct Scheduler {
    db: Db,
    pub(super) cfg: SchedulerConfig,
    pub(super) adapter: Arc<dyn RuntimeAdapter>,
    notify: Arc<Notify>,
    running: Mutex<HashMap<String, Running>>,
    pub(super) chats: Mutex<HashMap<String, super::chat::ChatSession>>,
    /// Tokens and last tool of each running run, for `/live`; dropped when the run ends.
    progress: std::sync::Mutex<HashMap<String, Progress>>,
    tick_lock: Mutex<()>,
    shutting_down: AtomicBool,
    last_tick_ms: AtomicI64,
    /// Remote hosts' health and which run uses which host (`hosts`).
    hosts: super::hosts::Board,
    /// Fired when a host was saved: the probe loop checks at once.
    pub hosts_changed: Notify,
    /// Remote runners: which run went where, their outboxes and live remote runs.
    pub(super) runners: super::remote::Board,
    /// Fired when a sudo request was decided or its command finished: waiting calls look again.
    pub(super) sudo_wake: Notify,
    /// Runs whose stop was requested, from the request until the run is gone from `running`: a
    /// waiting permission prompt treats them as ended (`approvals::step`, `approvals::waiting`).
    stopping: std::sync::Mutex<HashSet<String>>,
}

impl Scheduler {
    pub fn new(db: Db, cfg: SchedulerConfig, adapter: Arc<dyn RuntimeAdapter>) -> Arc<Self> {
        Arc::new(Scheduler {
            db,
            cfg,
            adapter,
            notify: Arc::new(Notify::new()),
            running: Mutex::new(HashMap::new()),
            chats: Mutex::new(HashMap::new()),
            progress: std::sync::Mutex::new(HashMap::new()),
            tick_lock: Mutex::new(()),
            shutting_down: AtomicBool::new(false),
            last_tick_ms: AtomicI64::new(0),
            hosts: super::hosts::Board::default(),
            runners: super::remote::Board::default(),
            sudo_wake: Notify::new(),
            stopping: Default::default(),
            hosts_changed: Notify::new(),
        })
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Where runs keep their private files: the secret store's root, else `<company>/run-private`.
    fn private_root(&self) -> PathBuf {
        match &self.cfg.secrets {
            Some(s) => s.root.clone(),
            None => self.layout().company_dir.join("run-private"),
        }
    }

    pub fn run_private_dir(&self, run_id: &str) -> PathBuf {
        self.private_root().join(run_id)
    }

    pub fn layout(&self) -> super::workspace::Layout {
        let company = self.cfg.tasks_dir.parent().unwrap_or(&self.cfg.tasks_dir).to_owned();
        super::workspace::Layout { company_dir: company }
    }

    /// While held, no run starts and no task folder is cleaned up: for whoever moves or removes a
    /// task's files. Taken after the Nextcloud mirror's pass lock, never before it.
    pub async fn hold_starts(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.tick_lock.lock().await
    }

    /// Once after migration 042: kept results of tasks moved to another project before moves took
    /// them along lie in the old project's folder, where nothing looks; they go to the task's
    /// project now. Folders of projects deleted since go once empty.
    pub async fn relocate_kept_results(&self) -> anyhow::Result<()> {
        let owners = self
            .db
            .call(|c| {
                let pending: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM meta WHERE key='results_relocate_pending')",
                    [],
                    |r| r.get(0),
                )?;
                if !pending {
                    return Ok(None);
                }
                let mut q = c.prepare("SELECT id, project_id FROM tasks")?;
                let tasks = q
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?
                    .collect::<Result<HashMap<_, _>, _>>()?;
                let projects = c
                    .prepare("SELECT id FROM projects")?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<HashSet<_>, _>>()?;
                Ok(Some((tasks, projects)))
            })
            .await?;
        let Some((tasks, projects)) = owners else { return Ok(()) };
        let layout = self.layout();
        let root = layout.company_dir.join("projects");
        let mut folders = match tokio::fs::read_dir(&root).await {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return self.relocated().await,
            Err(e) => return Err(e.into()),
        };
        let _no_starts = self.hold_starts().await;
        while let Some(folder) = folders.next_entry().await? {
            let here = folder.file_name().to_string_lossy().into_owned();
            let Ok(mut kept) = tokio::fs::read_dir(folder.path().join("results")).await else {
                continue;
            };
            while let Some(entry) = kept.next_entry().await? {
                let task = entry.file_name().to_string_lossy().into_owned();
                // A task deleted with its project left nothing behind; whatever is unknown stays.
                let Some(project) = tasks.get(&task) else { continue };
                if project.as_deref().unwrap_or("_none") != here {
                    let from = (here != "_none").then_some(here.as_str());
                    if let Err(e) = layout.move_kept_results(&task, from, project.as_deref()).await {
                        tracing::warn!(task, "moving kept results to the task's project: {e:#}");
                    }
                }
            }
            if here != "_none" && !projects.contains(&here) {
                let _ = tokio::fs::remove_dir(folder.path().join("results")).await;
                let _ = tokio::fs::remove_dir(folder.path()).await;
            }
        }
        self.relocated().await
    }

    async fn relocated(&self) -> anyhow::Result<()> {
        self.db
            .call(|c| Ok(c.execute("DELETE FROM meta WHERE key='results_relocate_pending'", [])?))
            .await?;
        Ok(())
    }

    /// Removes folders of tasks finished more than `days` ago, results copied first (spec §6.5).
    /// A failing folder is retried every hour and logged at most once a day.
    pub async fn clean_task_folders(&self, days: u32, log_gate: &mut HashMap<String, tokio::time::Instant>) -> usize {
        let cutoff = now_ms() - i64::from(days) * 86_400_000;
        let due = self
            .db
            .call(move |c| {
                let mut q = c.prepare(
                    "SELECT id FROM tasks WHERE status IN ('done','cancelled') AND updated_ms < ?1 ORDER BY updated_ms",
                )?;
                Ok(q.query_map([cutoff], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap_or_default();
        let layout = self.layout();
        let mut cleaned = 0;
        for id in due {
            if !layout.task_dir(&id).exists() {
                continue;
            }
            // No run starts while a folder goes: ticks wait, and the task is checked again under
            // the lock, since someone may have reopened it after the list above was read.
            let _no_starts = self.tick_lock.lock().await;
            let tid = id.clone();
            let still = self
                .db
                .call(move |c| {
                    let Some(t) = store::get_task(c, &tid)? else {
                        return Ok(None);
                    };
                    let busy: bool = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM runs WHERE task_id=?1 AND status IN ('queued','running'))",
                        [&tid],
                        |r| r.get(0),
                    )?;
                    if !matches!(t.status.as_str(), "done" | "cancelled") || t.updated_ms >= cutoff || busy {
                        return Ok(None);
                    }
                    Ok(Some(match t.project_id {
                        Some(p) => domain::get_project(c, &p)?,
                        None => None,
                    }))
                })
                .await;
            let project = match still {
                Ok(Some(p)) => p,
                // Gone, reopened, running again, or unreadable just now: keep the folder.
                Ok(None) | Err(_) => continue,
            };
            match layout.clean(&id, project.as_ref()).await {
                Ok(()) => cleaned += 1,
                Err(e) => {
                    if log_gate
                        .get(&id)
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(86_400))
                    {
                        tracing::warn!(task = %id, "cleaning the task folder failed: {e:#}");
                        log_gate.insert(id, tokio::time::Instant::now());
                    }
                }
            }
        }
        cleaned
    }

    /// Empties an agent's Cargo build directory once it holds more than `max_bytes` and none of
    /// the agent's runs is queued or running: Cargo never removes old build output itself, and
    /// the next build simply starts from scratch. Returns how many directories were emptied.
    pub async fn clean_cargo_targets(&self, max_bytes: u64) -> usize {
        let company = self.cfg.tasks_dir.parent().unwrap_or(&self.cfg.tasks_dir).to_owned();
        let Ok(mut agents) = tokio::fs::read_dir(company.join("agents")).await else {
            return 0;
        };
        let mut cleaned = 0;
        while let Ok(Some(entry)) = agents.next_entry().await {
            let Some(aid) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let dir = self.agent_cargo_target_dir(&aid);
            let measured = dir.clone();
            let size = tokio::task::spawn_blocking(move || tree_size(&measured))
                .await
                .unwrap_or(0);
            if size <= max_bytes {
                continue;
            }
            // No run starts while the directory goes; one that runs keeps it.
            let _no_starts = self.tick_lock.lock().await;
            let id = aid.clone();
            let busy = self
                .db
                .call(move |c| {
                    Ok(c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM runs WHERE agent_id=?1 AND status IN ('queued','running'))",
                        [&id],
                        |r| r.get::<_, bool>(0),
                    )?)
                })
                .await
                .unwrap_or(true);
            if busy {
                continue;
            }
            match tokio::fs::remove_dir_all(&dir).await {
                Ok(()) => {
                    tracing::info!(agent = %aid, gb = size / 1_000_000_000, "emptied the agent's Cargo build directory");
                    cleaned += 1;
                }
                Err(e) => tracing::warn!(agent = %aid, "emptying the Cargo build directory failed: {e:#}"),
            }
        }
        cleaned
    }

    /// `data_dir/companies/<slug>/agents/<agent-id>/memory`
    pub fn agent_memory_dir(&self, agent_id: &str) -> PathBuf {
        let company = self.cfg.tasks_dir.parent().unwrap_or(&self.cfg.tasks_dir);
        company.join("agents").join(agent_id).join("memory")
    }

    /// `data_dir/companies/<slug>/agents/<agent-id>/cargo-target`: one Cargo build directory for
    /// all local runs of an agent, instead of a `target/` of several GB in every task folder. Per
    /// agent, not per company: a run builds with what earlier runs left there, and one agent must
    /// not plant build output another agent's runs use.
    pub fn agent_cargo_target_dir(&self, agent_id: &str) -> PathBuf {
        let company = self.cfg.tasks_dir.parent().unwrap_or(&self.cfg.tasks_dir);
        company.join("agents").join(agent_id).join("cargo-target")
    }

    /// True once a stop began (no new runs or chats).
    pub fn stopping(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn sandboxed(&self) -> bool {
        self.cfg.sandbox.is_some()
    }

    /// The pinned claude CLI version, which remote runners must have.
    pub fn cli_version(&self) -> Option<String> {
        self.adapter.version()
    }

    pub fn vault(&self) -> Option<&Arc<super::secrets::Vault>> {
        self.cfg.secrets.as_ref().map(|s| &s.vault)
    }

    /// What every agent process needs besides its task, in its private directory (readable by this
    /// run only, removed when it ends): the CLI credential and the agent's secrets, a CLI config
    /// dir of its own in the sandbox, and the agent's rights as permission rules with its memory.
    /// Prepares the run's private files on the server; every path written into them is the one
    /// the run sees at `place`. `task` is the run's task and whether the agent was only mentioned
    /// there; `None` for a chat.
    pub(super) async fn process_setup(
        &self,
        run_id: &str,
        agent_id: &str,
        place: &super::place::Place,
        task: Option<(&str, bool)>,
    ) -> anyhow::Result<ProcessSetup> {
        let private = self.run_private_dir(run_id);
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&private)?;
        }
        // The agent's document: its rights become permission rules. Grants, not its `secrets:`
        // list, decide which secrets the run receives (spec §7); the list is checked against them.
        let aid = agent_id.to_owned();
        let front = self
            .db
            .call(move |c| Ok(super::agents::doc_of(c, &aid)?.map(|d| d.front)))
            .await?;
        let (perms, secret_names, session_mode, connectors, skills, mut permission_mode, name) = front
            .map(|f| {
                (
                    f.permissions,
                    f.secrets,
                    f.session,
                    f.connectors,
                    f.skills,
                    f.permission_mode,
                    f.name,
                )
            })
            .unwrap_or_default();
        // The run's task when it is the agent's own. Chats and mention, review and triage runs are
        // not: no card and no pass there (`RunCaller::not_assignee`).
        let own_task = match task {
            Some((tid, false)) => {
                let rid = run_id.to_owned();
                let trigger: Option<String> = self
                    .db
                    .call(move |c| {
                        use rusqlite::OptionalExtension;
                        Ok(c.query_row("SELECT trigger FROM runs WHERE id=?1", [rid], |r| r.get(0))
                            .optional()?)
                    })
                    .await?;
                (!matches!(trigger.as_deref(), Some("review" | "triage"))).then_some(tid)
            }
            _ => None,
        };
        if permission_mode == PermissionMode::Bypass {
            let bare = if place.is_runner() {
                place.is_unsandboxed().then_some("its runner has no sandbox")
            } else {
                self.cfg.sandbox.is_none().then_some("runs here are not sandboxed")
            };
            match (own_task, bare) {
                // `approve` denies there, and a reviewer runs what another agent wrote: nothing
                // may run unasked.
                (None, _) => permission_mode = PermissionMode::Auto,
                (Some(tid), Some(why)) => {
                    permission_mode = PermissionMode::Auto;
                    let msg = format!("{name} asks for bypass, but {why}: it ran in auto.");
                    let (tid, rid) = (tid.to_owned(), run_id.to_owned());
                    self.db
                        .call(move |c| store::upsert_inbox(c, "bypass_refused", Some(&tid), Some(&rid), &msg))
                        .await?;
                }
                (Some(_), None) => {}
            }
        }
        let may_merge = perms.get("may_merge").copied().unwrap_or(false);
        let may_push = perms.get("may_push").copied().unwrap_or(false);
        let mut env = self.cfg.env.clone();
        let mut prompt_note = String::new();
        // Exactly one Claude credential per run: the CLI would take a set ANTHROPIC_API_KEY over
        // anything else, and has no fallback of its own (spec 2026-11-12).
        let (vault, aid, rid) = (self.vault().cloned(), agent_id.to_owned(), run_id.to_owned());
        let (credential, value) = self
            .db
            .call(move |c| {
                let dept = run_department(c, &rid)?;
                let now = now_ms();
                // The tick checked; should a parallel run have used it up since, this run fails
                // the same way and is queued again.
                let cred = match super::credentials::choose(c, dept.as_deref(), now)? {
                    Some(x) => x,
                    None => super::credentials::candidates(c, dept.as_deref())?.remove(0),
                };
                c.execute(
                    "UPDATE runs SET credential=?2 WHERE id=?1",
                    rusqlite::params![rid, cred.id],
                )?;
                let who = Who {
                    kind: "agent",
                    id: &aid,
                };
                let value = match (&vault, cred.env_var()) {
                    (Some(v), Some(var)) => v
                        .read(c, &super::credentials::secret_name(&cred.id), who)?
                        .map(|v| (var, v)),
                    _ => None,
                };
                Ok((cred.id, value))
            })
            .await?;
        env.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "ANTHROPIC_API_KEY" | "CLAUDE_CODE_OAUTH_TOKEN" | "ANTHROPIC_AUTH_TOKEN"
            )
        });
        if let Some((var, v)) = value {
            env.push((var.to_owned(), v));
        }
        if let Some(setup) = &self.cfg.secrets {
            let dir = private.join("secrets");
            let mut listed = secret_names.clone();
            listed.sort();
            listed.dedup();
            let (vault, d, aid, rid) = (setup.vault.clone(), dir.clone(), agent_id.to_owned(), run_id.to_owned());
            let files = self
                .db
                .call(move |c| {
                    use super::secrets;
                    let mut names: Vec<String> = super::grants::for_run(c, &rid)?.secrets.into_iter().collect();
                    names.sort();
                    let who = Who {
                        kind: "agent",
                        id: &aid,
                    };
                    let missing = secrets::materialize(&vault, c, &names, &d, who, may_merge)?;
                    // Tell people what the agent expected or should have had.
                    let reaching = super::grants::reaching(c, &aid)?;
                    let (mut ungranted, mut unknown, mut problems) = (Vec::new(), Vec::new(), Vec::new());
                    for n in &listed {
                        if secrets::worker_only(c, n)? {
                            continue;
                        }
                        if !secrets::exists(c, n)? {
                            unknown.push(n.as_str());
                        } else if !reaching.contains(n) {
                            ungranted.push(n.as_str());
                        }
                    }
                    if !ungranted.is_empty() {
                        problems.push(format!("Listed but not granted to it: {}.", ungranted.join(", ")));
                    }
                    if !unknown.is_empty() {
                        problems.push(format!("Listed but no such secret: {}.", unknown.join(", ")));
                    }
                    for n in &missing {
                        let twin = secrets::locked_name(n, may_merge);
                        if twin != n && !secrets::exists(c, twin)? {
                            problems.push(format!(
                                "{n} was withheld: the agent may not merge and the secret {twin} does not exist."
                            ));
                        }
                    }
                    if !problems.is_empty() {
                        let agent: String = c.query_row("SELECT name FROM agents WHERE id=?1", [&aid], |r| r.get(0))?;
                        let msg = format!(
                            "Agent {agent} ran without some secrets. {} An admin sets and grants secrets under \
                             Admin → Integrations → Secrets & keys.",
                            problems.join(" ")
                        );
                        store::upsert_notice(c, "secret_not_granted", &rid, &msg)?;
                    }
                    names.retain(|n| !missing.contains(n));
                    Ok(names)
                })
                .await?;
            if !files.is_empty() {
                prompt_note.push_str(&format!(
                    "\n\nYour secrets are files in {} ({}). Read them only when a task needs them and never print them.",
                    place.see(&dir).display(),
                    files.join(", ")
                ));
            }
        }
        // Who its git commits are by: the run's project decides (settings `git_author_*`); a
        // chat follows the company. Without it, git in the sandbox knows no one and refuses.
        let (aid, tid) = (agent_id.to_owned(), task.map(|(t, _)| t.to_owned()));
        let (git_name, git_email) = self
            .db
            .call(move |c| {
                use rusqlite::OptionalExtension;
                let agent: String = c.query_row("SELECT name FROM agents WHERE id=?1", [&aid], |r| r.get(0))?;
                let project = match &tid {
                    Some(t) => c
                        .query_row("SELECT project_id FROM tasks WHERE id=?1", [t], |r| {
                            r.get::<_, Option<String>>(0)
                        })
                        .optional()?
                        .flatten(),
                    None => None,
                };
                super::domain::git_identity(c, project.as_deref(), &agent)
            })
            .await?;
        env.retain(|(k, _)| !k.starts_with("GIT_AUTHOR_") && !k.starts_with("GIT_COMMITTER_"));
        for k in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
            env.push((k.into(), git_name.clone()));
        }
        for k in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
            env.push((k.into(), git_email.clone()));
        }
        prompt_note.push_str(&format!(
            "\n\nYour git commits are by {git_name} <{git_email}> (HyperHQ sets this per project)."
        ));
        // Remote hosts this run picked (`hosts`): an ssh config with their keys in the private dir.
        let picked = self.hosts.picked(run_id);
        if !picked.is_empty() {
            let vault = self.vault().cloned().context("remote hosts need the secrets vault")?;
            let (aid, wanted) = (agent_id.to_owned(), picked.clone());
            let entries = self
                .db
                .call(move |c| {
                    let who = Who {
                        kind: "agent",
                        id: &aid,
                    };
                    wanted
                        .iter()
                        .map(|(label, host)| {
                            let h =
                                super::hosts::get(c, host)?.with_context(|| format!("remote host {host} is gone"))?;
                            let key = vault
                                .read(c, &super::hosts::key_secret(host), who)?
                                .with_context(|| format!("the key of remote host {host} is missing"))?;
                            Ok((label.clone(), h, key))
                        })
                        .collect::<anyhow::Result<Vec<_>>>()
                })
                .await?;
            let cfg = super::hosts::write_ssh_dir(&private.join("ssh"), &entries)?;
            let cfg = place.see(&cfg);
            let ssh = super::hosts::ssh_command(&cfg);
            env.retain(|(k, _)| !matches!(k.as_str(), "HYPERHQ_SSH_CONFIG" | "GIT_SSH_COMMAND" | "RSYNC_RSH"));
            env.push(("HYPERHQ_SSH_CONFIG".into(), cfg.display().to_string()));
            env.push(("GIT_SSH_COMMAND".into(), ssh.clone()));
            env.push(("RSYNC_RSH".into(), ssh));
            let aliases: Vec<&str> = picked.iter().map(|(l, _)| l.as_str()).collect();
            prompt_note.push_str(&format!(
                "\n\nRemote hosts: {}. Use them with ssh -F \"$HYPERHQ_SSH_CONFIG\" <alias> (scp -F likewise; git and rsync already use it). Work there only through these commands.",
                aliases.join(", ")
            ));
        }
        // In the sandbox (and on a runner, whose user is shared by all runs) the CLI gets a fresh
        // config dir and home of its own (spike recipe): no user settings, hooks or plugins, and
        // nothing shared between runs.
        if self.cfg.sandbox.is_some() || place.is_runner() {
            let (cfg_dir, home) = (private.join("claude-config"), private.join("home"));
            tokio::fs::create_dir_all(&cfg_dir).await?;
            tokio::fs::create_dir_all(&home).await?;
            env.retain(|(k, _)| k != "HOME" && k != "CLAUDE_CONFIG_DIR");
            env.push(("CLAUDE_CONFIG_DIR".into(), place.see(&cfg_dir).display().to_string()));
            env.push(("HOME".into(), place.see(&home).display().to_string()));
        }
        // The agent's skills from the company library (spec §9), in a folder of this run's own.
        let skills_dir = if skills.is_empty() {
            None
        } else {
            let root = private.join("skills");
            let (r, rid) = (root.clone(), run_id.to_owned());
            let missing = self
                .db
                .call(move |c| super::skills::materialize(c, &skills, &r))
                .await?;
            if !missing.is_empty() {
                tracing::warn!(run = %rid, ?missing, "agent lists skills that do not exist");
            }
            Some(root)
        };
        // Permission rules from the agent's rights (spec §7) and Claude Code's auto-memory, one
        // directory per agent (spec §10).
        let settings_file = private.join("settings.json");
        let mut settings = super::agents::permission_rules(&perms, permission_mode);
        let memory = self.agent_memory_dir(agent_id);
        tokio::fs::create_dir_all(&memory).await?;
        settings["autoMemoryDirectory"] = serde_json::json!(place.see(&memory));
        if let Some(tid) = own_task {
            let (tid, aid) = (tid.to_owned(), agent_id.to_owned());
            let decided = self
                .db
                .call(move |c| super::approvals::has_decisions(c, &tid, &aid))
                .await?;
            super::approvals::add_hooks(&mut settings, permission_mode, decided);
            if permission_mode == PermissionMode::Auto {
                prompt_note.push_str(BLOCK_NOTE);
            }
        }
        tokio::fs::write(&settings_file, settings.to_string()).await?;
        // A runner has no folder of the agent's; a configured CARGO_TARGET_DIR wins.
        let cargo_target = if place.is_runner() || env.iter().any(|(k, _)| k == "CARGO_TARGET_DIR") {
            None
        } else {
            let dir = self.agent_cargo_target_dir(agent_id);
            tokio::fs::create_dir_all(&dir).await?;
            env.push(("CARGO_TARGET_DIR".into(), dir.display().to_string()));
            Some(dir)
        };
        Ok(ProcessSetup {
            private,
            env,
            prompt_note,
            settings_file,
            memory,
            session_mode,
            connectors,
            may_merge,
            may_push,
            skills_dir,
            credential,
            permission_mode,
            cargo_target,
        })
    }

    /// The run's MCP config in its private directory: HyperHQ's server with a token valid only
    /// while this run runs, plus the agent's connectors (spec §9) with their secrets resolved for
    /// this run. Returns the file and the connector programs the sandbox must be able to read.
    pub(super) async fn write_mcp_config(
        &self,
        setup: &ProcessSetup,
        run_id: &str,
        agent_id: &str,
        task_id: Option<&str>,
        place: &super::place::Place,
    ) -> anyhow::Result<(Option<PathBuf>, Vec<PathBuf>)> {
        let Some(mcp) = &self.cfg.mcp else {
            return Ok((None, Vec::new()));
        };
        let (token, hash) = crate::auth::new_token();
        let token_file = setup.private.join("token");
        write_private(&token_file, token.as_bytes()).await?;
        let config_file = setup.private.join("mcp.json");
        let (names, aid, tid, rid) = (
            setup.connectors.clone(),
            agent_id.to_owned(),
            task_id.map(str::to_owned),
            run_id.to_owned(),
        );
        let (vault, may_merge, remote) = (self.vault().cloned(), setup.may_merge, place.is_runner());
        let rendered = self
            .db
            .call(move |c| {
                let who = Who {
                    kind: "agent",
                    id: &aid,
                };
                let granted = super::grants::for_run(c, &rid)?.connectors;
                let (names, not_granted) = super::connectors::for_run(c, &aid, &names, &granted, tid.as_deref())?;
                let mut r = super::connectors::render(c, vault.as_deref(), &names, who, may_merge)?;
                if remote {
                    // Their programs live on the server: a runner run gets only `http` connectors.
                    let stdio: Vec<String> = r
                        .servers
                        .iter()
                        .filter(|(_, v)| v["type"] == "stdio")
                        .map(|(k, _)| k.clone())
                        .collect();
                    for n in stdio {
                        r.servers.remove(&n);
                        r.problems
                            .push(format!("{n}: a stdio connector does not run on a remote runner"));
                    }
                    r.programs.clear();
                }
                r.problems.extend(
                    not_granted
                        .iter()
                        .map(|n| format!("{n}: not granted to the task's department or project")),
                );
                if !r.problems.is_empty() {
                    let msg = format!(
                        "Some connectors of this agent are not available: {}",
                        r.problems.join("; ")
                    );
                    store::upsert_inbox(c, "connector_missing", tid.as_deref(), Some(&rid), &msg)?;
                }
                Ok(r)
            })
            .await?;
        let mut servers = rendered.servers;
        let mut bridge = if place.is_runner() {
            serde_json::json!({
                "type": "stdio",
                "command": super::place::RUNNER_EXE,
                "args": ["mcp-stdio", "--url", format!("{}/api/company/mcp", super::place::SERVER_PLACEHOLDER),
                         "--token-file", place.see(&token_file)],
            })
        } else {
            serde_json::json!({
                "type": "stdio",
                "command": mcp.exe,
                "args": ["mcp-stdio", "--socket", mcp.socket, "--token-file", token_file],
            })
        };
        // Otherwise the CLI defers MCP tools: the agent would see only their names until it searches.
        bridge["alwaysLoad"] = true.into();
        servers.insert("hyperhq".into(), bridge);
        let config = serde_json::json!({ "mcpServers": servers });
        write_private(&config_file, config.to_string().as_bytes()).await?;
        let rid = run_id.to_owned();
        self.db
            .call(move |c| {
                Ok(c.execute(
                    "UPDATE runs SET token_hash=?2 WHERE id=?1",
                    rusqlite::params![rid, hash],
                )?)
            })
            .await?;
        Ok((Some(config_file), rendered.programs))
    }

    /// Mounts connector programs read-only in a run's sandbox: the files themselves, never their
    /// directories, and nothing from HyperHQ's own data (keys, databases, other runs' secrets).
    pub(super) fn mount_programs(&self, spec: &mut RunSpec, programs: &[PathBuf]) {
        let Some(plan) = spec.sandbox.as_mut() else { return };
        let data_dir = self
            .layout()
            .company_dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|d| d.canonicalize().ok());
        for p in programs {
            match mountable_program(p, data_dir.as_deref()) {
                Some(real) => plan.ro_paths.push(real),
                None => {
                    tracing::warn!(program = %p.display(), "connector program not mounted (missing or inside HyperHQ's data)")
                }
            }
        }
    }

    /// A runner with live runs that stopped polling is lost: its runs stop as `HostLost`, so they
    /// are requeued without an attempt and wait for it (their tasks stay bound to it).
    async fn check_runners(&self) -> anyhow::Result<()> {
        self.check_runners_at(now_ms()).await
    }

    /// `check_runners` as of `now`. A job no runner fetched within `ONLINE_MS` counts as lost
    /// too: the poll answer that carried it went nowhere, or the runner restarted before fetching.
    pub(super) async fn check_runners_at(&self, now: i64) -> anyhow::Result<()> {
        let busy = self.runners.busy_runners();
        if busy.is_empty() {
            return Ok(());
        }
        let list = self.db.call(|c| super::runners::list(c)).await?;
        let mut lost = self.runners.lose_unfetched(now - super::runners::ONLINE_MS);
        for name in busy {
            if !list.iter().any(|r| r.name == name && r.online(now)) {
                lost.extend(self.runners.lose(&name));
            }
        }
        for run in lost {
            tracing::warn!(run = %run, "the run's runner went quiet; it waits for the runner");
            self.stop_any(&run, StopReason::HostLost).await;
        }
        Ok(())
    }

    /// Stops a task run or a live chat's run.
    async fn stop_any(&self, run_id: &str, why: StopReason) -> bool {
        if self.stop_run(run_id, why).await {
            return true;
        }
        self.chats
            .lock()
            .await
            .values()
            .find(|c| c.is_run(run_id))
            .is_some_and(|c| c.stop(why))
    }

    /// The home folder a runner reported in its last poll.
    pub(super) async fn runner_place(&self, runner: &str) -> anyhow::Result<super::place::Place> {
        let name = runner.to_owned();
        let state = self
            .db
            .call(move |c| Ok(super::runners::get(c, &name)?.and_then(|r| r.state)))
            .await?;
        let state = state.unwrap_or_default();
        let home = state["home"]
            .as_str()
            .filter(|h| !h.is_empty())
            .with_context(|| format!("runner {runner} did not report its home folder"))?;
        let place = super::place::Place::runner(std::path::Path::new(home));
        Ok(if state["sandbox"]["ok"] == true {
            place
        } else {
            place.unsandboxed()
        })
    }

    /// The job a runner fetches: the CLI's arguments and environment and the run's private
    /// files, all naming the runner's paths (`place`), plus the agent's memory.
    pub(super) async fn remote_job(
        &self,
        kind: &str,
        spec: &RunSpec,
        place: &super::place::Place,
        setup: &ProcessSetup,
        work_dir: &std::path::Path,
        task: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let seen = |p: &std::path::Path| place.see(p);
        let there = RunSpec {
            workdir: seen(&spec.workdir),
            prompt_file: seen(&spec.prompt_file),
            mcp_config: spec.mcp_config.as_deref().map(seen),
            settings_file: spec.settings_file.as_deref().map(seen),
            skills_dir: spec.skills_dir.as_deref().map(seen),
            sandbox: None,
            ..spec.clone()
        };
        let cmd = self.adapter.command(&there);
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        // The run's Seatbelt profile, rendered here (testable everywhere); the runner applies it.
        let home = place.home().context("a remote job needs a runner place")?;
        let run_dir = seen(&setup.private);
        let profile = crate::run::sandbox::seatbelt_profile(&crate::run::sandbox::MacPaths {
            home: home.to_owned(),
            run_dir: run_dir.clone(),
            work_dir: seen(work_dir),
            workdir: there.workdir.clone(),
            memory_dir: seen(&setup.memory),
            rw_paths: Vec::new(),
        });
        let tmp = setup.private.join("tmp");
        tokio::fs::create_dir_all(&tmp).await?;
        write_private(&setup.private.join("profile.sb"), profile.as_bytes()).await?;
        // Xcode's script sandbox would nest inside Seatbelt, which fails (spec, Evidence).
        write_private(
            &setup.private.join("xcode.xcconfig"),
            b"ENABLE_USER_SCRIPT_SANDBOXING = NO\n",
        )
        .await?;
        // The runner sets the run's PATH: the server's means nothing there. The CLI ignores TMPDIR
        // and writes /tmp/claude-<uid> unless CLAUDE_CODE_TMPDIR says otherwise. HOME is the run's
        // own, so the toolchains and caches all runs share need their real paths.
        let run_tmp = run_dir.join("tmp").display().to_string();
        let xcconfig = run_dir.join("xcode.xcconfig").display().to_string();
        let shared = |dir: &str| home.join(dir).display().to_string();
        let extra = [
            ("TMPDIR", run_tmp.clone()),
            ("CLAUDE_CODE_TMPDIR", run_tmp),
            ("XCODE_XCCONFIG_FILE", xcconfig),
            ("CARGO_HOME", shared(".cargo")),
            ("RUSTUP_HOME", shared(".rustup")),
            ("npm_config_cache", shared(".npm")),
            ("PNPM_HOME", shared("Library/pnpm")),
        ];
        let env: Vec<[&str; 2]> = spec
            .env
            .iter()
            .filter(|(k, _)| k != "PATH" && !extra.iter().any(|(e, _)| e == k))
            .map(|(k, v)| [k.as_str(), v.as_str()])
            .chain(extra.iter().map(|(k, v)| [*k, v.as_str()]))
            .collect();
        let (private, memory) = (setup.private.clone(), setup.memory.clone());
        let ((files, dirs), (memory_files, _)) = tokio::task::spawn_blocking(move || {
            anyhow::Ok((super::remote::pack(&private)?, super::remote::pack(&memory)?))
        })
        .await??;
        Ok(serde_json::json!({
            "run": spec.run_id,
            "kind": kind,
            "cli_version": self.adapter.version(),
            "args": args,
            "env": env,
            "workdir": there.workdir,
            "files": files,
            "dirs": dirs,
            "task": task,
            "memory": {"dir": place.see(&setup.memory), "files": memory_files},
        }))
    }

    /// The bubblewrap plan for one process, if the company runs sandboxed.
    pub(super) fn sandbox_plan(
        &self,
        setup: &ProcessSetup,
        task_dir: &std::path::Path,
        workdir: &std::path::Path,
        mut rw_paths: Vec<PathBuf>,
    ) -> Option<crate::run::sandbox::SandboxPlan> {
        let sb = self.cfg.sandbox.as_ref()?;
        rw_paths.extend(setup.cargo_target.clone());
        // `.claude/` where the agent writes is hidden: a planted settings file must never load.
        let mut masks = Vec::new();
        for dir in [task_dir, workdir] {
            let m = dir.join(".claude");
            if std::fs::symlink_metadata(&m).is_ok_and(|md| !md.is_dir()) {
                let _ = std::fs::remove_file(&m);
            }
            let _ = std::fs::create_dir_all(&m);
            if !masks.contains(&m) {
                masks.push(m);
            }
        }
        Some(crate::run::sandbox::SandboxPlan {
            bwrap: sb.bwrap.clone(),
            task_dir: task_dir.to_owned(),
            memory_dir: setup.memory.clone(),
            private_dir: setup.private.clone(),
            mcp_socket: self.cfg.mcp.as_ref().map(|m| m.socket.clone()),
            ro_paths: sb.ro_paths.clone(),
            rw_paths,
            masks,
            workdir: workdir.to_owned(),
        })
    }

    /// A run hit the rate limit: its credential is skipped until the reset.
    pub(super) async fn note_rate_limit(&self, report: &RunReport, credential: &str) -> anyhow::Result<()> {
        let now = now_ms();
        // A reset time in the past (clock skew, stale event) must not cause an instant requeue loop.
        let until = report
            .rate_limit
            .flatten()
            .unwrap_or(now + DEFAULT_PAUSE_MS)
            .clamp(now + MIN_PAUSE_MS, now + MAX_PAUSE_MS);
        let id = credential.to_owned();
        self.db
            .call(move |c| super::credentials::mark_limited(c, &id, until, now))
            .await
    }

    /// Whether some Claude credential is available for runs of `dept` now.
    pub(super) async fn credential_free(&self, dept: Option<String>) -> anyhow::Result<bool> {
        Ok(self
            .db
            .call(move |c| super::credentials::choose(c, dept.as_deref(), now_ms()))
            .await?
            .is_some())
    }

    pub fn last_tick_ms(&self) -> i64 {
        self.last_tick_ms.load(Ordering::SeqCst)
    }

    /// Wakes the tick loop without waiting for the next interval.
    pub fn poke(&self) {
        self.notify.notify_one();
    }

    pub async fn enqueue(&self, agent_id: &str, task_id: &str, trigger: &str) -> anyhow::Result<Option<String>> {
        let (a, t, tr) = (agent_id.to_owned(), task_id.to_owned(), trigger.to_owned());
        let id = self
            .db
            .call(move |c| store::enqueue_run(c, &a, &t, &tr, 1, now_ms()))
            .await?;
        self.poke();
        Ok(id)
    }

    /// Hands `text` to the agent's running run on the task, if it has one that may take this wake
    /// (`steerable`) and is not stopping. Returns that run and whether the CLI confirmed it.
    async fn steer_into(
        &self,
        agent_id: &str,
        task_id: &str,
        trigger: &str,
        text: String,
    ) -> Option<(String, oneshot::Receiver<bool>)> {
        let map = self.running.lock().await;
        // A run that has ended keeps its entry a moment longer; its channel is closed by then.
        let (id, r) = map
            .iter()
            .find(|(_, r)| r.agent_id == agent_id && r.task_id.as_deref() == Some(task_id) && !r.steer.is_closed())?;
        if self.is_stopping(id) || !steerable(&r.trigger, trigger) {
            return None;
        }
        let (ack, acked) = oneshot::channel();
        r.steer.try_send(Steer { text, ack }).ok()?;
        Some((id.clone(), acked))
    }

    /// Wakes an agent for a comment (spec §6.4, steer): straight into its running run on the
    /// task when that run takes it, else a queued run as for any wake. The queued run is left out
    /// only once the CLI confirmed the message; until then (or the run's end) the wake waits, so
    /// a comment the run never got still gets its run, queued as of the comment.
    pub async fn wake_for_comment(
        self: &Arc<Self>,
        agent_id: &str,
        trigger: &str,
        comment: &store::Comment,
        author: &str,
    ) -> anyhow::Result<()> {
        let view = CommentView {
            author: author.to_owned(),
            body: comment.body.clone(),
            created_ms: comment.created_ms,
        };
        let steered = self
            .steer_into(agent_id, &comment.task_id, trigger, briefing::steer_message(&view))
            .await;
        let Some((run, acked)) = steered else {
            self.enqueue(agent_id, &comment.task_id, trigger).await?;
            return Ok(());
        };
        let this = self.clone();
        let (agent, task, trigger, cid, since) = (
            agent_id.to_owned(),
            comment.task_id.clone(),
            trigger.to_owned(),
            comment.id.clone(),
            comment.created_ms,
        );
        tokio::spawn(async move {
            let delivered = acked.await.unwrap_or(false);
            let rid = run.clone();
            let res = this
                .db
                .call(move |c| {
                    if delivered {
                        c.execute(
                            "INSERT OR IGNORE INTO steered_comments(comment_id, run_id, delivered_ms) VALUES(?1, ?2, ?3)",
                            rusqlite::params![cid, rid, now_ms()],
                        )?;
                    } else {
                        store::enqueue_run_at(c, &agent, &task, &trigger, 1, now_ms(), since)?;
                    }
                    Ok(())
                })
                .await;
            match res {
                Ok(()) if !delivered => {
                    tracing::info!(run = %run, "a comment did not reach the running run; queued a run for it")
                }
                Ok(()) => {}
                Err(e) => tracing::error!(run = %run, "recording a steered comment failed: {e:#}"),
            }
            this.poke();
        });
        Ok(())
    }

    /// Runs that were `running` when the process died are closed as interrupted and queued again.
    /// The attempt number is kept: an interruption is not the agent's failure. A CLI that survived
    /// the worker (it runs in its own process group) is killed first, so an agent never has two runs.
    /// Once after migration 029: indexes the result file names of every task, live or kept.
    pub async fn index_existing_results(&self) -> anyhow::Result<()> {
        let tasks = self
            .db
            .call(|c| {
                let pending: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM meta WHERE key='search_results_pending')",
                    [],
                    |r| r.get(0),
                )?;
                if !pending {
                    return Ok(None);
                }
                let ids: Vec<String> = c
                    .prepare("SELECT id FROM tasks")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                let tasks = ids.iter().filter_map(|id| store::get_task(c, id).transpose());
                Ok(Some(tasks.collect::<anyhow::Result<Vec<_>>>()?))
            })
            .await?;
        let Some(tasks) = tasks else { return Ok(()) };
        let layout = self.layout();
        let names: Vec<(String, Vec<String>)> = tokio::task::spawn_blocking(move || {
            tasks
                .into_iter()
                .map(|t| {
                    let names = super::artifacts::list(&super::artifacts::results_dir(&layout, &t));
                    (t.id, names.into_iter().map(|e| e.path).collect())
                })
                .collect()
        })
        .await?;
        self.db
            .call(move |c| {
                let tx = c.transaction()?;
                for (id, paths) in &names {
                    super::search::index_results(&tx, id, paths)?;
                }
                tx.execute("DELETE FROM meta WHERE key='search_results_pending'", [])?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    pub async fn recover_on_start(&self) -> anyhow::Result<usize> {
        // Secret files of runs that died with the last worker must not stay on disk.
        if let Ok(mut rd) = tokio::fs::read_dir(self.private_root()).await {
            while let Ok(Some(e)) = rd.next_entry().await {
                let _ = tokio::fs::remove_dir_all(e.path()).await;
            }
        }
        self.db
            .call(|c| {
                super::mail::recover(c)?;
                let stale = store::running_runs(c)?;
                for r in &stale {
                    if let Some(pid) = r.pid {
                        kill_orphan(pid as i32);
                    }
                }
                let tx = c.transaction()?;
                for r in &stale {
                    let f = Finish {
                        outcome: Outcome::Interrupted.as_str(),
                        detail: Some("worker restarted while the run was in progress"),
                        exit_code: None,
                        signal: None,
                        usage: None,
                        report: None,
                    };
                    store::finish_run(&tx, &r.id, &f)?;
                    if let Some(task) = &r.task_id {
                        store::enqueue_run(
                            &tx,
                            &r.agent_id,
                            task,
                            requeue_trigger(&r.trigger, "recovered"),
                            r.attempt,
                            now_ms(),
                        )?;
                    }
                }
                tx.commit()?;
                Ok(stale.len())
            })
            .await
    }

    /// Starts every eligible run. Returns how many were started. The tick time used by `/health`
    /// only moves when a tick succeeds, so a broken database shows up as a stalled scheduler.
    pub async fn tick(self: &Arc<Self>) -> anyhow::Result<usize> {
        let _guard = self.tick_lock.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Ok(0);
        }
        self.check_runners().await?;
        let now = now_ms();
        let (queued, running, hosts, wants, mut bound, run_on, mut on_runner, runners) = self
            .db
            .call(move |c| {
                let queued = store::queued_runs(c, now)?;
                // Remote hosts (`hosts`): the labels each waiting agent asks for. Remote runners
                // (`run_on`): the label an agent's runs go to; it never starts here.
                let mut wants: HashMap<String, Vec<String>> = HashMap::new();
                let mut run_on: HashMap<String, String> = HashMap::new();
                for r in &queued {
                    if !wants.contains_key(&r.agent_id) {
                        let front = super::agents::doc_of(c, &r.agent_id)?.map(|d| d.front);
                        if let Some(l) = front.as_ref().and_then(|f| f.run_on.clone()) {
                            run_on.insert(r.agent_id.clone(), l);
                        }
                        wants.insert(r.agent_id.clone(), front.map(|f| f.hosts).unwrap_or_default());
                    }
                }
                // A task worked on a runner keeps going there, whoever runs on it next.
                let mut on_runner: HashMap<String, String> = HashMap::new();
                for r in &queued {
                    if let Some(t) = &r.task_id
                        && !on_runner.contains_key(t)
                        && let Some(name) = rusqlite::OptionalExtension::optional(c.query_row(
                            "SELECT runner FROM task_runners WHERE task_id=?1",
                            [t],
                            |r| r.get::<_, String>(0),
                        ))?
                    {
                        on_runner.insert(t.clone(), name);
                    }
                }
                let runners = if run_on.is_empty() && on_runner.is_empty() {
                    Vec::new()
                } else {
                    super::runners::list(c)?
                };
                let hosts = if wants.values().any(|l| !l.is_empty()) {
                    super::hosts::list(c)?
                } else {
                    Vec::new()
                };
                // And the hosts their tasks used before: a retry goes back to the same one.
                let mut bound: HashMap<String, Vec<(String, String)>> = HashMap::new();
                for r in &queued {
                    if let Some(t) = &r.task_id
                        && wants.get(&r.agent_id).is_some_and(|l| !l.is_empty())
                        && !bound.contains_key(t)
                    {
                        bound.insert(t.clone(), super::hosts::bound(c, t)?);
                    }
                }
                Ok((
                    queued,
                    store::running_runs(c)?,
                    hosts,
                    wants,
                    bound,
                    run_on,
                    on_runner,
                    runners,
                ))
            })
            .await?;
        let mut per_agent: HashMap<String, u32> = HashMap::new();
        let mut per_kind: HashMap<String, u32> = HashMap::new();
        // One run per agent and task, like one conversation (spec §6.4): a wake that arrives while
        // the agent works on the task waits in its queued run, which folds every further wake, and
        // starts once the running one has ended.
        let mut busy: HashSet<(String, String)> = HashSet::new();
        // An open chat must not block the agent's task work, so only task runs count per agent.
        for r in &running {
            if r.kind != "chat" {
                *per_agent.entry(r.agent_id.clone()).or_default() += 1;
            }
            if let Some(t) = &r.task_id {
                busy.insert((r.agent_id.clone(), t.clone()));
            }
            *per_kind.entry(r.kind.clone()).or_default() += 1;
        }
        let mut started = 0;
        for run in queued {
            let pool = if run.kind == "chat" {
                self.cfg.limits.chat_pool
            } else {
                self.cfg.limits.global_tasks
            };
            if (run.kind != "chat" && per_agent.get(&run.agent_id).copied().unwrap_or(0) >= self.cfg.limits.per_agent)
                || per_kind.get(&run.kind).copied().unwrap_or(0) >= pool
            {
                continue;
            }
            if let Some(t) = &run.task_id
                && busy.contains(&(run.agent_id.clone(), t.clone()))
            {
                continue;
            }
            // A run for a remote runner waits until one is usable and has room: the task's own
            // runner, else one with the agent's `run_on` label.
            let label = run_on.get(&run.agent_id).map(String::as_str);
            let tied_runner = run.task_id.as_ref().and_then(|t| on_runner.get(t)).map(String::as_str);
            let mut remote = None;
            if label.is_some() || tied_runner.is_some() {
                let (allow, pinned) = (self.cfg.allow_unsandboxed_runners, self.adapter.version());
                let usable =
                    |r: &super::runners::Runner| super::runners::usable(r, now_ms(), allow, pinned.as_deref()).is_ok();
                match self.runners.claim(&run.id, &runners, label, tied_runner, &usable) {
                    Some(r) => remote = Some(r),
                    None => continue,
                }
            }
            // An agent tied to remote hosts waits until one per label is reachable and has room
            // (the one its task used before, if any). A runner run has none: its ssh config
            // would name files on the server.
            let mut picks = Vec::new();
            if let Some(labels) = wants.get(&run.agent_id).filter(|l| !l.is_empty() && remote.is_none()) {
                let tied = run.task_id.as_ref().and_then(|t| bound.get(t)).map_or(&[][..], |b| b);
                match self.hosts.claim(&run.id, &hosts, labels, tied) {
                    Some(p) => picks = p,
                    None => continue,
                }
            }
            let id = run.id.clone();
            // A used-up budget keeps the run queued (not failed) until the month or the budget changes.
            let (agent, task, picked) = (run.agent_id.clone(), run.task_id.clone(), picks.clone());
            let runner = remote.clone();
            let claimed = self
                .db
                .call(move |c| {
                    // No Claude credential free for its department (rate-limited, refused, credit used up):
                    // the run waits in the queue.
                    let dept = run_department(c, &id)?;
                    if super::credentials::choose(c, dept.as_deref(), now_ms())?.is_none() {
                        return Ok(false);
                    }
                    if let Some(t) = &task
                        && super::usage::exhausted(c, &agent, Some(t), now_ms())?.is_some()
                    {
                        return Ok(false);
                    }
                    // One busy department must not hold every run slot (org model §8).
                    if store::department_full(c, &id)? {
                        return Ok(false);
                    }
                    let started = store::mark_running(c, &id)?;
                    if started
                        && let Some(t) = &task
                        && let Err(e) = super::hosts::bind(c, t, &picks)
                    {
                        // The run goes on without it; only a later retry may land elsewhere.
                        tracing::warn!(task = %t, "binding the task to its hosts: {e:#}");
                    }
                    if started && let Some(r) = &runner {
                        c.execute("UPDATE runs SET runner=?2 WHERE id=?1", rusqlite::params![id, r])?;
                    }
                    Ok(started)
                })
                .await;
            // A failed claim must not keep the host it picked (it would count against max_runs).
            let claimed = match claimed {
                Ok(c) => c,
                Err(e) => {
                    self.hosts.release(&run.id);
                    self.runners.release(&run.id);
                    return Err(e);
                }
            };
            if !claimed {
                self.hosts.release(&run.id);
                self.runners.release(&run.id);
                continue;
            }
            if let (Some(t), Some(r)) = (&run.task_id, &remote) {
                on_runner.insert(t.clone(), r.clone());
            }
            // Another queued run of the same task later in this tick goes to the same hosts.
            if let Some(t) = &run.task_id
                && !picked.is_empty()
            {
                let b = bound.entry(t.clone()).or_default();
                b.retain(|(l, _)| !picked.iter().any(|(p, _)| p == l));
                b.extend(picked);
            }
            if run.kind != "chat" {
                *per_agent.entry(run.agent_id.clone()).or_default() += 1;
            }
            if let Some(t) = &run.task_id {
                busy.insert((run.agent_id.clone(), t.clone()));
            }
            *per_kind.entry(run.kind.clone()).or_default() += 1;
            self.start(run).await;
            started += 1;
        }
        self.last_tick_ms.store(now, Ordering::SeqCst);
        Ok(started)
    }

    async fn start(self: &Arc<Self>, run: Run) {
        let (tx, rx) = watch::channel(None);
        let rx2 = tx.subscribe();
        let (steer, steer_rx) = mpsc::channel(16);
        let this = self.clone();
        let entry_ids = (
            run.id.clone(),
            run.agent_id.clone(),
            run.task_id.clone(),
            run.trigger.clone(),
        );
        // Hold the map lock while spawning so the task cannot remove its entry before it exists.
        let mut map = self.running.lock().await;
        let handle = tokio::spawn(async move {
            let id = run.id.clone();
            if let Err(e) = this.execute(run.clone(), rx, steer_rx).await {
                tracing::error!(run = %id, "run failed to execute: {e:#}");
                if let Err(e2) = this.fail_setup(&run, format!("{e:#}")).await {
                    tracing::error!(run = %id, "recording the failure failed too: {e2:#}; retrying every minute");
                    // E.g. a full disk: keep trying, or the run stays "running" and blocks its
                    // agent until the worker restarts.
                    // A shutdown ends the wait; the next start recovers the run anyway.
                    let mut stop = rx2;
                    while !this.shutting_down.load(Ordering::SeqCst) {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                            _ = stop.changed() => break,
                        }
                        if this.fail_setup(&run, format!("{e:#}")).await.is_ok() {
                            break;
                        }
                    }
                }
            }
            this.running.lock().await.remove(&id);
            this.stopping.lock().unwrap().remove(&id);
            // Every way a task run ends passes here, also those before its private dir exists.
            this.hosts.release(&id);
            this.runners.forget(&id);
            this.poke();
        });
        let (id, agent_id, task_id, trigger) = entry_ids;
        map.insert(
            id,
            Running {
                stop: tx,
                steer,
                handle,
                agent_id,
                task_id,
                trigger,
            },
        );
    }

    /// A run that could not even start (agent gone, folder not writable, CLI missing) is a crash
    /// like any other: the retry policy applies and a human hears about it.
    async fn fail_setup(&self, run: &Run, msg: String) -> anyhow::Result<()> {
        self.drop_private(&run.id).await;
        let Some(task_id) = run.task_id.clone() else {
            return Ok(());
        };
        let agent_id = run.agent_id.clone();
        let policy = self
            .db
            .call(move |c| Ok(store::get_agent(c, &agent_id)?.map(|a| a.config.retry)))
            .await?
            .unwrap_or_default();
        let report = RunReport {
            stderr_tail: msg,
            ..Default::default()
        };
        self.finish(run, &policy, &task_id, Outcome::Crashed, report, String::new())
            .await
    }

    async fn execute(
        self: &Arc<Self>,
        run: Run,
        stop_rx: watch::Receiver<Option<StopReason>>,
        steer_rx: mpsc::Receiver<Steer>,
    ) -> anyhow::Result<()> {
        let task_id = run
            .task_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("task run without task"))?;
        let (agent_id, tid, trigger, rid, queued_ms) = (
            run.agent_id.clone(),
            task_id.clone(),
            run.trigger.clone(),
            run.id.clone(),
            run.created_ms,
        );
        let ready = self
            .db
            .call(move |c| {
                let agent =
                    store::get_agent(c, &agent_id)?.ok_or_else(|| anyhow::anyhow!("agent {agent_id} missing"))?;
                let mut task = store::get_task(c, &tid)?.ok_or_else(|| anyhow::anyhow!("task {tid} missing"))?;
                let tx = c.transaction()?;
                // A person's comment waited for this agent's running run (one run per agent and
                // task), and that run closed the task: the comment still gets its answer.
                if task.status == "done" && trigger == "comment" && closed_since(&tx, &tid, &agent_id, queued_ms)? {
                    store::set_task_status(&tx, Who::SYSTEM, &tid, "open")?;
                    store::insert_comment(
                        &tx,
                        &tid,
                        "system",
                        None,
                        "Opened again: a comment came in while the agent's run was still going, and that run closed the task.",
                    )?;
                    task.status = "open".into();
                }
                let waiting = domain::has_open_dependencies(&tx, &tid)?;
                let answer = answered(&tx, &tid, &agent_id, &rid)?;
                if let Some(why) = not_runnable(&task, &agent_id, &trigger, waiting, answer) {
                    let f = Finish {
                        outcome: Outcome::Stopped.as_str(),
                        detail: Some(why),
                        exit_code: None,
                        signal: None,
                        usage: None,
                        report: None,
                    };
                    store::finish_run(&tx, &rid, &f)?;
                    tx.commit()?;
                    return Ok(None);
                }
                // A task waiting for dependencies has not started, even if someone talks to its agent;
                // nor has one whose lead is still choosing who does it, or whose reviewer is checking it.
                if matches!(task.status.as_str(), "open" | "blocked")
                    && !waiting
                    && !matches!(trigger.as_str(), "triage" | "review")
                {
                    store::set_task_status(&tx, Who::SYSTEM, &tid, "in_progress")?;
                }
                tx.commit()?;
                // One more than shown, so the briefing knows when older comments exist.
                let comments = store::recent_comments(c, &tid, LAST_COMMENTS + 1)?;
                let why = domain::why(c, task.goal_id.as_deref())?;
                // Authors by name: the agent reads who said what, and which comments are its own.
                let names = author_names(c, &comments)?;
                let team = if trigger == "triage" {
                    department_note(c, &task.department_id, &agent.id)?
                } else {
                    String::new()
                };
                // After a decision: which calls to make again, since the note has no inputs.
                let decided = match trigger.as_str() {
                    "approval" => super::approvals::wake_list(c, &tid, &agent.id)?,
                    _ => String::new(),
                };
                let decided = if decided.is_empty() {
                    decided
                } else {
                    format!("\nDecided calls:\n\n{decided}")
                };
                let answer = if answer { briefing::ANSWER_NOTE } else { "" };
                let roll_up = if roll_up_due(c, &tid, &rid)? {
                    briefing::ROLL_UP_NOTE
                } else {
                    ""
                };
                let dept: String = c.query_row(
                    "SELECT name FROM departments WHERE id=?1",
                    [&agent.department_id],
                    |r| r.get(0),
                )?;
                let me = briefing::identity(&agent.name, agent.title.as_deref(), &dept);
                Ok(Some((
                    agent, task, comments, why, names, team, answer, roll_up, me, decided,
                )))
            })
            .await?;
        let Some((agent, task, comments, why, names, team, answer, roll_up, me, decided)) = ready else {
            return Ok(());
        };

        // Every task gets its own folder, with or without a project (spec §6.5, §18).
        let task_dir = self.cfg.tasks_dir.join(&task.id);
        let project = match task.project_id.clone() {
            Some(pid) => self.db.call(move |c| domain::get_project(c, &pid)).await?,
            None => None,
        };
        // A run on a remote runner works in the runner's copy of the task folder: nothing is
        // cloned here, the runner clones the repository itself.
        let remote = self.runners.runner_of(&run.id);
        let (workdir, place, repo) = match &remote {
            Some(r) => {
                if project
                    .as_ref()
                    .is_some_and(|p| p.folder.as_deref().is_some_and(|f| !f.is_empty()))
                {
                    anyhow::bail!(
                        "tasks of a folder project do not run on a remote runner: the folder lives on the server"
                    );
                }
                tokio::fs::create_dir_all(task_dir.join("results")).await?;
                let place = self.runner_place(r).await?;
                // The working copy lives on the runner from now on: the task's runs go there.
                let (tid, name) = (task.id.clone(), r.clone());
                self.db
                    .call(move |c| {
                        Ok(c.execute(
                            "INSERT INTO task_runners(task_id, runner) VALUES(?1, ?2)
                             ON CONFLICT(task_id) DO UPDATE SET runner=?2",
                            rusqlite::params![tid, name],
                        )?)
                    })
                    .await?;
                let place = place
                    .dir(&task_dir, &format!("tasks/{}", task.id))
                    .dir(&self.run_private_dir(&run.id), &format!("runs/{}", run.id))
                    .dir(&self.agent_memory_dir(&agent.id), &format!("memory/{}", agent.id));
                let repo = project
                    .as_ref()
                    .and_then(|p| p.repo_url.clone())
                    .filter(|u| !u.is_empty());
                let work = if repo.is_some() {
                    task_dir.join("repo")
                } else {
                    task_dir.clone()
                };
                (work, place, repo)
            }
            None => {
                // A private GitHub repository opens with the project's (or the company's) token.
                let auth = match project
                    .as_ref()
                    .and_then(|p| p.repo_url.clone().map(|u| (u, p.repo_secret.clone())))
                {
                    Some((url, chosen)) => {
                        let vault = self.vault().cloned();
                        self.db
                            .call(move |c| super::workspace::repo_auth(c, vault.as_deref(), &url, chosen.as_deref()))
                            .await?
                    }
                    None => None,
                };
                (
                    self.layout().prepare(&task.id, project.as_ref(), auth.as_ref()).await?,
                    super::place::Place::local(),
                    None,
                )
            }
        };
        let mention = super::mcp::mentioned(&run.trigger);
        let setup = self
            .process_setup(&run.id, &agent.id, &place, Some((&task.id, mention)))
            .await?;
        let credential = setup.credential.clone();
        let private = setup.private.clone();
        // Resume (spec §6.4): the agent's last session on this task goes on, unless something
        // above rules it out. On a runner the transcript stays on the Mac and is gone with the
        // run, so it starts fresh; in the sandbox the worker keeps it between runs.
        let kept = (self.cfg.sandbox.is_some() && remote.is_none())
            .then(|| crate::run::resume::store_dir(&self.layout().company_dir, &task.id, &agent.id));
        let (aid, tid, mode) = (agent.id.clone(), task.id.clone(), setup.session_mode.clone());
        let mut resume = match remote {
            Some(_) => None,
            None => {
                self.db
                    .call(move |c| crate::run::resume::session_to_resume(c, mode.as_deref(), &aid, &tid))
                    .await?
            }
        };
        if let (Some(s), Some(dir)) = (&resume, &kept) {
            let (dir, id, cfg_dir) = (dir.clone(), s.id.clone(), private.join("claude-config"));
            let back = tokio::task::spawn_blocking(move || {
                if !crate::run::resume::stored(&dir, &id) {
                    return Ok(false);
                }
                crate::run::resume::restore(&dir, &cfg_dir).map(|()| true)
            })
            .await?;
            match back {
                Ok(true) => {}
                Ok(false) => resume = None,
                Err(e) => {
                    tracing::warn!(run = %run.id, "putting the session back failed, starting fresh: {e:#}");
                    resume = None;
                }
            }
        }
        // A resumed run reads only what is new since the session's last run: every comment since
        // then, however many wakes this run folds.
        let new_comments = match &resume {
            Some(s) => {
                let (tid, aid, since, rid, sid) = (
                    task.id.clone(),
                    agent.id.clone(),
                    s.since_ms,
                    run.id.clone(),
                    s.id.clone(),
                );
                Some(
                    self.db
                        .call(move |c| {
                            c.execute(
                                "UPDATE runs SET resumed_from=?2 WHERE id=?1",
                                rusqlite::params![rid, sid],
                            )?;
                            let new = store::comments_since(c, &tid, since, &aid, NEW_COMMENTS_MAX)?;
                            let names = author_names(c, &new)?;
                            Ok((new, names))
                        })
                        .await?,
                )
            }
            None => None,
        };
        let view = |c: &store::Comment, names: &HashMap<String, String>| CommentView {
            author: comment_author(&c.author_kind, c.author_id.as_deref(), &agent.id, names),
            body: c.body.clone(),
            created_ms: c.created_ms,
        };
        let views: Vec<CommentView> = comments.iter().map(|c| view(c, &names)).collect();
        let tv = TaskView {
            id: task.id.clone(),
            title: task.title.clone(),
            description: task.description.clone(),
            why,
        };
        let note = [
            briefing::trigger_note(&run.trigger, &task.status).unwrap_or_default(),
            &decided,
            answer,
            briefing::title_note(&run.trigger, &task.title, &task.description),
            &team,
            roll_up,
            briefing::REPORT_NOTE,
        ]
        .concat();
        let brief = match &new_comments {
            Some((new, names)) => {
                let new: Vec<CommentView> = new.iter().map(|c| view(c, names)).collect();
                briefing::follow_up(&task.status, &run.trigger, &new, BRIEFING_CAP - note.len()) + &note
            }
            None => me.clone() + &briefing::build(&tv, &views, BRIEFING_CAP - me.len() - note.len()) + &note,
        };
        // A copy for whoever debugs the run; never in the task folder, where agents plant links.
        write_private(&private.join("briefing.md"), brief.as_bytes()).await?;
        let env = setup.env.clone();
        let mut prompt = agent.prompt.clone();
        prompt.push_str(&setup.prompt_note);
        if remote.is_some() {
            prompt.push_str(briefing::MAC_NOTE);
            if !super::mcp::mentioned(&run.trigger) && !matches!(run.trigger.as_str(), "review" | "triage") {
                prompt.push_str(briefing::SUDO_NOTE);
            }
        }
        let pid = task.project_id.clone();
        let language = self
            .db
            .call(move |c| domain::setting(c, "agent_language", pid.as_deref()))
            .await?;
        if language != "en" {
            prompt.push_str(&format!(
                "\n\nWrite comments, reports and documents for people in the language with the code {language}. Code, commit messages and repository documents stay in English."
            ));
        }
        prompt.push_str(&format!(
            "\n\nPut files meant for people (reports, exports) into {}; they are kept after the task folder is cleaned up.",
            place.see(&task_dir.join("results")).display()
        ));
        if workdir.join(".git").exists() || repo.is_some() {
            let push = if setup.may_push {
                "`git push` publishes your branch; never push the default one."
            } else {
                "You may not push: commit your work on this branch and say in your report that it is ready, a person publishes it."
            };
            prompt.push_str(&format!(
                "\n\nYou work in your own clone on the branch task/{}, started from the repository's default branch. The remote's branches are origin/<name> as of the task's start (there is no local main); {push}",
                task.id
            ));
        }
        // The task's attached files, as copies in the private folder: mounted in a local run, packed
        // into a runner's job like everything else there.
        let (layout, tid, attached) = (self.layout(), task.id.clone(), private.join("attachments"));
        let to = attached.clone();
        let names = tokio::task::spawn_blocking(move || super::files::copy_into(&layout, &tid, &to)).await??;
        if !names.is_empty() {
            prompt.push_str(&super::files::prompt_note(&place.see(&attached), &names));
        }
        let prompt_file = private.join("prompt.md");
        tokio::fs::write(&prompt_file, &prompt).await?;

        // The run's own token for HyperHQ's tools; it is only valid while the run is running. It
        // lives in the run's private directory, never in the task folder other runs share.
        let (mcp_config, connector_programs) = self
            .write_mcp_config(&setup, &run.id, &agent.id, Some(&task.id), &place)
            .await?;
        let mut spec = RunSpec {
            run_id: run.id.clone(),
            workdir: workdir.clone(),
            briefing: brief.into_bytes(),
            model: agent.model.clone(),
            effort: agent.effort.clone(),
            prompt_file,
            env,
            mcp_config,
            settings_file: Some(setup.settings_file.clone()),
            chat: false,
            steer: true,
            resume: resume.map(|s| s.id),
            skills_dir: setup.skills_dir.clone(),
            permission_mode: setup.permission_mode,
            // A runner sandboxes its runs itself (Seatbelt, slice S4).
            sandbox: if remote.is_some() {
                None
            } else {
                self.sandbox_plan(
                    &setup,
                    &task_dir,
                    &workdir,
                    project
                        .as_ref()
                        .map(|p| self.layout().project_paths(p))
                        .unwrap_or_default(),
                )
            },
        };
        self.mount_programs(&mut spec, &connector_programs);
        if let (Some(plan), Some(p)) = (spec.sandbox.as_mut(), project.as_ref()) {
            plan.ro_paths.extend(self.layout().project_ro_paths(p));
        }
        let minutes = |m: u32| (m > 0).then(|| self.cfg.minute * m);
        let timeouts = Timeouts {
            silence: minutes(agent.config.limits.silence_timeout_min),
            max_run: minutes(agent.config.limits.max_run_min),
            sigint_grace: self.cfg.sigint_grace,
            sigterm_grace: self.cfg.sigterm_grace,
        };

        // Stream lines go to a writer task so a slow disk never blocks reading the pipe.
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<(u64, i64, String)>();
        let db = self.db.clone();
        let rid = run.id.clone();
        let writer = tokio::spawn(async move {
            while let Some(first) = ev_rx.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = ev_rx.try_recv() {
                    batch.push(more);
                }
                let rid = rid.clone();
                let res = db
                    .call(move |c| {
                        let tx = c.transaction()?;
                        for (seq, ts, line) in &batch {
                            store::insert_event(&tx, &rid, *seq, *ts, line)?;
                        }
                        tx.commit()?;
                        Ok(())
                    })
                    .await;
                if let Err(e) = res {
                    tracing::error!("storing run events failed: {e:#}");
                }
            }
        });
        let (db, rid, blen) = (self.db.clone(), run.id.clone(), spec.briefing.len());
        let process = match &remote {
            Some(r) => {
                let repo = repo.map(|url| serde_json::json!({"url": url, "branch": format!("task/{}", task.id)}));
                let task = serde_json::json!({"id": task.id, "dir": place.see(&task_dir), "repo": repo});
                self.remote_job("task", &spec, &place, &setup, &task_dir, task)
                    .await
                    .map(|job| self.runners.start_remote(&run.id, r, job))
            }
            None => crate::run::supervisor::spawn_local(self.adapter.as_ref(), &spec),
        };
        let report = match process {
            Err(e) => Err(e),
            Ok(p) => {
                crate::run::supervisor::supervise_process(
                    p,
                    spec.briefing.clone(),
                    timeouts,
                    stop_rx,
                    Input::Steer(steer_rx),
                    move |pid| {
                        tokio::spawn(async move {
                            let _ = db.call(move |c| store::set_run_pid(c, &rid, pid, blen)).await;
                        });
                    },
                    |seq, line, ev| {
                        self.note_progress(&run.id, line, ev);
                        let _ = ev_tx.send((seq, now_ms(), String::from_utf8_lossy(line).into_owned()));
                    },
                    |_| self.mark_stopping(&run.id),
                )
                .await
            }
        };
        self.drop_progress(&run.id);
        drop(ev_tx);
        let _ = writer.await;
        let outcome = report.as_ref().ok().map(decide);
        // The session lives in the run's private config dir: keep it for the next run before
        // that dir goes. Only a successful run's session is ever resumed.
        if let (Some(dir), Ok(r), Some(Outcome::Success)) = (&kept, &report, &outcome)
            && r.result.as_ref().is_some_and(|x| x.session_id.is_some())
        {
            let (dir, cfg_dir) = (dir.clone(), private.join("claude-config"));
            match tokio::task::spawn_blocking(move || crate::run::resume::save(&cfg_dir, &dir)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::warn!(run = %run.id, "keeping the session failed; the next run starts fresh: {e:#}")
                }
                Err(e) => tracing::warn!(run = %run.id, "keeping the session failed; the next run starts fresh: {e}"),
            }
        }
        self.drop_private(&run.id).await;
        let report = report?;
        let outcome = outcome.unwrap_or_else(|| decide(&report));
        self.finish(&run, &agent.config.retry, &task_id, outcome, report, credential)
            .await
    }

    /// Records the outcome and everything that follows from it in one transaction, so a crash or a
    /// full disk never leaves a finished run without its retry or its inbox item.
    async fn finish(
        &self,
        run: &Run,
        policy: &retry::RetryPolicy,
        task_id: &str,
        outcome: Outcome,
        report: RunReport,
        credential: String,
    ) -> anyhow::Result<()> {
        let host_lost = report.stop == Some(StopReason::HostLost);
        if outcome == Outcome::RateLimited {
            self.note_rate_limit(&report, &credential).await?;
        }
        // The run may have written result files: their names go into the search index. Without a
        // live folder (a run that never got one) the names indexed before stay.
        let results = self.layout().task_dir(task_id).join("results");
        let names: Option<Vec<String>> = tokio::task::spawn_blocking(move || {
            std::fs::symlink_metadata(&results)
                .is_ok_and(|m| m.is_dir())
                .then(|| super::artifacts::list(&results).into_iter().map(|e| e.path).collect())
        })
        .await?;
        let (run, policy, task_id) = (run.clone(), *policy, task_id.to_owned());
        self.db
            .call(move |c| {
                if let Some(names) = &names
                    && let Err(e) = super::search::index_results(c, &task_id, names)
                {
                    tracing::warn!(task = %task_id, "indexing result files for search failed: {e:#}");
                }
                // A run that asked a person and then failed before the stop arrived is waiting,
                // not failing: no retry loop, no failure count.
                let asked: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM inbox WHERE run_id=?1 AND resolved_ms IS NULL AND kind IN ('question','approval','sudo'))",
                    [&run.id],
                    |r| r.get(0),
                )?;
                let outcome = if asked && outcome.counts_as_failure() { Outcome::WaitingHuman } else { outcome };
                let detail = match &outcome {
                    Outcome::Error { subtype } => Some(subtype.clone()),
                    Outcome::Crashed if !report.stderr_tail.is_empty() => Some(report.stderr_tail.clone()),
                    _ => None,
                };
                // A report the agent set with the `report` tool wins over its last message.
                let chosen: Option<String> =
                    c.query_row("SELECT agent_report FROM runs WHERE id=?1", [&run.id], |r| r.get(0))?;
                let text = chosen.or_else(|| report.result.as_ref().and_then(|r| r.text.clone()));
                let f = Finish {
                    outcome: outcome.as_str(),
                    detail: detail.as_deref(),
                    exit_code: report.exit_code,
                    signal: report.signal,
                    usage: report.result.as_ref().and_then(|r| r.usage.as_ref()),
                    report: text.as_deref(),
                };
                let tx = c.transaction()?;
                tx.execute("UPDATE runs SET token_hash=NULL WHERE id=?1", [&run.id])?;
                if !store::finish_run(&tx, &run.id, &f)? {
                    // Already finished (e.g. skipped as not runnable); never overwrite an outcome.
                    return Ok(());
                }
                let tid = task_id.as_str();
                // A run of the agent's own task that ran and is over for good. A failed or waiting
                // run keeps its file yes for the run that goes on.
                let ran = report.result.is_some() || report.exit_code.is_some() || report.signal.is_some();
                if ran
                    && matches!(outcome, Outcome::Success | Outcome::Stopped)
                    && !super::mcp::mentioned(&run.trigger)
                    && !matches!(run.trigger.as_str(), "review" | "triage")
                {
                    super::approvals::lapse(&tx, &run.id)?;
                }
                // Usage counts whatever the outcome: a stopped or crashed run cost tokens too
                // (spec §13), even when its `result` reports none.
                let r = report.result.as_ref();
                tx.execute(
                    "UPDATE runs SET tokens=?2, cost_usd=?3, model=?4, session_id=?5 WHERE id=?1",
                    rusqlite::params![
                        run.id,
                        report.charged_tokens(),
                        r.and_then(|r| r.total_cost_usd),
                        r.and_then(|r| r.main_model()),
                        r.and_then(|r| r.session_id.clone())
                    ],
                )?;
                super::usage::warn_if_close(&tx, &run.agent_id, Some(tid), now_ms())?;
                // The CLI got an answer past the login: an earlier refusal of this credential passed.
                if outcome != Outcome::AuthFailure && report.result.is_some() {
                    super::credentials::passed(&tx, &credential)?;
                }
                // The run went on past a block by auto mode: a card it could not do without
                // makes the task wait for the person (before the checks below see it open).
                if matches!(outcome, Outcome::Success | Outcome::WaitingHuman) {
                    super::approvals::settle_blocks(&tx, &run.id, tid)?;
                }
                match &outcome {
                    Outcome::Success => {
                        // The agent's short report goes into the thread (spec §6.2).
                        if let Some(text) = text.as_deref().filter(|t| !t.trim().is_empty()) {
                            store::insert_comment(&tx, tid, "agent", Some(&run.agent_id), text)?;
                            // A mentioned agent answers through its report, so it wakes the assignee
                            // like its comment would. Reviews and triage move the task by status or
                            // assignment, which already woke the assignee (maybe already running).
                            if matches!(run.trigger.as_str(), "mention" | "agent_mention" | "mention_retry")
                                && let Some(a) = rusqlite::OptionalExtension::optional(tx.query_row(
                                    "SELECT assignee_agent_id FROM tasks WHERE id=?1 AND status NOT IN ('done', 'cancelled')",
                                    [tid],
                                    |r| r.get::<_, Option<String>>(0),
                                ))?
                                .flatten()
                                .filter(|a| *a != run.agent_id)
                            {
                                store::enqueue_run(&tx, &a, tid, "agent_comment", 1, now_ms())?;
                            }
                        }
                        // A run that ended without a word about the status must not leave the task
                        // looking alive: a person checks it, unless something will still move it
                        // (another run, open sub-tasks; a question or approval has blocked it).
                        let left: Option<(String, String)> = rusqlite::OptionalExtension::optional(tx.query_row(
                            "SELECT a.name, t.title FROM tasks t JOIN agents a ON a.id=t.assignee_agent_id
                             WHERE t.id=?1 AND t.status='in_progress' AND a.id=?2
                               AND NOT EXISTS(SELECT 1 FROM runs WHERE task_id=t.id AND status<>'finished')
                               AND NOT EXISTS(SELECT 1 FROM tasks WHERE parent_task_id=t.id AND status NOT IN ('done', 'cancelled'))",
                            [tid, &run.agent_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        ))?;
                        // What the person who created a parent task hears of its sub-tasks. A
                        // sub-task's own roll-up is for the agent coordinating it.
                        let roll_up = if roll_up_due(&tx, tid, &run.id)? {
                            rusqlite::OptionalExtension::optional(tx.query_row(
                                "SELECT a.name, t.title FROM tasks t JOIN agents a ON a.id=?2
                                 WHERE t.id=?1 AND t.parent_task_id IS NULL",
                                [tid, &run.agent_id],
                                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                            ))?
                        } else {
                            None
                        };
                        // The first such stop wakes the agent once more to finish or say why it
                        // cannot; only a second one in a row goes to a person. A run that owes a
                        // roll-up goes to a person at once: the notice carries it, and the next run
                        // would no longer owe it.
                        let left = match left {
                            Some(_) if run.trigger != CONTINUE && roll_up.is_none() => {
                                store::enqueue_run(&tx, &run.agent_id, tid, CONTINUE, 1, now_ms())?;
                                None
                            }
                            left => left,
                        };
                        let said = text.as_deref().map(|t| crate::notify::cut(t.trim(), 500)).filter(|t| !t.is_empty());
                        let said = said.map(|t| format!("\n\n{t}")).unwrap_or_default();
                        if let Some((agent, title)) = roll_up.as_ref().filter(|_| left.is_none()) {
                            let msg = format!("@{agent} finished the sub-tasks of {title:?}.{said}");
                            store::notify_roll_up(&tx, tid, &run.id, &msg)?;
                        }
                        if let Some((agent, title)) = left {
                            store::set_task_status(&tx, Who::SYSTEM, tid, "in_review")?;
                            store::insert_comment(&tx, tid, "system", None, "The run ended without setting a status; the task waits for a person's review.")?;
                            let msg = format!("{agent} ended its run on {title:?} without setting a status; check the result and set it to done or back to open.");
                            // One notice, not two: this one carries the roll-up.
                            let msg = if roll_up.is_some() { msg + &said } else { msg };
                            if !super::notify::tell_coordinator(&tx, "review", tid, &run.id, &msg)? {
                                store::notify_review(&tx, tid, Some(&run.id), &msg)?;
                            }
                        }
                        // The same for a reviewer without a verdict, on review or on the task its own
                        // answered question blocked; an open item means a person was already told.
                        // Other runs do not count: only the reviewer decides (the assignee's may still be ending).
                        if run.trigger == "review"
                            && let Some((agent, status)) = rusqlite::OptionalExtension::optional(tx.query_row(
                                "SELECT a.name, t.status FROM tasks t JOIN agents a ON a.id=?2
                                 WHERE t.id=?1 AND t.status IN ('in_review', 'blocked')
                                   AND NOT EXISTS(SELECT 1 FROM inbox WHERE task_id=t.id AND resolved_ms IS NULL
                                                  AND kind IN ('review', 'question', 'approval', 'sudo'))",
                                [tid, &run.agent_id],
                                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                            ))?
                            && (status == "in_review" || answered(&tx, tid, &run.agent_id, &run.id)?)
                        {
                            store::set_task_status(&tx, Who::SYSTEM, tid, "in_review")?;
                            let msg = format!("@{agent} finished its review without a verdict; decide: done or back to open.");
                            store::notify_review(&tx, tid, Some(&run.id), &msg)?;
                        }
                    }
                    Outcome::AuthFailure if credential == super::credentials::LOGIN => {
                        block_unless_finished(&tx, tid)?;
                        let msg = "The claude CLI is not logged in or its token expired. Log in again, then unblock the task.";
                        store::upsert_inbox(&tx, "auth_failure", Some(tid), Some(&run.id), msg)?;
                    }
                    Outcome::AuthFailure => {
                        // A refused credential is skipped for a while, then tried again: the run goes
                        // on with the next one.
                        let now = now_ms();
                        let fresh = super::credentials::mark_refused(&tx, &credential, now)?;
                        let dept = run_department(&tx, &run.id)?;
                        let label = super::credentials::get(&tx, &credential)?
                            .map_or_else(|| "A removed credential".to_owned(), |x| x.label);
                        let mins = super::credentials::REFUSED_RETRY_MS / 60_000;
                        if let Some(next) = super::credentials::choose(&tx, dept.as_deref(), now)? {
                            if fresh {
                                let msg = format!("{label} was refused (auth failure). Runs use {} and try {label} again every {mins} minutes; replace it under Admin → Claude access (or on the department's page) if it stays refused.", next.label);
                                store::upsert_inbox(&tx, "auth_failure", None, Some(&run.id), &msg)?;
                            }
                            store::enqueue_run(&tx, &run.agent_id, tid, requeue_trigger(&run.trigger, "credential_switch"), run.attempt, now)?;
                        } else if !fresh {
                            // Its retry was refused again and nothing else is free: the notice is
                            // out already, so the run waits for the next try like the queue does.
                            let at = super::credentials::next_free_ms(&tx, dept.as_deref(), now)?.unwrap_or(now + MIN_PAUSE_MS);
                            store::enqueue_run(&tx, &run.agent_id, tid, requeue_trigger(&run.trigger, "credential_switch"), run.attempt, at)?;
                        } else {
                            block_unless_finished(&tx, tid)?;
                            let msg = format!("{label} was refused (auth failure) and no other Claude credential is free. Other runs wait and try it again in {mins} minutes; this task stays blocked until you unblock it. If it stays refused, replace it under Admin → Claude access (or on the department's page) first.");
                            store::upsert_inbox(&tx, "auth_failure", Some(tid), Some(&run.id), &msg)?;
                        }
                    }
                    Outcome::RateLimited => {
                        // Go on at once on the next free credential, else when the first one frees up.
                        let dept = run_department(&tx, &run.id)?;
                        let now = now_ms();
                        let at = if super::credentials::choose(&tx, dept.as_deref(), now)?.is_some() {
                            now
                        } else {
                            // `None` only when the credential vanished meanwhile: the tick checks again.
                            super::credentials::next_free_ms(&tx, dept.as_deref(), now)?.unwrap_or(now + MIN_PAUSE_MS)
                        };
                        store::enqueue_run(&tx, &run.agent_id, tid, requeue_trigger(&run.trigger, "rate_limit_resume"), run.attempt, at)?;
                    }
                    Outcome::CreditExhausted => {
                        credit_exhausted(&tx, &run.id, &credential)?;
                        store::enqueue_run(&tx, &run.agent_id, tid, requeue_trigger(&run.trigger, "credential_switch"), run.attempt, now_ms())?;
                    }
                    Outcome::Interrupted => {
                        let trigger = if host_lost { "resume_after_host_lost" } else { "resume_after_shutdown" };
                        let mut at = now_ms();
                        if host_lost {
                            // It costs no attempt, so it must not become a silent loop: a run could
                            // stop its runner every time.
                            let n = store::consecutive_interruptions(&tx, &run.agent_id, tid)?;
                            let policy = retry::RetryPolicy::default();
                            if let Some(late) = n.checked_sub(FREE_INTERRUPTIONS).filter(|l| *l > 0) {
                                if let Next::RetryAt(later) = retry::next(&policy, late, at) {
                                    at = later;
                                }
                                if retry::should_notify(&policy, n) {
                                    let msg = format!("Run was interrupted {n} times in a row because its runner or host went away; it tries again later.");
                                    if !super::notify::tell_coordinator(&tx, "run_failing", tid, &run.id, &msg)? {
                                        store::upsert_inbox(&tx, "run_failing", Some(tid), Some(&run.id), &msg)?;
                                    }
                                }
                            }
                        }
                        store::enqueue_run(&tx, &run.agent_id, tid, requeue_trigger(&run.trigger, trigger), run.attempt, at)?;
                    }
                    // The tool that asked the person already blocked the task and filed the inbox item.
                    Outcome::Stopped | Outcome::WaitingHuman => {}
                    // Only an error or crash can be the resume itself failing; a timeout is the
                    // agent's own and goes through the retry policy.
                    failed
                        if matches!(failed, Outcome::Error { .. } | Outcome::Crashed)
                            && crate::run::resume::fall_back(&tx, &run.id, &run.agent_id, tid, &run.trigger, run.attempt)? =>
                    {
                        let _ = failed;
                    }
                    failed => {
                        let n = store::consecutive_failures(&tx, &run.agent_id, tid)?;
                        let why = failed.as_str();
                        match retry::next(&policy, n, now_ms()) {
                            Next::RetryAt(at) => {
                                store::enqueue_run(&tx, &run.agent_id, tid, requeue_trigger(&run.trigger, "retry"), run.attempt + 1, at)?;
                                if retry::should_notify(&policy, n) {
                                    let msg = format!("Run failed {n} times in a row (last: {why}); retries continue.");
                                    if !super::notify::tell_coordinator(&tx, "run_failing", tid, &run.id, &msg)? {
                                        store::upsert_inbox(&tx, "run_failing", Some(tid), Some(&run.id), &msg)?;
                                    }
                                }
                            }
                            Next::Block => {
                                block_unless_finished(&tx, tid)?;
                                let msg = format!("Run failed {n} times (last: {why}); the task is blocked.");
                                store::upsert_inbox(&tx, "run_failed", Some(tid), Some(&run.id), &msg)?;
                            }
                        }
                    }
                }
                // A lead that gave the task to nobody: a person decides who does it. Also after the
                // lead asked a person, who may rather choose than answer (an answer wakes the lead).
                if run.trigger == "triage"
                    && matches!(outcome, Outcome::Success | Outcome::WaitingHuman | Outcome::Stopped)
                    && let Some((dept, title)) = rusqlite::OptionalExtension::optional(tx.query_row(
                        "SELECT department_id, title FROM tasks WHERE id=?1 AND triage=1 AND status NOT IN ('done', 'cancelled')",
                        [tid],
                        |r| Ok::<_, rusqlite::Error>((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    ))?
                {
                    let msg = format!("The department's lead agent did not assign {title:?}; choose who does it.");
                    match super::departments::lead_user(&tx, &dept)? {
                        Some(u) => store::notify_user(&tx, &u, "handover", Some(tid), &msg)?,
                        None => store::upsert_inbox(&tx, "handover", Some(tid), Some(&run.id), &msg)?,
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    pub(super) fn note_progress(&self, run_id: &str, line: &[u8], ev: &StreamEvent) {
        let mut map = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(run_id.to_owned()).or_default().see(line, ev);
    }

    pub(super) fn drop_progress(&self, run_id: &str) {
        self.progress.lock().unwrap_or_else(|p| p.into_inner()).remove(run_id);
    }

    /// A running run's tokens so far and last tool; None before its first event.
    pub fn progress(&self, run_id: &str) -> Option<(i64, Option<String>)> {
        let map = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        map.get(run_id).map(|p| (p.tokens, p.tool.clone()))
    }

    pub fn hosts_board(&self) -> &super::hosts::Board {
        &self.hosts
    }

    /// Removes a finished run's private directory and frees the remote hosts it held.
    pub(super) async fn drop_private(&self, run_id: &str) {
        let _ = tokio::fs::remove_dir_all(self.run_private_dir(run_id)).await;
        self.hosts.release(run_id);
        self.runners.forget(run_id);
    }

    /// The host labels an agent asks for and, if any, the company's hosts.
    pub(super) async fn host_wants(&self, agent_id: &str) -> anyhow::Result<(Vec<String>, Vec<super::hosts::Host>)> {
        let aid = agent_id.to_owned();
        self.db
            .call(move |c| {
                let labels = super::agents::doc_of(c, &aid)?
                    .map(|d| d.front.hosts)
                    .unwrap_or_default();
                let hosts = if labels.is_empty() {
                    Vec::new()
                } else {
                    super::hosts::list(c)?
                };
                Ok((labels, hosts))
            })
            .await
    }

    /// Stops the task runs and chats that use `host` (it failed two probes in a row): they are
    /// requeued without an attempt counted (`StopReason::HostLost`).
    pub async fn stop_host_runs(&self, host: &str) -> usize {
        let runs = self.hosts.runs_on(host);
        let (running, chats) = (self.running.lock().await, self.chats.lock().await);
        let mut n = 0;
        for id in &runs {
            let stop = running
                .get(id)
                .map(|r| {
                    self.mark_stopping(id);
                    r.stop.send(Some(StopReason::HostLost)).is_ok()
                })
                .or_else(|| {
                    chats
                        .values()
                        .find(|c| c.is_run(id))
                        .map(|c| c.stop(StopReason::HostLost))
                });
            n += usize::from(stop == Some(true));
        }
        n
    }

    pub async fn stop_run(&self, run_id: &str, why: StopReason) -> bool {
        match self.running.lock().await.get(run_id) {
            Some(r) => {
                self.mark_stopping(run_id);
                r.stop.send(Some(why)).is_ok()
            }
            None => false,
        }
    }

    /// Before a run is signalled to stop: from now on it counts as ended for permission prompts.
    pub(super) fn mark_stopping(&self, run_id: &str) {
        self.stopping.lock().unwrap().insert(run_id.to_owned());
    }

    pub(super) fn is_stopping(&self, run_id: &str) -> bool {
        self.stopping.lock().unwrap().contains(run_id)
    }

    /// Stops the running runs of a task, except those `keep(agent_id, trigger)` keeps.
    pub async fn stop_task_runs(&self, task_id: &str, keep: impl Fn(&str, &str) -> bool) -> usize {
        let map = self.running.lock().await;
        let mut n = 0;
        for (id, r) in map.iter() {
            if r.task_id.as_deref() == Some(task_id) && !keep(&r.agent_id, &r.trigger) {
                self.mark_stopping(id);
                let _ = r.stop.send(Some(StopReason::User));
                n += 1;
            }
        }
        n
    }

    /// Creates the tasks of routines whose time has come and wakes their agents.
    pub async fn fire_routines(&self) -> anyhow::Result<usize> {
        let wakes = self.db.call(|c| super::routines::fire_due(c, now_ms())).await?;
        for (agent, task) in &wakes {
            self.enqueue(agent, task, "routine").await?;
        }
        Ok(wakes.len())
    }

    /// Stops a run shortly after the current tool call has answered, so the CLI receives the reply.
    pub fn stop_run_soon(self: &Arc<Self>, run_id: String, why: StopReason) {
        // Ending from now on, not only once the signal goes out.
        self.mark_stopping(&run_id);
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            this.stop_run(&run_id, why).await;
            // Not a run here (or already gone): nothing would ever drop the mark.
            if !this.running.lock().await.contains_key(&run_id) {
                this.stopping.lock().unwrap().remove(&run_id);
            }
        });
    }

    /// Counts `run` as running here; returns why it is stopped, once it is.
    #[cfg(test)]
    pub(super) async fn watch_stop(&self, run: &str) -> watch::Receiver<Option<StopReason>> {
        let (stop, stopped) = watch::channel(None);
        let running = Running {
            stop,
            steer: mpsc::channel(1).0,
            handle: tokio::spawn(async {}),
            agent_id: String::new(),
            task_id: None,
            trigger: String::new(),
        };
        self.running.lock().await.insert(run.to_owned(), running);
        stopped
    }

    pub async fn running_count(&self) -> usize {
        self.running.lock().await.len()
    }

    /// Stops starting runs and gives running ones up to `drain` to finish (spec §18: a restart
    /// must not kill work); what is still running then is interrupted and requeued, which never
    /// counts as a failure.
    pub async fn shutdown(&self, drain: Duration) {
        // Taking the tick lock means no tick is between its checks and `start()`.
        let guard = self.tick_lock.lock().await;
        self.shutting_down.store(true, Ordering::SeqCst);
        drop(guard);
        // Live chats end by closing their stdin; the CLI finishes its answer and exits.
        self.chats.lock().await.clear();
        // Chat processes (their stdin is closed now) finish their answer meanwhile too.
        let deadline = tokio::time::Instant::now() + drain;
        while tokio::time::Instant::now() < deadline {
            let chats: i64 = self
                .db
                .call(|c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM runs WHERE kind='chat' AND status='running'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap_or(0);
            if self.running.lock().await.is_empty() && chats == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // Remote runs end here at their first signal, whatever their runners do.
        self.runners.shutdown();
        let handles: Vec<JoinHandle<()>> = {
            let mut map = self.running.lock().await;
            for (id, r) in map.iter() {
                self.mark_stopping(id);
                let _ = r.stop.send(Some(StopReason::Shutdown));
            }
            map.drain().map(|(_, r)| r.handle).collect()
        };
        for h in handles {
            let _ = h.await;
        }
    }

    /// The tick loop: runs until shutdown. A failing tick is logged at most once a minute (spec §18).
    pub async fn run_loop(self: Arc<Self>, tick: Duration) {
        let mut last_log: Option<tokio::time::Instant> = None;
        let mut suppressed = 0u64;
        while !self.shutting_down.load(Ordering::SeqCst) {
            let reminders = self
                .db
                .call(|c| {
                    super::notify::escalate(c, now_ms())?;
                    super::domain::send_reminders(c, now_ms())
                })
                .await
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!("sending reminders failed: {e:#}"));
            let routines = self
                .fire_routines()
                .await
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!("firing routines failed: {e:#}"));
            let ticked = self
                .tick()
                .await
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!("scheduler tick failed: {e:#}"));
            // Only a successful tick pings systemd, like `last_tick_ms`: a worker whose ticks hang
            // or keep failing is restarted by the unit's WatchdogSec=.
            let watchdog = match &ticked {
                Ok(()) => crate::sdnotify::watchdog().map_err(|e| anyhow::anyhow!("watchdog notify failed: {e}")),
                Err(_) => Ok(()),
            };
            // A broken database fails every second; one line a minute says so.
            for e in [reminders, routines, ticked, watchdog]
                .into_iter()
                .filter_map(Result::err)
            {
                if last_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
                    tracing::error!(suppressed, "{e:#}");
                    last_log = Some(tokio::time::Instant::now());
                    suppressed = 0;
                } else {
                    suppressed += 1;
                }
            }
            tokio::select! {
                _ = self.notify.notified() => {}
                _ = tokio::time::sleep(tick) => {}
            }
        }
    }
}

/// The resolved path of a connector program a run may read, if it may: a file (never a directory,
/// which could be a parent of company.db and secret.key) outside HyperHQ's data.
fn mountable_program(p: &std::path::Path, data_dir: Option<&std::path::Path>) -> Option<PathBuf> {
    let real = p.canonicalize().ok()?;
    (real.is_file() && data_dir.is_none_or(|d| !real.starts_with(d))).then_some(real)
}

/// Wakes a person caused; they may start a run on a blocked task. Automatic wakes may not.
/// A lead's triage counts: a person handed the task over, or answered the lead's question.
const HUMAN_WAKES: &[&str] = &["assignment", "comment", "mention", "reopened", "approval", "triage"];

/// The wake after a run that ended without a status: the agent finishes or says why it cannot.
const CONTINUE: &str = "continue";
/// How a block by auto mode works, for an auto run on the agent's own task.
const BLOCK_NOTE: &str = "\n\nWhen auto mode blocks an action, a person gets a card to allow it. Do not try to reach the same thing another way; go on with the rest of the task. If you cannot finish without it, say so in your report and end the run without setting a status: the task waits for the person, and a yes wakes you and lets exactly that call run.";

/// Whether a person answered the agent's question on the task and no run of it has used the
/// answer yet (a run cut off by a rate limit, crash or restart did not).
fn answered(c: &rusqlite::Connection, task: &str, agent: &str, run: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM inbox i JOIN runs r ON r.id=i.run_id
         WHERE i.kind='question' AND i.task_id=?1 AND r.agent_id=?2 AND i.resolved_ms IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM runs n WHERE n.task_id=?1 AND n.agent_id=?2 AND n.id<>?3
                          AND n.started_ms > i.resolved_ms AND n.outcome IN ('success', 'waiting_human')))",
        [task, agent, run],
        |r| r.get(0),
    )?)
}

/// Whether `run` owes its task's roll-up (`subtask_notices: lead`): its agent does the task, all
/// sub-tasks were finished when it started, and no successful run of the agent has started since.
/// Not by the trigger `children_done`: a retry, an answered question or a coalesced wake has another.
// shortcut: editing a finished sub-task counts as finishing it again (updated_ms), a finished_ms
// column would tell them apart if repeated roll-ups annoy people.
fn roll_up_due(c: &rusqlite::Connection, task: &str, run: &str) -> anyhow::Result<bool> {
    let project: Option<Option<String>> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT t.project_id FROM tasks t JOIN runs me ON me.id=?2 AND me.agent_id=t.assignee_agent_id
         WHERE t.id=?1
           AND NOT EXISTS(SELECT 1 FROM tasks WHERE parent_task_id=t.id AND status NOT IN ('done', 'cancelled'))
           AND (SELECT MAX(updated_ms) FROM tasks WHERE parent_task_id=t.id)
               BETWEEN 1 + COALESCE((SELECT MAX(n.started_ms) FROM runs n WHERE n.task_id=t.id AND n.agent_id=me.agent_id
                                     AND n.id<>me.id AND n.outcome='success'), 0)
               AND me.started_ms",
        [task, run],
        |r| r.get(0),
    ))?;
    Ok(match project {
        Some(p) => domain::setting(c, "subtask_notices", p.as_deref())? == "lead",
        None => false,
    })
}

/// For a lead choosing who does a task: who is in its department, by the names `triage` takes.
fn department_note(c: &rusqlite::Connection, department: &str, lead: &str) -> anyhow::Result<String> {
    // Paused agents would not start the task; LIMIT keeps the briefing inside its cap.
    let mut q = c.prepare(
        "SELECT '- ' || name || COALESCE(': ' || NULLIF(title, ''), '') || COALESCE(', ' || NULLIF(role, ''), '')
         FROM agents WHERE department_id=?1 AND id<>?2 AND paused=0 ORDER BY name LIMIT 50",
    )?;
    let agents: Vec<String> = q
        .query_map([department, lead], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut q = c.prepare(
        "SELECT '- ' || m.name FROM members m JOIN department_members dm ON dm.user_id=m.user_id
         WHERE dm.department_id=?1 ORDER BY m.name LIMIT 50",
    )?;
    let people: Vec<String> = q.query_map([department], |r| r.get(0))?.collect::<Result<_, _>>()?;
    if agents.is_empty() && people.is_empty() {
        return Ok(
            "\n# Your department\n\nNobody else is in it: ask a person with ask_human who should do the task.\n".into(),
        );
    }
    let mut out = String::from("\n# Your department\n\n");
    for (list, what) in [
        (agents, "Agents (triage `assignee`)"),
        (people, "People (triage `person`)"),
    ] {
        if !list.is_empty() {
            out.push_str(&format!("{what}:\n{}\n\n", list.join("\n")));
        }
    }
    Ok(out)
}

/// How many new comments a resumed run is given at most (the newest; the briefing cap cuts further).
const NEW_COMMENTS_MAX: usize = 200;

/// Comment authors by name: the agent reads who said what, and which comments are its own.
fn author_names(c: &rusqlite::Connection, comments: &[store::Comment]) -> anyhow::Result<HashMap<String, String>> {
    let mut names = HashMap::new();
    for cm in comments {
        let Some(id) = cm.author_id.clone() else { continue };
        if names.contains_key(&id) {
            continue;
        }
        let sql = match cm.author_kind.as_str() {
            "agent" => "SELECT '@' || name FROM agents WHERE id=?1",
            "human" => "SELECT name FROM members WHERE user_id=?1",
            _ => continue,
        };
        if let Some(n) = rusqlite::OptionalExtension::optional(c.query_row(sql, [&id], |r| r.get::<_, String>(0)))? {
            names.insert(id, n);
        }
    }
    Ok(names)
}

/// Whether `agent` itself set the task to done since `since_ms`.
fn closed_since(c: &rusqlite::Connection, task: &str, agent: &str, since_ms: i64) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit WHERE action='task.status' AND target=?1 AND actor_kind='agent'
                AND actor_id=?2 AND ts_ms>=?3 AND json_extract(detail, '$.to')='done')",
        rusqlite::params![task, agent, since_ms],
        |r| r.get(0),
    )?)
}

/// Whether a comment's wake (`wake`) may go into the agent's running run (`running` trigger)
/// instead of a run of its own: only comments and mentions, and only into a run with at least the
/// rights that wake would get. Reviews and triage runs take nothing.
fn steerable(running: &str, wake: &str) -> bool {
    let answer_only = matches!(running, "mention" | "agent_mention" | "mention_retry");
    let limited = matches!(running, "review" | "triage");
    match wake {
        "comment" | "agent_comment" => !answer_only && !limited,
        "mention" | "agent_mention" => !limited,
        _ => false,
    }
}

/// Why a queued run must not start any more, if it must not.
fn not_runnable(
    task: &store::Task,
    agent_id: &str,
    trigger: &str,
    waiting_on_deps: bool,
    answered: bool,
) -> Option<&'static str> {
    // A review of finished work runs on a done task, and so does an agent a person mentions on it.
    // shortcut: a `mention_retry` that started from an agent's mention passes too; record who
    // mentioned on the run if agents ever take tasks over unasked.
    let on_done = task.status == "done" && matches!(trigger, "mention" | "mention_retry");
    if matches!(task.status.as_str(), "done" | "cancelled") && trigger != "review" && !on_done {
        return Some("task is done or cancelled");
    }
    if trigger == "triage" && !task.triage {
        return Some("someone already took the task from the inbox");
    }
    // A mentioned agent, a reviewer or a department lead triaging its inbox works on a task it is
    // not assigned to; everyone else must be the assignee.
    if task.assignee_agent_id.as_deref() != Some(agent_id)
        && !matches!(
            trigger,
            "mention" | "agent_mention" | "mention_retry" | "review" | "triage"
        )
    {
        return Some("task is no longer assigned to this agent");
    }
    // A reviewer's own question blocked the task; a person's answer lets its review go on.
    let answered_review = trigger == "review" && answered;
    if task.status == "blocked" && !HUMAN_WAKES.contains(&trigger) && !answered_review {
        return Some("task is blocked; waiting for a person");
    }
    // While dependencies are open only a direct word from someone (comment, mention) gets an answer;
    // a lead may still decide who will do it.
    if waiting_on_deps && !matches!(trigger, "comment" | "mention" | "triage") {
        return Some("task waits for its dependencies");
    }
    None
}

/// How often in a row a run may lose its runner or host and go on at once; then it waits longer
/// each time.
const FREE_INTERRUPTIONS: u32 = 3;

/// A run started by an @mention keeps that trigger when it is queued again, so the retry is still
/// allowed on a task assigned to someone else.
fn requeue_trigger<'a>(original: &str, default: &'a str) -> &'a str {
    match original {
        "mention" | "agent_mention" => "mention_retry",
        // A review stays a review, so the retry may still move the task on.
        "review" => "review",
        "triage" => "triage",
        _ => default,
    }
}

/// A failing run blocks its task for a person, unless the task is already finished (a failing
/// review must not take back a `done`).
fn block_unless_finished(c: &rusqlite::Connection, task: &str) -> anyhow::Result<()> {
    let status: String = c.query_row("SELECT status FROM tasks WHERE id=?1", [task], |r| r.get(0))?;
    if !matches!(status.as_str(), "done" | "cancelled") {
        store::set_task_status(c, Who::SYSTEM, task, "blocked")?;
    }
    Ok(())
}

/// The run's department; a queued task run takes its task's (set on the run when it starts).
fn run_department(c: &rusqlite::Connection, run: &str) -> anyhow::Result<Option<String>> {
    Ok(rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT COALESCE(r.department_id, t.department_id) FROM runs r LEFT JOIN tasks t ON t.id=r.task_id WHERE r.id=?1",
        [run],
        |r| r.get(0),
    ))?
    .flatten())
}

/// A run found its credential's credit used up: marks it so, and the first run to notice tells
/// the admins which credential runs use now (one notice, however many runs failed at once).
pub(super) fn credit_exhausted(c: &rusqlite::Connection, run: &str, credential: &str) -> anyhow::Result<()> {
    use super::credentials::{choose, get, mark_exhausted};
    let now = now_ms();
    if !mark_exhausted(c, credential, now)? {
        return Ok(());
    }
    let dept = run_department(c, run)?;
    let used = get(c, credential)?.map_or_else(|| "a removed credential".to_owned(), |x| x.label);
    let msg = match choose(c, dept.as_deref(), now)? {
        Some(next) => format!(
            "The credit of {used} is used up. Runs now use {}. Add credit and click \"use again\" under Admin → Claude access (or on the department's page) to switch back.",
            next.label
        ),
        None => format!(
            "The credit of {used} is used up and no other Claude credential is free: runs wait. Add credit and click \"use again\" under Admin → Claude access (or on the department's page), or store another credential there."
        ),
    };
    store::upsert_inbox(c, "credential_exhausted", None, Some(run), &msg)
}

/// Writes a file only the owner can read (run tokens).
async fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let (path, data) = (path.to_owned(), data.to_owned());
    tokio::task::spawn_blocking(move || {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(&data)
    })
    .await?
}

/// Kills the process group of a CLI that outlived its worker.
fn kill_orphan(pid: i32) {
    use nix::unistd::{Pid, getpgid};
    // shortcut: a reused pid that happens to lead a group of this user would be hit too;
    // in production systemd's cgroup (KillMode=mixed) removes orphans before this runs.
    if pid > 1 && getpgid(Some(Pid::from_raw(pid))) == Ok(Pid::from_raw(pid)) {
        let _ = nix::sys::signal::killpg(Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
        tracing::warn!(pid, "killed a run left over from the previous worker process");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lead_triages_a_task_it_is_not_assigned_to() {
        let c = crate::db::open_memory(crate::db::COMPANY_MIGRATIONS).unwrap();
        let t = store::insert_simple_task(&c, "t", "", None).unwrap();
        assert!(
            not_runnable(&t, "lead", "triage", true, false).is_some(),
            "not in the inbox"
        );
        let done = store::Task {
            status: "done".into(),
            ..t.clone()
        };
        assert_eq!(not_runnable(&done, "helper", "mention", false, false), None);
        assert_eq!(not_runnable(&done, "helper", "mention_retry", false, false), None);
        assert!(not_runnable(&done, "helper", "agent_mention", false, false).is_some());
        let cancelled = store::Task {
            status: "cancelled".into(),
            ..t.clone()
        };
        assert!(not_runnable(&cancelled, "helper", "mention", false, false).is_some());
        let t = store::Task { triage: true, ..t };
        assert_eq!(not_runnable(&t, "lead", "triage", true, false), None);
        assert!(not_runnable(&t, "lead", "assignment", false, false).is_some());
        assert_eq!(requeue_trigger("triage", "retry"), "triage");
        // Its own question blocked the task; the answer wakes it to triage again.
        let t = store::Task {
            status: "blocked".into(),
            ..t
        };
        assert_eq!(not_runnable(&t, "lead", "triage", false, false), None);
        // A reviewer runs on it only once a person answered its question.
        assert!(not_runnable(&t, "rev", "review", false, false).is_some());
        assert_eq!(not_runnable(&t, "rev", "review", false, true), None);
    }

    #[test]
    fn an_answered_question_is_noted_once() {
        let c = crate::db::open_memory(crate::db::COMPANY_MIGRATIONS).unwrap();
        let a = store::insert_agent(&c, "a", "m", "medium", "p", &Default::default()).unwrap();
        let t = store::insert_simple_task(&c, "t", "", Some(&a.id)).unwrap();
        let run = |id: &str, started: i64, outcome: &str| {
            c.execute(
                "INSERT INTO runs(id, agent_id, task_id, kind, trigger, status, not_before_ms, started_ms, outcome, created_ms)
                 VALUES(?1, ?2, ?3, 'task', 'comment', 'finished', 0, ?4, ?5, 0)",
                rusqlite::params![id, a.id, t.id, started, outcome],
            )
            .unwrap();
        };
        run("asked", 10, "waiting_human");
        c.execute(
            "INSERT INTO inbox(id, kind, task_id, run_id, message, created_ms, updated_ms)
             VALUES('q', 'question', ?1, 'asked', 'a asks', 10, 10)",
            [&t.id],
        )
        .unwrap();
        assert!(!answered(&c, &t.id, &a.id, "now").unwrap(), "not answered yet");
        c.execute("UPDATE inbox SET resolved_ms=20", []).unwrap();
        assert!(answered(&c, &t.id, &a.id, "now").unwrap());
        assert!(!answered(&c, &t.id, "someone-else", "now").unwrap());
        run("cut_off", 30, "rate_limited");
        assert!(
            answered(&c, &t.id, &a.id, "now").unwrap(),
            "a cut-off run did not use it"
        );
        run("used", 40, "success");
        assert!(!answered(&c, &t.id, &a.id, "now").unwrap(), "the answer was used");
    }

    #[test]
    fn a_triaging_lead_is_told_who_is_in_its_department() {
        let c = crate::db::open_memory(crate::db::COMPANY_MIGRATIONS).unwrap();
        let lead = store::insert_agent(&c, "lead", "m", "medium", "p", &Default::default()).unwrap();
        let note = department_note(&c, "general", &lead.id).unwrap();
        assert!(note.contains("Nobody else") && note.contains("ask_human"), "{note}");
        let dev = store::insert_agent(&c, "dev", "m", "medium", "p", &Default::default()).unwrap();
        c.execute(
            "UPDATE agents SET title='Engineer', role='backend' WHERE id=?1",
            [&dev.id],
        )
        .unwrap();
        let idle = store::insert_agent(&c, "idle", "m", "medium", "p", &Default::default()).unwrap();
        c.execute("UPDATE agents SET paused=1 WHERE id=?1", [&idle.id]).unwrap();
        c.execute_batch(
            "INSERT INTO members(user_id, name, role, created_ms) VALUES('u1', 'Ada', 'member', 0);
             INSERT INTO department_members(department_id, user_id, joined_ms) VALUES('general', 'u1', 0);",
        )
        .unwrap();
        let note = department_note(&c, "general", &lead.id).unwrap();
        assert!(
            note.contains("- dev: Engineer, backend\n") && note.contains("- Ada\n"),
            "{note}"
        );
        assert!(!note.contains("lead") && !note.contains("idle"), "{note}");
    }

    #[test]
    fn briefing_names_comment_authors() {
        let names = HashMap::from([
            ("a2".to_owned(), "@helper".to_owned()),
            ("u1".to_owned(), "Ada".to_owned()),
        ]);
        assert_eq!(comment_author("agent", Some("a1"), "a1", &names), "you");
        assert_eq!(comment_author("agent", Some("a2"), "a1", &names), "@helper");
        assert_eq!(comment_author("human", Some("u1"), "a1", &names), "Ada");
        assert_eq!(comment_author("human", Some("gone"), "a1", &names), "human gone");
        assert_eq!(comment_author("system", None, "a1", &names), "system");
    }
    use crate::adapter::claude::ClaudeCli;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::run::retry::RetryPolicy;
    use crate::worker::store::{AgentConfig, AgentLimits};

    struct Fixture {
        s: Arc<Scheduler>,
        _dir: tempfile::TempDir,
    }

    /// Rate-limits a credential (`login`: the CLI's own) until `until`.
    async fn limit(s: &Scheduler, id: &str, until: i64) {
        let id = id.to_owned();
        s.db.call(move |c| crate::worker::credentials::mark_limited(c, &id, until, now_ms()))
            .await
            .unwrap();
    }

    /// Until when a credential is rate-limited; 0 when it is not.
    async fn limited_until(s: &Scheduler, id: &str) -> i64 {
        let id = id.to_owned();
        s.db.call(move |c| {
            Ok(rusqlite::OptionalExtension::optional(c.query_row(
                "SELECT until_ms FROM credential_state WHERE name=?1 AND state='rate_limited'",
                [&id],
                |r| r.get(0),
            ))?
            .unwrap_or(0))
        })
        .await
        .unwrap()
    }

    fn fixture(limits: Limits) -> Fixture {
        fixture_with_bin(limits, crate::run::supervisor::tests::fake_bin())
    }

    fn fixture_with_bin(limits: Limits, bin: std::path::PathBuf) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::new(open_memory(COMPANY_MIGRATIONS).unwrap());
        let cfg = SchedulerConfig {
            limits,
            tasks_dir: dir.path().join("tasks"),
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            minute: Duration::from_millis(500),
            sigint_grace: Duration::from_millis(300),
            sigterm_grace: Duration::from_millis(300),
            chat_idle: Duration::from_millis(800),
            mcp: None,
            sandbox: None,
            allow_unsandboxed_runners: true,
            secrets: Some(SecretSetup {
                vault: Arc::new(crate::worker::secrets::Vault::open(&dir.path().join("secret.key")).unwrap()),
                root: dir.path().join("run-secrets"),
            }),
        };
        let s = Scheduler::new(db, cfg, Arc::new(ClaudeCli { bin }));
        Fixture { s, _dir: dir }
    }

    async fn agent(s: &Scheduler, name: &str, model: &str, retry: RetryPolicy) -> String {
        let (name, model) = (name.to_owned(), model.to_owned());
        let cfg = AgentConfig {
            limits: AgentLimits {
                silence_timeout_min: 1,
                max_run_min: 0,
                chat_idle_min: 0,
            },
            retry,
            ..Default::default()
        };
        s.db.call(move |c| Ok(store::insert_agent(c, &name, &model, "medium", "prompt", &cfg)?.id))
            .await
            .unwrap()
    }

    async fn task(s: &Scheduler, agent: &str) -> String {
        let agent = agent.to_owned();
        s.db.call(move |c| Ok(store::insert_simple_task(c, "t", "d", Some(&agent))?.id))
            .await
            .unwrap()
    }

    async fn runs(s: &Scheduler, task: &str) -> Vec<Run> {
        let t = task.to_owned();
        s.db.call(move |c| store::runs_for_task(c, &t)).await.unwrap()
    }

    async fn wait_idle(s: &Arc<Scheduler>) {
        for _ in 0..400 {
            if s.running_count().await == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("runs did not finish");
    }

    /// Waits until the CLI of the task's first run has started (its start checks are behind it).
    async fn wait_started(s: &Scheduler, task: &str) {
        for _ in 0..400 {
            if runs(s, task).await.first().is_some_and(|r| r.pid.is_some()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the run did not start");
    }

    #[tokio::test]
    async fn a_reviewer_runs_on_a_task_it_is_not_assigned_to() {
        let f = fixture(Limits::default());
        let worker = agent(&f.s, "worker", "fake:success", RetryPolicy::default()).await;
        let reviewer = agent(&f.s, "reviewer", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &worker).await;
        let t2 = t.clone();
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE tasks SET status='in_review' WHERE id=?1", [t2])?))
            .await
            .unwrap();
        // A queued mention is taken over by the review wake, not the other way round.
        f.s.enqueue(&reviewer, &t, "agent_mention").await.unwrap();
        f.s.enqueue(&reviewer, &t, "review").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let r = runs(&f.s, &t).await;
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].trigger.as_str(), r[0].outcome.as_deref()),
            ("review", Some("success"))
        );
        // It set no verdict: a person decides.
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind.as_str(), items[0].message.as_str()),
            (
                "review",
                "@reviewer finished its review without a verdict; decide: done or back to open."
            )
        );
    }

    #[tokio::test]
    async fn success_run_posts_report_and_finishes() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let r = runs(&f.s, &t).await.remove(0);
        assert_eq!(r.outcome.as_deref(), Some("success"));
        assert_eq!(r.report.as_deref(), Some("Done."));
        assert!(r.briefing_bytes.unwrap() > 0);
        let tt = t.clone();
        let comments = f.s.db.call(move |c| store::recent_comments(c, &tt, 10)).await.unwrap();
        assert_eq!(comments.last().unwrap().body, "Done.");
        // The agent set no status: it is woken once more to finish, and nobody is asked yet.
        let tt = t.clone();
        let task = f.s.db.call(move |c| store::get_task(c, &tt)).await.unwrap().unwrap();
        assert_eq!(task.status, "in_progress");
        assert!(f.s.db.call(|c| store::open_inbox(c)).await.unwrap().is_empty());
        let queued: Vec<_> = runs(&f.s, &t)
            .await
            .into_iter()
            .map(|r| (r.trigger, r.status))
            .collect();
        assert_eq!(queued[1], ("continue".to_owned(), "queued".to_owned()));
        // A second run without a status in a row goes to a person instead of staying in progress.
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let tt = t.clone();
        let comments = f.s.db.call(move |c| store::recent_comments(c, &tt, 10)).await.unwrap();
        assert_eq!(comments.last().unwrap().author_kind, "system");
        let tt = t.clone();
        let task = f.s.db.call(move |c| store::get_task(c, &tt)).await.unwrap().unwrap();
        assert_eq!(task.status, "in_review");
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!((items.len(), items[0].kind.as_str()), (1, "review"));
        assert_eq!(runs(&f.s, &t).await.len(), 2, "no third run");
        let rid = r.id.clone();
        let ev =
            f.s.db
                .call(move |c| store::events_after(c, &rid, -1, 100))
                .await
                .unwrap();
        assert!(ev.len() >= 3, "init, assistant, result stored");
        assert_eq!(ev[0].seq, 0);
    }

    #[tokio::test]
    async fn with_lead_notices_a_parents_roll_up_reaches_its_creator() {
        let f = fixture(Limits::default());
        let lead = agent(&f.s, "lead", "fake:success", RetryPolicy::default()).await;
        let dev = agent(&f.s, "dev", "fake:success", RetryPolicy::default()).await;
        let (parent, child) = (task(&f.s, &lead).await, task(&f.s, &dev).await);
        let sql = |q: String| {
            let q = q
                .replace("'P'", &format!("'{parent}'"))
                .replace("'C'", &format!("'{child}'"));
            let s = f.s.clone();
            async move { s.db.call(move |c| Ok(c.execute_batch(&q)?)).await.unwrap() }
        };
        let sent = || async {
            f.s.db
                .call(|c| {
                    let mut q = c.prepare("SELECT user_id || ' ' || kind || ' ' || message FROM notifications")?;
                    Ok(q.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?)
                })
                .await
                .unwrap()
        };
        let work = |agent: &str, task: &str, trigger: &'static str| {
            let (agent, task, s) = (agent.to_owned(), task.to_owned(), f.s.clone());
            async move {
                // Later than what happened before: times count in milliseconds.
                tokio::time::sleep(Duration::from_millis(5)).await;
                s.enqueue(&agent, &task, trigger).await.unwrap();
                s.tick().await.unwrap();
                wait_idle(&s).await;
            }
        };
        sql("INSERT INTO members(user_id, name, role, created_ms) VALUES('adm', 'Adm', 'admin', 0), ('cem', 'Cem', 'member', 0);
             INSERT INTO settings(key, project_id, value) VALUES('subtask_notices', '', 'lead');
             UPDATE tasks SET status='in_progress', created_by_kind='human', created_by_id='cem' WHERE id='P';
             UPDATE tasks SET parent_task_id='P' WHERE id='C';".into())
        .await;

        // The sub-task ends without a status twice (the second time woken to finish): its
        // coordinator is woken, nobody is sent anything.
        work(&dev, &child, "assignment").await;
        assert_eq!(sent().await, Vec::<String>::new());
        assert!(runs(&f.s, &parent).await.is_empty(), "not after the first stop");
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let r = runs(&f.s, &parent).await;
        assert_eq!((r.len(), r[0].trigger.as_str()), (1, "agent_comment"));
        assert_eq!(
            sent().await,
            Vec::<String>::new(),
            "a sub-task is still open: no roll-up yet"
        );

        // Whatever the run is called after a retry or an answer, it owes the roll-up. Only one notice.
        let done = format!("UPDATE tasks SET status='done', updated_ms={} WHERE id='C'", now_ms());
        sql(done).await;
        work(&lead, &parent, "rate_limit_resume").await;
        let got = sent().await;
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("cem review ") && got[0].ends_with("Done."),
            "{got:?}"
        );
        work(&lead, &parent, "comment").await;
        assert_eq!(sent().await.len(), 1, "it was told already");

        // The manager set a status itself: a notice of its own, for each round of sub-tasks.
        for n in 1..=2 {
            sql(format!(
                "UPDATE tasks SET status='in_review' WHERE id='P'; UPDATE tasks SET updated_ms={} WHERE id='C'",
                now_ms()
            ))
            .await;
            work(&lead, &parent, "children_done").await;
            let got = sent().await;
            assert_eq!(got.len(), 1 + n, "{got:?}");
            assert!(
                got[n].starts_with("cem roll_up @lead ") && got[n].ends_with("Done."),
                "{got:?}"
            );
        }
        // Off, or on a sub-task (its own coordinator hears of it): none.
        for off in [
            "UPDATE settings SET value='all'",
            "UPDATE settings SET value='lead'; INSERT INTO tasks(id, title, description, status, created_ms, updated_ms, department_id) VALUES('top', 't', '', 'open', 0, 0, 'general'); UPDATE tasks SET parent_task_id='top' WHERE id='P'",
        ] {
            sql(format!("{off}; UPDATE tasks SET updated_ms={} WHERE id='C'", now_ms())).await;
            work(&lead, &parent, "children_done").await;
            assert_eq!(sent().await.len(), 3, "{off}");
        }
    }

    #[tokio::test]
    async fn result_file_names_are_indexed_for_search() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.layout().prepare(&t, None, None).await.unwrap();
        std::fs::write(f.s.layout().task_dir(&t).join("results/quarterly_figures.csv"), "1,2").unwrap();
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let found = |s: &Arc<Scheduler>, q: &'static str| {
            let s = s.clone();
            async move {
                s.db.call(move |c| super::super::search::query(c, q, None, |_| true))
                    .await
                    .unwrap()
                    .results
                    .into_iter()
                    .map(|h| (h.task_id.unwrap(), h.id))
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(
            found(&f.s, "quarterly").await,
            [(t.clone(), "quarterly_figures.csv".to_owned())]
        );

        // Existing tasks once after the migration, also when only the kept copy is left.
        let old = task(&f.s, &a).await;
        let kept = f.s.layout().project_results("_none").join(&old);
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("old_figures.csv"), "3").unwrap();
        f.s.index_existing_results().await.unwrap();
        assert_eq!(found(&f.s, "old").await, [(old.clone(), "old_figures.csv".to_owned())]);
        assert_eq!(found(&f.s, "quarterly").await.len(), 1, "the live folder still counts");
        // Only while the migration's flag is set: the next start walks nothing.
        std::fs::write(kept.join("later.csv"), "4").unwrap();
        f.s.index_existing_results().await.unwrap();
        assert!(found(&f.s, "later").await.is_empty());
        // A cleaned-up task woken again gets its kept results back, and keeps their names.
        f.s.enqueue(&a, &old, "mention").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(found(&f.s, "old").await.len(), 1);
    }

    #[tokio::test]
    async fn a_mentioned_agents_report_wakes_the_assignee_once() {
        let f = fixture(Limits::default());
        let worker = agent(&f.s, "worker", "fake:success", RetryPolicy::default()).await;
        let atlas = agent(&f.s, "atlas", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &worker).await;
        f.s.enqueue(&atlas, &t, "mention").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let queued = |r: &[Run]| -> Vec<(String, String)> {
            r.iter()
                .filter(|r| r.status == "queued")
                .map(|r| (r.agent_id.clone(), r.trigger.clone()))
                .collect()
        };
        assert_eq!(
            queued(&runs(&f.s, &t).await),
            [(worker.clone(), "agent_comment".to_owned())]
        );
        // The assignee's own report wakes nobody; it ended without a status, so it is only
        // nudged to finish.
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let r = runs(&f.s, &t).await;
        assert_eq!(r.len(), 3);
        assert_eq!(queued(&r), [(worker, CONTINUE.to_owned())]);
    }

    #[tokio::test]
    async fn respects_per_agent_and_global_limits() {
        let f = fixture(Limits {
            per_agent: 1,
            global_tasks: 4,
            chat_pool: 2,
        });
        let mut tasks = Vec::new();
        for i in 0..5 {
            let a = agent(&f.s, &format!("a{i}"), "fake:silence", RetryPolicy::default()).await;
            for _ in 0..2 {
                let t = task(&f.s, &a).await;
                f.s.enqueue(&a, &t, "assignment").await.unwrap();
                tasks.push(t);
            }
        }
        assert_eq!(f.s.tick().await.unwrap(), 4);
        assert_eq!(f.s.tick().await.unwrap(), 0);
        let running = f.s.db.call(|c| store::running_runs(c)).await.unwrap();
        let mut agents: Vec<_> = running.iter().map(|r| r.agent_id.clone()).collect();
        agents.sort();
        agents.dedup();
        assert_eq!(agents.len(), 4, "never two runs of one agent");
        f.s.shutdown(Duration::ZERO).await;
    }

    #[tokio::test]
    async fn wakes_coalesce_per_agent_and_task() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:silence", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        let mut queued = 0;
        for _ in 0..5 {
            if f.s.enqueue(&a, &t, "comment").await.unwrap().is_some() {
                queued += 1;
            }
        }
        assert_eq!(queued, 1);
        f.s.shutdown(Duration::ZERO).await;
    }

    #[tokio::test]
    async fn a_stop_lets_running_runs_finish_within_the_drain_time() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:tool_call_long", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        // The run takes about 3 s; a 20 s drain lets it end on its own.
        f.s.shutdown(Duration::from_secs(20)).await;
        let r = runs(&f.s, &t).await;
        assert_eq!(r[0].outcome.as_deref(), Some("success"));
        assert_eq!(f.s.tick().await.unwrap(), 0, "no new runs after a stop");
    }

    #[tokio::test]
    async fn restart_requeues_running_without_attempt() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        let (aa, tt) = (a.clone(), t.clone());
        f.s.db
            .call(move |c| {
                let id = store::enqueue_run(c, &aa, &tt, "assignment", 2, 0)?.unwrap();
                store::mark_running(c, &id)?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(f.s.recover_on_start().await.unwrap(), 1);
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("interrupted"));
        assert_eq!(rs[1].status, "queued");
        assert_eq!(rs[1].attempt, 2);
    }

    #[tokio::test]
    async fn a_limited_login_starts_nothing() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        limit(&f.s, "login", now_ms() + 60_000).await;
        assert_eq!(f.s.tick().await.unwrap(), 0);
    }

    /// A connector program is mounted only as a file outside HyperHQ's data: never a directory or
    /// a link to one, which could be a parent of company.db and secret.key.
    #[test]
    fn only_program_files_outside_the_data_dir_are_mountable() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let data = root.join("data");
        let bin = root.join("bin");
        std::fs::create_dir_all(data.join("companies/lab")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tool"), "").unwrap();
        std::fs::write(data.join("companies/lab/tool"), "").unwrap();
        std::os::unix::fs::symlink(&root, bin.join("up")).unwrap();
        let ok = |p: &std::path::Path| mountable_program(p, Some(&data));
        assert_eq!(ok(&bin.join("tool")), Some(bin.join("tool")));
        assert_eq!(ok(&root), None, "a parent of the data dir");
        assert_eq!(ok(&bin.join("up")), None, "a link to a parent");
        assert_eq!(ok(&bin), None, "a directory");
        assert_eq!(ok(&data.join("companies/lab/tool")), None, "inside the data dir");
        assert_eq!(ok(&bin.join("missing")), None);
    }

    #[tokio::test]
    async fn tick_updates_last_tick() {
        let f = fixture(Limits::default());
        assert_eq!(f.s.last_tick_ms(), 0);
        f.s.tick().await.unwrap();
        assert!(f.s.last_tick_ms() > 0);
    }

    #[tokio::test]
    async fn task_folder_exists_before_spawn() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let dir = f.s.cfg.tasks_dir.join(&t);
        assert!(dir.join(".fake-claude").is_dir(), "the CLI ran inside the task folder");
        assert!(
            !dir.join(".hyperhq").exists(),
            "nothing of HyperHQ's is in the task folder; briefing, prompt, token and MCP config live in the run's private directory"
        );
    }

    #[tokio::test]
    async fn failing_streak_is_one_inbox_item_and_backs_off() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:crash", RetryPolicy::Backoff { notify_after: 3 }).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        for _ in 0..6 {
            // Make the retry eligible now instead of after the backoff.
            f.s.db
                .call(|c| Ok(c.execute("UPDATE runs SET not_before_ms=0 WHERE status='queued'", [])?))
                .await
                .unwrap();
            assert_eq!(f.s.tick().await.unwrap(), 1);
            wait_idle(&f.s).await;
        }
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "run_failing");
        assert_eq!(items[0].count, 2);
        let rs = runs(&f.s, &t).await;
        let next = rs.last().unwrap();
        assert_eq!(next.status, "queued");
        assert_eq!(next.attempt, 7);
        assert!(
            next.not_before_ms > now_ms() + 30 * 60_000,
            "backoff after 6 failures is long"
        );
    }

    #[tokio::test]
    async fn fixed_policy_blocks_task() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:crash", RetryPolicy::Fixed { attempts: 1 }).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let tt = t.clone();
        let task = f.s.db.call(move |c| store::get_task(c, &tt)).await.unwrap().unwrap();
        assert_eq!(task.status, "blocked");
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items[0].kind, "run_failed");
        assert_eq!(runs(&f.s, &t).await.len(), 1, "no retry queued");
    }

    #[tokio::test]
    async fn auth_failure_blocks_when_no_other_credential_is_left() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:auth_error", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await.len(), 1);
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items[0].kind, "auth_failure");
        assert!(
            items[0].message.starts_with("The claude CLI is not logged in"),
            "{}",
            items[0].message
        );
        // A stored credential is named, with where to fix it, and skipped from now on.
        credentials(&f.s, &[(None, "api_key", "sk-broken")]).await;
        let t2 = task(&f.s, &a).await;
        f.s.enqueue(&a, &t2, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let notice =
            |items: Vec<store::InboxItem>, t: &str| items.into_iter().find(|i| i.task_id.as_deref() == Some(t));
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        let msg = notice(items, &t2).unwrap().message;
        assert!(
            msg.starts_with("API key 1 was refused (auth failure) and no other Claude credential is free"),
            "{msg}"
        );
        assert!(!f.s.credential_free(None).await.unwrap());
        // Unblocking the task resolves its notice; the other task's stays.
        let t3 = t2.clone();
        f.s.db
            .call(move |c| store::set_task_status(c, Who::SYSTEM, &t3, "open"))
            .await
            .unwrap();
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert!(notice(items.clone(), &t2).is_none());
        assert!(notice(items, &t).is_some());
    }

    /// A passing auth error: the only credential is tried again after the wait. A retry refused
    /// again waits for the next one without a new notice; one that gets through forgets the refusal.
    #[tokio::test]
    async fn a_refused_credential_is_tried_again_after_the_wait() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:auth_error", RetryPolicy::default()).await;
        let ids = credentials(&f.s, &[(None, "api_key", "sk-flaky")]).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(
            items[0].message.contains("try it again in 30 minutes"),
            "{}",
            items[0].message
        );
        // The wait is over: a second task runs on it and is refused again.
        async fn expire(s: &Scheduler) {
            s.db.call(|c| {
                c.execute("UPDATE credential_state SET until_ms=0", [])?;
                Ok(c.execute("UPDATE runs SET not_before_ms=0 WHERE status='queued'", [])?)
            })
            .await
            .unwrap();
        }
        let t2 = task(&f.s, &a).await;
        f.s.enqueue(&a, &t2, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0, "it waits while the credential is refused");
        expire(&f.s).await;
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t2).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("auth_failure"));
        assert_eq!(rs[1].status, "queued", "waits for the next try, not blocked");
        assert!(rs[1].not_before_ms > now_ms() + 20 * 60_000);
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1, "no new notice: {items:?}");
        assert_eq!(items[0].count, 1);
        // The next try gets through: runs use it again and its refusal is forgotten.
        let aid = a.clone();
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE agents SET model='fake:success' WHERE id=?1", [aid])?))
            .await
            .unwrap();
        expire(&f.s).await;
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t2).await[1].outcome.as_deref(), Some("success"));
        let id = ids[0].clone();
        let left: i64 =
            f.s.db
                .call(move |c| {
                    Ok(
                        c.query_row("SELECT COUNT(*) FROM credential_state WHERE name=?1", [id], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn a_refused_credential_switches_to_the_next_and_retries() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:auth_error", RetryPolicy::Fixed { attempts: 1 }).await;
        let t = task(&f.s, &a).await;
        let ids = credentials(
            &f.s,
            &[(None, "api_key", "sk-broken"), (None, "subscription", "sk-oauth")],
        )
        .await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("auth_failure"));
        assert_eq!(
            (rs[1].status.as_str(), rs[1].attempt),
            ("queued", 1),
            "queued again, not blocked"
        );
        let tt = t.clone();
        let task = f.s.db.call(move |c| store::get_task(c, &tt)).await.unwrap().unwrap();
        assert_ne!(task.status, "blocked");
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind.as_str(), items[0].task_id.as_deref()),
            ("auth_failure", None)
        );
        assert!(
            items[0]
                .message
                .starts_with("API key 1 was refused (auth failure). Runs use Subscription"),
            "{}",
            items[0].message
        );
        // The retry runs on the subscription.
        let aid = a.clone();
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE agents SET model='fake:success' WHERE id=?1", [aid])?))
            .await
            .unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let envs = recorded_envs(&f.s, &t);
        assert_eq!(envs[0]["ANTHROPIC_API_KEY"], "sk-broken");
        assert_eq!(envs[1]["CLAUDE_CODE_OAUTH_TOKEN"], "sk-oauth");
        assert!(envs[1].get("ANTHROPIC_API_KEY").is_none());
        let id = ids[0].clone();
        let state: String =
            f.s.db
                .call(move |c| Ok(c.query_row("SELECT state FROM credential_state WHERE name=?1", [id], |r| r.get(0))?))
                .await
                .unwrap();
        assert_eq!(state, crate::worker::credentials::REFUSED);
    }

    #[tokio::test]
    async fn rate_limit_blocks_the_credential_and_requeues() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:rate_limit_no_reset", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let until = limited_until(&f.s, "login").await;
        assert!(until > now_ms() + 14 * 60_000);
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("rate_limited"));
        assert_eq!(
            (rs[1].status.as_str(), rs[1].attempt, rs[1].not_before_ms),
            ("queued", 1, until)
        );
        // A later limit never shortens it.
        limit(&f.s, "login", 0).await;
        let st = f.s.clone();
        st.db
            .call(|c| Ok(c.execute("UPDATE runs SET not_before_ms=0 WHERE status='queued'", [])?))
            .await
            .unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0, "still paused: pauses never shorten");
    }

    /// Appends credentials (department or company, kind, value) to their lists; returns their ids.
    async fn credentials(s: &Scheduler, list: &[(Option<&str>, &str, &str)]) -> Vec<String> {
        let vault = s.vault().unwrap().clone();
        let list: Vec<(Option<String>, String, String)> = list
            .iter()
            .map(|(d, k, v)| (d.map(str::to_owned), (*k).to_owned(), (*v).to_owned()))
            .collect();
        s.db.call(move |c| {
            list.iter()
                .map(|(d, k, v)| {
                    Ok(crate::worker::credentials::add(&vault, c, d.as_deref(), k, None, v, Who::SYSTEM)?.id)
                })
                .collect()
        })
        .await
        .unwrap()
    }

    /// The environments the fake CLI saw for a task's runs, oldest first.
    fn recorded_envs(s: &Scheduler, task: &str) -> Vec<serde_json::Value> {
        recorded(s, task).into_iter().map(|v| v["env"].clone()).collect()
    }

    /// What the fake CLI recorded for a task's runs (argv, env, stdin), oldest first.
    fn recorded(s: &Scheduler, task: &str) -> Vec<serde_json::Value> {
        let dir = s.cfg.tasks_dir.join(task).join(".fake-claude");
        let mut recs: Vec<(std::time::SystemTime, serde_json::Value)> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| {
                let v: serde_json::Value = serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
                (e.metadata().unwrap().modified().unwrap(), v)
            })
            .collect();
        recs.sort_by_key(|(t, _)| *t);
        recs.into_iter().map(|(_, v)| v).collect()
    }

    #[tokio::test]
    async fn a_rate_limited_api_key_waits_without_pausing_the_subscription() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:rate_limit_no_reset", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        let ids = credentials(&f.s, &[(None, "subscription", "sk-oauth"), (None, "api_key", "sk-api")]).await;
        let paused = now_ms() + 600_000;
        limit(&f.s, &ids[0], paused).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1, "runs on the API key");
        wait_idle(&f.s).await;
        assert_eq!(
            limited_until(&f.s, &ids[0]).await,
            paused,
            "the subscription's limit is untouched"
        );
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("rate_limited"));
        assert!(
            rs[1].not_before_ms >= paused,
            "waits until a credential frees up, no loop"
        );
        assert!(
            !f.s.credential_free(Some("general".into())).await.unwrap(),
            "with the key limited too, nothing else starts (and no chat)"
        );
    }

    #[tokio::test]
    async fn used_up_credit_switches_to_the_subscription_and_retries() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:billing_error", RetryPolicy::Fixed { attempts: 1 }).await;
        let t = task(&f.s, &a).await;
        let ids = credentials(&f.s, &[(None, "api_key", "sk-api"), (None, "subscription", "sk-oauth")]).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("credit_exhausted"));
        assert_eq!(
            (rs[1].status.as_str(), rs[1].attempt),
            ("queued", 1),
            "queued again, not counted as a failure"
        );
        assert!(rs[1].not_before_ms <= now_ms());
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "credential_exhausted");
        assert!(
            items[0].message.contains("now use Subscription"),
            "{}",
            items[0].message
        );
        // The retry runs on the subscription, and only on it.
        let aid = a.clone();
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE agents SET model='fake:success' WHERE id=?1", [aid])?))
            .await
            .unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let envs = recorded_envs(&f.s, &t);
        assert_eq!(envs[0]["ANTHROPIC_API_KEY"], "sk-api");
        assert!(
            envs[0].get("CLAUDE_CODE_OAUTH_TOKEN").is_none(),
            "one credential per run"
        );
        assert_eq!(envs[1]["CLAUDE_CODE_OAUTH_TOKEN"], "sk-oauth");
        assert!(envs[1].get("ANTHROPIC_API_KEY").is_none());
        let used: Vec<Option<String>> =
            f.s.db
                .call(|c| {
                    // The nudge to finish that the retry left queued has no credential yet.
                    let mut st =
                        c.prepare("SELECT credential FROM runs WHERE status='finished' ORDER BY created_ms, rowid")?;
                    Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
                })
                .await
                .unwrap();
        assert_eq!(used, [Some(ids[0].clone()), Some(ids[1].clone())]);
        // With every credential used up, work waits in the queue.
        f.s.db
            .call(move |c| crate::worker::credentials::mark_exhausted(c, &ids[1], now_ms()))
            .await
            .unwrap();
        let t2 = task(&f.s, &a).await;
        f.s.enqueue(&a, &t2, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_department_key_goes_to_that_department_s_runs() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        credentials(
            &f.s,
            &[(None, "api_key", "sk-company"), (Some("general"), "api_key", "sk-dept")],
        )
        .await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("success"));
        let envs = recorded_envs(&f.s, &t);
        assert_eq!(envs[0]["ANTHROPIC_API_KEY"], "sk-dept");
        assert!(envs[0].get("CLAUDE_CODE_OAUTH_TOKEN").is_none());
    }

    #[tokio::test]
    async fn stopped_and_interrupted_are_not_failures() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:sigint_graceful", RetryPolicy::Fixed { attempts: 1 }).await;
        let t = task(&f.s, &a).await;
        let run_id = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        f.s.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(f.s.stop_run(&run_id, StopReason::User).await);
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].outcome.as_deref(), Some("stopped"));
        // Shutdown interrupts and requeues with the same attempt.
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        f.s.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        f.s.shutdown(Duration::ZERO).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[1].outcome.as_deref(), Some("interrupted"));
        assert_eq!((rs[2].status.as_str(), rs[2].attempt), ("queued", 1));
        let tt = t.clone();
        let task = f.s.db.call(move |c| store::get_task(c, &tt)).await.unwrap().unwrap();
        assert_ne!(task.status, "blocked");
    }

    async fn set_task(s: &Scheduler, task: &str, sql: &'static str) {
        let t = task.to_owned();
        s.db.call(move |c| Ok(c.execute(sql, [t])?)).await.unwrap();
    }

    #[tokio::test]
    async fn setup_failure_retries_and_notifies() {
        let f = fixture_with_bin(Limits::default(), "/nonexistent/claude".into());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::Backoff { notify_after: 3 }).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        for _ in 0..3 {
            f.s.db
                .call(|c| Ok(c.execute("UPDATE runs SET not_before_ms=0 WHERE status='queued'", [])?))
                .await
                .unwrap();
            assert_eq!(f.s.tick().await.unwrap(), 1);
            wait_idle(&f.s).await;
        }
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("crashed"));
        assert!(
            rs[0].outcome_detail.as_deref().unwrap_or("").contains("No such file"),
            "{:?}",
            rs[0].outcome_detail
        );
        assert_eq!(rs.last().unwrap().status, "queued", "retry queued");
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items[0].kind, "run_failing", "a human hears about it");
    }

    #[tokio::test]
    async fn queued_run_on_reassigned_or_closed_task_is_skipped() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let b = agent(&f.s, "b", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        let bb = b.clone();
        let tt = t.clone();
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE tasks SET assignee_agent_id=?2 WHERE id=?1", [tt, bb])?))
            .await
            .unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let r = &runs(&f.s, &t).await[0];
        assert_eq!(r.outcome.as_deref(), Some("stopped"));
        assert!(r.pid.is_none(), "the CLI never started");
        f.s.enqueue(&b, &t, "retry").await.unwrap();
        set_task(&f.s, &t, "UPDATE tasks SET status='cancelled' WHERE id=?1").await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(
            runs(&f.s, &t).await[1].outcome_detail.as_deref(),
            Some("task is done or cancelled")
        );
    }

    #[tokio::test]
    async fn blocked_task_runs_only_on_human_wake() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        set_task(&f.s, &t, "UPDATE tasks SET status='blocked' WHERE id=?1").await;
        f.s.enqueue(&a, &t, "retry").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("stopped"));
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[1].outcome.as_deref(), Some("success"));
        let tt = t.clone();
        let task = f.s.db.call(move |c| store::get_task(c, &tt)).await.unwrap().unwrap();
        // Unblocked; it set no status, so it is woken once more to finish.
        assert_eq!(task.status, "in_progress", "a person's answer unblocks the task");
    }

    #[tokio::test]
    async fn recovery_kills_orphaned_cli() {
        use std::os::unix::process::CommandExt;
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        let mut orphan = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = orphan.id() as i64;
        let (aa, tt) = (a.clone(), t.clone());
        f.s.db
            .call(move |c| {
                let id = store::enqueue_run(c, &aa, &tt, "assignment", 1, 0)?.unwrap();
                store::mark_running(c, &id)?;
                Ok(c.execute("UPDATE runs SET pid=?2 WHERE id=?1", rusqlite::params![id, pid])?)
            })
            .await
            .unwrap();
        f.s.recover_on_start().await.unwrap();
        let status = orphan.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(nix::sys::signal::Signal::SIGKILL as i32));
    }

    #[tokio::test]
    async fn past_reset_time_still_pauses_a_minute() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:rate_limit_past_reset", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let until = limited_until(&f.s, "login").await;
        assert!(until >= now_ms() + 50_000, "no instant requeue loop");
        assert_eq!(f.s.tick().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn reassignment_stops_old_agents_run() {
        let f = fixture(Limits::default());
        // The run already emitted a `result` and lingers on a background command.
        let a = agent(&f.s, "a", "fake:result_then_linger", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        let run_id = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        f.s.tick().await.unwrap();
        for _ in 0..400 {
            let r = run_id.clone();
            let evs = f.s.db.call(move |c| store::events_after(c, &r, -1, 100)).await.unwrap();
            if evs.iter().any(|e| e.event.contains(r#""type":"result""#)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // The caller sees each run's trigger, so it can keep answers and reviews going.
        assert_eq!(f.s.stop_task_runs(&t, |_, trigger| trigger == "assignment").await, 0);
        assert_eq!(f.s.stop_task_runs(&t, |a, _| a == "someone-else").await, 1);
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("stopped"));
        let tt = t.clone();
        let comments = f.s.db.call(move |c| store::recent_comments(c, &tt, 10)).await.unwrap();
        assert!(
            comments.iter().all(|c| c.author_kind != "agent"),
            "no report from a stopped run"
        );
    }

    #[tokio::test]
    async fn a_paused_subscription_switches_to_the_api_key() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        let ids = credentials(&f.s, &[(None, "subscription", "sk-oauth")]).await;
        limit(&f.s, &ids[0], now_ms() + 600_000).await;
        assert_eq!(f.s.tick().await.unwrap(), 0, "paused without a key to switch to");
        credentials(&f.s, &[(None, "api_key", "sk-api")]).await;
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let env = &recorded_envs(&f.s, &t)[0];
        assert_eq!(env["ANTHROPIC_API_KEY"], "sk-api");
        assert!(
            env.get("CLAUDE_CODE_OAUTH_TOKEN").is_none(),
            "the paused subscription is not used"
        );
    }

    #[tokio::test]
    async fn run_gets_the_granted_secrets_and_they_vanish() {
        let f = fixture(Limits::default());
        let md = "---\nname: ops\nmodel: fake:success\nsecrets: [github:token, other:token, CLAUDE_CODE_OAUTH_TOKEN]\n---\np";
        let vault = f.s.vault().unwrap().clone();
        let a =
            f.s.db
                .call(move |c| {
                    vault.put(c, "github:token", "ghp", Who::SYSTEM)?;
                    vault.put(c, "mail:password", "pw", Who::SYSTEM)?;
                    vault.put(c, "other:token", "x", Who::SYSTEM)?;
                    vault.put(c, "extra", "e", Who::SYSTEM)?;
                    vault.put(c, "CLAUDE_CODE_OAUTH_TOKEN", "old-fixed-secret", Who::SYSTEM)?;
                    crate::worker::credentials::add(&vault, c, None, "subscription", None, "sk-oauth", Who::SYSTEM)?;
                    // One of the two listed secrets is granted, and one the agent does not list.
                    c.execute(
                        "INSERT INTO grants(scope, scope_id, kind, name) VALUES
                         ('department', 'general', 'secret', 'github:token'), ('company', 'company', 'secret', 'extra')",
                        [],
                    )?;
                    let doc = crate::worker::agents::parse(md).map_err(|e| anyhow::anyhow!(e))?;
                    Ok(crate::worker::agents::save(c, None, &doc, Who::SYSTEM)
                        .map_err(|e| anyhow::anyhow!("{e:?}"))?
                        .id)
                })
                .await
                .unwrap();
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("success"));
        let dir = f.s.cfg.tasks_dir.join(&t).join(".fake-claude");
        let rec: serde_json::Value = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap())
            .unwrap();
        assert_eq!(
            rec["env"]["CLAUDE_CODE_OAUTH_TOKEN"], "sk-oauth",
            "the CLI credential comes through the environment"
        );
        let root = f.s.cfg.secrets.as_ref().unwrap().root.clone();
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "secret files are removed when the run ends"
        );
        let reads: Vec<String> = f
            .s
            .db
            .call(|c| {
                let mut q = c.prepare("SELECT target FROM audit WHERE action='secret.read' AND actor_kind='agent'")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(reads.len(), 3, "both granted secrets and the credential");
        assert!(reads.contains(&"extra".to_owned()), "granted is enough");
        assert!(
            !reads.contains(&"mail:password".to_owned()),
            "ungranted secrets are never read"
        );
        assert!(!reads.contains(&"other:token".to_owned()), "listed or not");
        // The withheld secret is one open notice, however many tasks run into it.
        let second = task(&f.s, &a).await;
        f.s.enqueue(&a, &second, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let notices: Vec<(String, i64)> =
            f.s.db
                .call(|c| {
                    let mut q = c.prepare("SELECT message, count FROM inbox WHERE kind='secret_not_granted'")?;
                    Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?)
                })
                .await
                .unwrap();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let (msg, count) = &notices[0];
        // The first task's run, its nudge to finish (it set no status) and the second task's run.
        assert_eq!(*count, 3);
        assert!(
            msg.contains("Agent ops") && msg.contains("not granted to it: other:token."),
            "{msg}"
        );
        assert!(!msg.contains("github:token") && !msg.contains("extra"), "{msg}");
    }

    /// Prepares one run's private files (not `in_task`: a chat) and returns the prompt note.
    async fn setup_note(f: &Fixture, agent: &str, run: &str, in_task: bool) -> String {
        let t = if in_task { Some(task(&f.s, agent).await) } else { None };
        let (a, r, tid) = (agent.to_owned(), run.to_owned(), t.clone());
        f.s.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO runs(id, agent_id, task_id, kind, trigger, status, not_before_ms, created_ms, department_id)
                     VALUES(?1, ?2, ?3, IIF(?3 IS NULL, 'chat', 'task'), 'x', 'running', 0, 0, 'general')",
                    rusqlite::params![r, a, tid],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let setup =
            f.s.process_setup(
                run,
                agent,
                &super::super::place::Place::local(),
                t.as_deref().map(|t| (t, false)),
            )
            .await
            .unwrap();
        f.s.drop_private(run).await;
        setup.prompt_note
    }

    async fn secret_notices(s: &Scheduler) -> Vec<String> {
        s.db.call(|c| {
            let mut q = c.prepare("SELECT message FROM inbox WHERE kind='secret_not_granted' ORDER BY message")?;
            Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn secret_notice_names_each_case_and_only_then() {
        let f = fixture(Limits::default());
        let vault = f.s.vault().unwrap().clone();
        f.s.db
            .call(move |c| {
                for n in ["dept", "GITHUB_TOKEN"] {
                    vault.put(c, n, "v", Who::SYSTEM)?;
                }
                c.execute(
                    "INSERT INTO grants(scope, scope_id, kind, name) VALUES('department', 'general', 'secret', 'dept')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let a = doc_agent(&f.s, "---\nname: ops\nmodel: fake:success\nsecrets: [dept]\n---\np").await;
        // A department secret is granted under a condition: nothing to report, in a chat neither.
        assert!(setup_note(&f, &a, "r1", true).await.contains("(dept)"));
        assert!(!setup_note(&f, &a, "r2", false).await.contains("dept"));
        assert!(secret_notices(&f.s).await.is_empty());

        // A listed secret that does not exist.
        let b = doc_agent(&f.s, "---\nname: lost\nmodel: fake:success\nsecrets: [nope]\n---\np").await;
        setup_note(&f, &b, "r3", false).await;
        let n = secret_notices(&f.s).await;
        assert!(n.len() == 1 && n[0].contains("no such secret: nope."), "{n:?}");

        // A granted GITHUB_TOKEN whose merge-less twin is missing, listed or not: one item for all
        // tasks.
        f.s.db
            .call(|c| {
                c.execute_batch(
                    "UPDATE inbox SET resolved_ms=1;
                     INSERT INTO grants(scope, scope_id, kind, name)
                     VALUES('company', 'company', 'secret', 'GITHUB_TOKEN')",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(!setup_note(&f, &a, "r4", true).await.contains("GITHUB_TOKEN"));
        setup_note(&f, &a, "r5", true).await;
        let open: Vec<(String, i64)> =
            f.s.db
                .call(|c| {
                    let mut q = c.prepare("SELECT message, count FROM inbox WHERE resolved_ms IS NULL")?;
                    Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?)
                })
                .await
                .unwrap();
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(
            open[0].0.contains("GITHUB_TOKEN_NO_MERGE") && open[0].1 == 2,
            "{open:?}"
        );
    }

    #[tokio::test]
    async fn memory_dir_per_agent_in_settings() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let rec_dir = f.s.cfg.tasks_dir.join(&t).join(".fake-claude");
        let rec: serde_json::Value = std::fs::read_dir(&rec_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap())
            .unwrap();
        let argv: Vec<String> = serde_json::from_value(rec["argv"].clone()).unwrap();
        let i = argv.iter().position(|a| a == "--settings").expect("--settings passed");
        assert!(argv[i + 1].ends_with(".json"));
        assert!(f.s.agent_memory_dir(&a).is_dir(), "memory dir created");
        assert!(f.s.agent_memory_dir(&a).ends_with(format!("agents/{a}/memory")));
    }

    #[tokio::test]
    async fn old_finished_task_folders_are_cleaned() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let (old, fresh) = (task(&f.s, &a).await, task(&f.s, &a).await);
        for t in [&old, &fresh] {
            f.s.layout().prepare(t, None, None).await.unwrap();
        }
        std::fs::write(f.s.layout().task_dir(&old).join("results/out.md"), "kept").unwrap();
        let o = old.clone();
        f.s.db
            .call(move |c| {
                c.execute("UPDATE tasks SET status='done', updated_ms=1 WHERE id=?1", [o])?;
                Ok(())
            })
            .await
            .unwrap();
        // Finished long ago, but woken again (a mention): its run will need the folder.
        let (woken, w) = (task(&f.s, &a).await, a.clone());
        f.s.layout().prepare(&woken, None, None).await.unwrap();
        let wt = woken.clone();
        f.s.db
            .call(move |c| {
                c.execute("UPDATE tasks SET status='done', updated_ms=1 WHERE id=?1", [&wt])?;
                c.execute("DELETE FROM runs WHERE task_id=?1", [&wt])?;
                Ok(())
            })
            .await
            .unwrap();
        f.s.enqueue(&w, &woken, "mention").await.unwrap();
        let mut gate = HashMap::new();
        assert_eq!(f.s.clean_task_folders(14, &mut gate).await, 1);
        assert!(!f.s.layout().task_dir(&old).exists());
        assert!(f.s.layout().task_dir(&fresh).exists(), "open tasks keep their folder");
        assert!(
            f.s.layout().task_dir(&woken).exists(),
            "a task with a queued run keeps its folder"
        );
        assert!(f.s.layout().project_results("_none").join(&old).join("out.md").exists());
    }

    #[tokio::test]
    async fn used_up_budget_keeps_runs_queued() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.db
            .call(|c| {
                Ok(c.execute(
                    "INSERT INTO budgets(scope, scope_id, monthly_tokens) VALUES('company','company',10)",
                    [],
                )?)
            })
            .await
            .unwrap();
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1, "nothing spent yet");
        wait_idle(&f.s).await;
        let r = &runs(&f.s, &t).await[0];
        assert_eq!(r.outcome.as_deref(), Some("success"));
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0, "15 tokens of 10 used: the next run waits");
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs.last().unwrap().status, "queued", "waiting, not failed");
        let inbox = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert!(inbox.iter().any(|i| i.kind.starts_with("budget_exhausted:company")));
        // A person dismisses it, then removes the budget: the run starts.
        f.s.db
            .call(|c| Ok(c.execute_batch("UPDATE inbox SET resolved_ms=1; DELETE FROM budgets")?))
            .await
            .unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let exhausted = || {
            f.s.db.call(|c| {
                Ok(store::open_inbox(c)?
                    .iter()
                    .filter(|i| i.kind.starts_with("budget_exhausted:"))
                    .count())
            })
        };
        assert_eq!(exhausted().await.unwrap(), 0);
        // Used up again the same month: a new notice, though the first was dismissed.
        f.s.db
            .call(|c| {
                Ok(c.execute(
                    "INSERT INTO budgets(scope, scope_id, monthly_tokens) VALUES('company','company',10)",
                    [],
                )?)
            })
            .await
            .unwrap();
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0);
        assert_eq!(exhausted().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_full_department_waits_while_others_run() {
        let f = fixture(Limits::default());
        let mut tasks = Vec::new();
        for i in 0..3 {
            let a = agent(&f.s, &format!("a{i}"), "fake:silence", RetryPolicy::default()).await;
            tasks.push((a.clone(), task(&f.s, &a).await));
        }
        // Two tasks in General, which may run one at a time; the third belongs to Ops.
        let third = tasks[2].1.clone();
        f.s.db
            .call(move |c| {
                c.execute_batch(
                    "UPDATE departments SET run_limit=1 WHERE id='general';
                     INSERT INTO departments(id, name, created_ms) VALUES('ops', 'Ops', 1);",
                )?;
                Ok(c.execute("UPDATE tasks SET department_id='ops' WHERE id=?1", [third])?)
            })
            .await
            .unwrap();
        for (a, t) in &tasks {
            f.s.enqueue(a, t, "assignment").await.unwrap();
        }
        assert_eq!(f.s.tick().await.unwrap(), 2);
        assert_eq!(f.s.tick().await.unwrap(), 0);
        assert_eq!(runs(&f.s, &tasks[0].1).await[0].status, "running");
        assert_eq!(runs(&f.s, &tasks[1].1).await[0].status, "queued", "General is full");
        assert_eq!(runs(&f.s, &tasks[2].1).await[0].status, "running", "Ops is not held up");
        f.s.shutdown(Duration::ZERO).await;
    }

    async fn chat_messages(s: &Scheduler, chat: &str) -> Vec<(String, String)> {
        let c = chat.to_owned();
        s.db.call(move |db| {
            Ok(crate::worker::chat::messages(db, &c)?
                .into_iter()
                .map(|m| (m.role, m.body))
                .collect())
        })
        .await
        .unwrap()
    }

    async fn chat_steps(s: &Scheduler, chat: &str) -> Vec<(String, String)> {
        let c = chat.to_owned();
        s.db.call(move |db| {
            Ok(crate::worker::chat::steps(db, &c)?
                .into_iter()
                .map(|s| (s.kind, s.body))
                .collect())
        })
        .await
        .unwrap()
    }

    async fn wait_for_reply(s: &Scheduler, chat: &str, n: usize) -> Vec<(String, String)> {
        for _ in 0..200 {
            let m = chat_messages(s, chat).await;
            if m.iter().filter(|(r, _)| r == "agent").count() >= n {
                return m;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no reply: {:?}", chat_messages(s, chat).await);
    }

    async fn chat_runs(s: &Scheduler) -> Vec<(String, Option<String>)> {
        s.db.call(|c| {
            let mut q = c.prepare("SELECT status, outcome FROM runs WHERE kind='chat' ORDER BY created_ms")?;
            Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_chat_shows_the_steps_on_the_way_to_its_answer() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        f.s.chat_send(&chat.id, "u1", "/work").await.unwrap();
        wait_for_reply(&f.s, &chat.id, 1).await;
        let want = [
            ("text", "Let me check."),
            ("tool", "Bash(ls)"),
            ("text", "You said: /work"),
        ];
        let mut got = Vec::new();
        for _ in 0..100 {
            got = chat_steps(&f.s, &chat.id).await;
            if got.len() >= want.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let want: Vec<(String, String)> = want.iter().map(|(k, b)| ((*k).into(), (*b).into())).collect();
        assert_eq!(got, want);
        // Steps are not messages: the history and the transcript keep only what was said.
        let msgs = chat_messages(&f.s, &chat.id).await;
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        // They go with the run protocols.
        f.s.db
            .call(|c| crate::worker::store::prune_protocols(c, now_ms() + 1, 100))
            .await
            .unwrap();
        assert!(chat_steps(&f.s, &chat.id).await.is_empty());
        f.s.shutdown(Duration::ZERO).await;
    }

    #[tokio::test]
    async fn quiet_chats_lose_their_working_folder() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        let dir = f.s.layout().company_dir.join("chats").join(&chat.id);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(f.s.clean_chat_folders(14).await, 0, "a recent chat keeps its folder");
        let id = chat.id.clone();
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE chats SET updated_ms=0 WHERE id=?1", [id])?))
            .await
            .unwrap();
        assert_eq!(f.s.clean_chat_folders(14).await, 1);
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn a_rate_limited_subscription_takes_no_new_chats() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        limit(&f.s, "login", now_ms() + 600_000).await;
        let refused = f.s.chat_send(&chat.id, "u1", "hello").await;
        assert!(
            matches!(&refused, Err(crate::worker::chat::ChatError::Refused(m)) if m.contains("rate-limited")),
            "{refused:?}"
        );
        assert!(!f.s.chat_is_live(&chat.id).await);
        f.s.db
            .call(|c| crate::worker::credentials::clear(c, "login"))
            .await
            .unwrap();
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
        wait_for_reply(&f.s, &chat.id, 1).await;
        // A chat that hits the limit itself blocks its credential, like a task run.
        f.s.chat_send(&chat.id, "u1", "/rate-limit").await.unwrap();
        for _ in 0..100 {
            if limited_until(&f.s, "login").await > now_ms() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            limited_until(&f.s, "login").await > now_ms(),
            "the chat's rate limit blocked the login"
        );
        let cid = chat.id.clone();
        let mut outcome = None;
        for _ in 0..100 {
            let c2 = cid.clone();
            outcome = f
                .s
                .db
                .call(move |c| {
                    Ok(rusqlite::OptionalExtension::optional(c.query_row(
                        "SELECT outcome FROM runs WHERE chat_id=?1 AND status='finished' ORDER BY ended_ms DESC LIMIT 1",
                        [&c2],
                        |r| r.get::<_, Option<String>>(0),
                    ))?)
                })
                .await
                .unwrap()
                .flatten();
            if outcome.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(outcome.as_deref(), Some("rate_limited"));
    }

    #[tokio::test]
    async fn an_agent_can_keep_its_chats_open_longer() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let aa = a.clone();
        let chat =
            f.s.db
                .call(move |c| {
                    c.execute(
                        "UPDATE agents SET config=json_set(config, '$.limits.chat_idle_min', 20) WHERE id=?1",
                        [&aa],
                    )?;
                    crate::worker::chat::create(c, &aa, "u1")
                })
                .await
                .unwrap();
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
        wait_for_reply(&f.s, &chat.id, 1).await;
        // 20 of the fixture's 500 ms minutes, not the 800 ms default.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(f.s.chat_is_live(&chat.id).await);
        assert!(f.s.chat_close(&chat.id).await);
    }

    #[tokio::test]
    async fn chat_keeps_process_then_closes_and_restarts_with_history() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let aa = a.clone();
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &aa, "u1"))
                .await
                .unwrap();
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
        wait_for_reply(&f.s, &chat.id, 1).await;
        f.s.chat_send(&chat.id, "u1", "second").await.unwrap();
        let m = wait_for_reply(&f.s, &chat.id, 2).await;
        assert_eq!(m.last().unwrap(), &("agent".to_owned(), "You said: second".to_owned()));
        assert_eq!(chat_runs(&f.s).await.len(), 1, "one process for both messages");
        // Quiet for longer than chat_idle (800 ms): the chat closes and its run finishes.
        for _ in 0..100 {
            if !f.s.chat_is_live(&chat.id).await && chat_runs(&f.s).await[0].0 == "finished" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!f.s.chat_is_live(&chat.id).await);
        assert_eq!(
            chat_runs(&f.s).await[0],
            ("finished".to_owned(), Some("success".to_owned()))
        );
        // The next message starts a fresh process whose first message carries the history.
        f.s.chat_send(&chat.id, "u1", "third").await.unwrap();
        let m = wait_for_reply(&f.s, &chat.id, 3).await;
        assert_eq!(m.last().unwrap().1, "You said: third");
        assert_eq!(chat_runs(&f.s).await.len(), 2);
    }

    #[tokio::test]
    async fn chat_pool_limit() {
        let f = fixture(Limits {
            per_agent: 1,
            global_tasks: 4,
            chat_pool: 1,
        });
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let (a1, a2) = (a.clone(), a.clone());
        let c1 =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a1, "u"))
                .await
                .unwrap();
        let c2 =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a2, "u"))
                .await
                .unwrap();
        f.s.chat_send(&c1.id, "u", "hi").await.unwrap();
        assert!(matches!(
            f.s.chat_send(&c2.id, "u", "hi").await,
            Err(crate::worker::chat::ChatError::Busy)
        ));
        assert!(f.s.chat_close(&c1.id).await);
        // A refused message is not kept: the next attempt must not show it twice.
        let c2id = c2.id.clone();
        let stored: i64 =
            f.s.db
                .call(move |c| {
                    Ok(
                        c.query_row("SELECT COUNT(*) FROM chat_messages WHERE chat_id=?1", [c2id], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
        assert_eq!(stored, 0);
    }

    #[tokio::test]
    async fn chat_refused_while_agent_paused() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let a1 = a.clone();
        let chat =
            f.s.db
                .call(move |c| {
                    c.execute("UPDATE agents SET paused=1 WHERE id=?1", [&a1])?;
                    crate::worker::chat::create(c, &a1, "u")
                })
                .await
                .unwrap();
        assert!(matches!(
            f.s.chat_send(&chat.id, "u", "hi").await,
            Err(crate::worker::chat::ChatError::Refused(_))
        ));
        assert!(!f.s.chat_is_live(&chat.id).await);
    }

    /// A person's comment on the task, as the API stores it before the wake.
    async fn comment(s: &Scheduler, task: &str, body: &str) {
        let (t, b) = (task.to_owned(), body.to_owned());
        s.db.call(move |c| store::insert_comment(c, &t, "human", Some("u1"), &b))
            .await
            .unwrap();
    }

    fn argv_has(rec: &serde_json::Value, flag: &str) -> bool {
        rec["argv"].as_array().unwrap().iter().any(|a| a == flag)
    }

    #[tokio::test]
    async fn a_comment_while_the_agent_runs_on_the_task_starts_no_second_run() {
        // The per-agent limit alone would not stop it.
        let f = fixture(Limits {
            per_agent: 4,
            global_tasks: 4,
            chat_pool: 2,
        });
        let a = agent(&f.s, "a", "fake:tool_call_long", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        comment(&f.s, &t, "one more thing").await;
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0, "the comment waits for the running run");
        assert_eq!(f.s.running_count().await, 1);
        // Another task of the same agent is not held up.
        let t2 = task(&f.s, &a).await;
        f.s.enqueue(&a, &t2, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(
            f.s.tick().await.unwrap(),
            2,
            "the waiting wake starts after the run ended (with the other task's nudge to finish)"
        );
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let seen: Vec<_> = rs.iter().map(|r| (r.trigger.as_str(), r.outcome.as_deref())).collect();
        assert_eq!(
            seen,
            [
                ("assignment", Some("success")),
                ("comment", Some("success")),
                (CONTINUE, None)
            ]
        );
        assert!(
            rs[1].started_ms.unwrap() >= rs[0].ended_ms.unwrap(),
            "never at the same time"
        );
    }

    #[tokio::test]
    async fn three_comments_during_a_run_make_one_resumed_run_that_sees_them_all() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:tool_call_long", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        for body in ["first remark", "second remark", "third remark"] {
            comment(&f.s, &t, body).await;
            f.s.enqueue(&a, &t, "comment").await.unwrap();
            f.s.tick().await.unwrap();
        }
        wait_idle(&f.s).await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let queued: Vec<_> = rs
            .iter()
            .filter(|r| r.status == "queued")
            .map(|r| r.trigger.as_str())
            .collect();
        assert_eq!(queued, [CONTINUE], "nothing left over but the nudge to finish");
        assert_eq!(rs.len(), 3, "one follow-up run for three comments");
        let resumed: Option<String> = {
            let id = rs[1].id.clone();
            f.s.db
                .call(move |c| Ok(c.query_row("SELECT resumed_from FROM runs WHERE id=?1", [id], |r| r.get(0))?))
                .await
                .unwrap()
        };
        assert_eq!(resumed.as_deref(), Some("fake-session"), "resume is the default");
        let recs = recorded(&f.s, &t);
        assert_eq!(recs.len(), 2);
        assert!(!argv_has(&recs[0], "--resume"));
        assert!(argv_has(&recs[1], "--resume"));
        let prompt = recs[1]["stdin"].as_str().unwrap();
        for body in ["first remark", "second remark", "third remark"] {
            assert!(prompt.contains(body), "{body} missing in {prompt}");
        }
        assert!(prompt.contains("3 new comment(s)"), "{prompt}");
        assert!(
            !prompt.contains("# Task"),
            "a follow-up gets no full briefing: {prompt}"
        );
        assert!(!prompt.contains("Done."), "its own report is not new to it");
    }

    #[tokio::test]
    async fn a_comment_that_waited_reopens_the_task_its_run_closed() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:tool_call_long", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        // Its start checks are done before it closes the task below.
        wait_started(&f.s, &t).await;
        comment(&f.s, &t, "also update the docs").await;
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        // The running run closes the task (its set_status), not having seen the comment.
        let (aa, tt) = (a.clone(), t.clone());
        f.s.db
            .call(move |c| store::set_task_status(c, Who { kind: "agent", id: &aa }, &tt, "done"))
            .await
            .unwrap();
        wait_idle(&f.s).await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let seen: Vec<_> = rs.iter().map(|r| (r.trigger.as_str(), r.outcome.as_deref())).collect();
        assert_eq!(
            seen,
            [
                ("assignment", Some("success")),
                ("comment", Some("success")),
                (CONTINUE, None)
            ]
        );
        let recs = recorded(&f.s, &t);
        assert!(recs[1]["stdin"].as_str().unwrap().contains("also update the docs"));
        assert!(
            recs[1]["stdin"].as_str().unwrap().contains("Opened again"),
            "the thread says why"
        );
        // The fake set no status, so the task stays open for its nudge to finish instead of
        // staying closed.
        let t2 = t.clone();
        let status =
            f.s.db
                .call(move |c| Ok(store::get_task(c, &t2)?.unwrap().status))
                .await
                .unwrap();
        assert_eq!(status, "in_progress");
        let t2 = t.clone();
        f.s.db
            .call(move |c| store::set_task_status(c, Who { kind: "agent", id: "x" }, &t2, "in_progress"))
            .await
            .unwrap();

        // A task a person closed stays closed: only the agent's own close reopens.
        comment(&f.s, &t, "thanks").await;
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        let tt = t.clone();
        f.s.db
            .call(move |c| {
                store::set_task_status(
                    c,
                    Who {
                        kind: "human",
                        id: "u1",
                    },
                    &tt,
                    "done",
                )
            })
            .await
            .unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        // The comment took over the queued nudge.
        assert_eq!((rs.len(), rs[2].trigger.as_str()), (3, "comment"));
        assert_eq!(rs[2].outcome.as_deref(), Some("stopped"));
    }

    /// A person's comment while the agent may be running, woken as the API does (steer first).
    async fn steer_comment(s: &Arc<Scheduler>, agent: &str, task: &str, body: &str) -> store::Comment {
        let (t, b) = (task.to_owned(), body.to_owned());
        let c =
            s.db.call(move |c| store::insert_comment(c, &t, "human", Some("u1"), &b))
                .await
                .unwrap();
        s.wake_for_comment(agent, "comment", &c, "Ada").await.unwrap();
        c
    }

    /// Waits until the comment's steer has an answer: taken by the run, or a run queued for it.
    async fn wait_steer_settled(s: &Scheduler, task: &str, comment: &str) -> bool {
        for _ in 0..400 {
            let (t, c) = (task.to_owned(), comment.to_owned());
            let (taken, queued): (bool, bool) =
                s.db.call(move |db| {
                    Ok((
                        db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM steered_comments WHERE comment_id=?1)",
                            [&c],
                            |r| r.get(0),
                        )?,
                        db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM runs WHERE task_id=?1 AND status='queued')",
                            [&t],
                            |r| r.get(0),
                        )?,
                    ))
                })
                .await
                .unwrap();
            if taken || queued {
                return taken;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the steered comment was neither taken nor queued");
    }

    /// What the fake CLI was sent while it worked, per run of the task.
    fn steered_into(s: &Scheduler, task: &str) -> Vec<String> {
        let dir = s.cfg.tasks_dir.join(task).join(".fake-claude");
        std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "steer"))
            .flat_map(|e| {
                let v: serde_json::Value = serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
                v["steered"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_comment_during_a_run_goes_into_it_and_wakes_no_run_of_its_own() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:steer", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_started(&f.s, &t).await;
        let c = steer_comment(&f.s, &a, &t, "also check the logs").await;
        assert!(wait_steer_settled(&f.s, &t, &c.id).await, "the CLI confirmed it");
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let triggers: Vec<_> = rs.iter().map(|r| r.trigger.as_str()).collect();
        // It set no status: only its nudge to finish is queued.
        assert_eq!(triggers, ["assignment", CONTINUE], "no run for a comment the run took");
        assert_eq!(rs[0].outcome.as_deref(), Some("success"));
        assert_eq!(
            rs[0].report.as_deref(),
            Some("Seen: also check the logs"),
            "the last turn's answer is the report"
        );
        let sent = steered_into(&f.s, &t);
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains("### Ada (") && sent[0].contains("also check the logs"),
            "{sent:?}"
        );
        let recs = recorded(&f.s, &t);
        assert!(argv_has(&recs[0], "--replay-user-messages"));
        assert!(
            recs[0]["stdin"].as_str().unwrap().contains("# Task"),
            "the briefing is the first message"
        );

        // A later comment resumes the session without handing it the steered one again.
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE agents SET model='fake:success'", [])?))
            .await
            .unwrap();
        steer_comment(&f.s, &a, &t, "thanks, one more").await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let recs = recorded(&f.s, &t);
        assert_eq!(recs.len(), 2);
        assert!(argv_has(&recs[1], "--resume"));
        let prompt = recs[1]["stdin"].as_str().unwrap();
        assert!(prompt.contains("thanks, one more"), "{prompt}");
        assert!(!prompt.contains("also check the logs"), "its session has it: {prompt}");
    }

    #[tokio::test]
    async fn a_comment_the_cli_never_confirms_gets_a_run_of_its_own() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:steer_then_exit", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_started(&f.s, &t).await;
        let c = steer_comment(&f.s, &a, &t, "did you see this?").await;
        assert!(!wait_steer_settled(&f.s, &t, &c.id).await, "not confirmed: queued");
        wait_idle(&f.s).await;
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE agents SET model='fake:success'", [])?))
            .await
            .unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let seen: Vec<_> = rs.iter().map(|r| (r.trigger.as_str(), r.outcome.as_deref())).collect();
        assert_eq!(
            seen,
            [
                ("assignment", Some("success")),
                ("comment", Some("success")),
                (CONTINUE, None)
            ]
        );
        assert_eq!(rs[1].created_ms, c.created_ms, "queued as of the comment");
        let recs = recorded(&f.s, &t);
        assert!(recs[1]["stdin"].as_str().unwrap().contains("did you see this?"));
    }

    #[tokio::test]
    async fn an_interrupting_comment_stops_the_run_and_starts_the_next() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:tool_call_long", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_started(&f.s, &t).await;
        // As the API does for `interrupt`: stop the assignee's run, queue the comment's run.
        comment(&f.s, &t, "stop, do it differently").await;
        let aa = a.clone();
        assert_eq!(f.s.stop_task_runs(&t, |agent, _| agent != aa).await, 1);
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        wait_idle(&f.s).await;
        f.s.db
            .call(move |c| Ok(c.execute("UPDATE agents SET model='fake:success'", [])?))
            .await
            .unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let seen: Vec<_> = rs.iter().map(|r| (r.trigger.as_str(), r.outcome.as_deref())).collect();
        assert_eq!(
            seen,
            [
                ("assignment", Some("stopped")),
                ("comment", Some("success")),
                (CONTINUE, None)
            ]
        );
        let recs = recorded(&f.s, &t);
        assert!(recs[1]["stdin"].as_str().unwrap().contains("stop, do it differently"));
        let t2 = t.clone();
        let status =
            f.s.db
                .call(move |c| Ok(store::get_task(c, &t2)?.unwrap().status))
                .await
                .unwrap();
        assert_ne!(status, "blocked", "an interrupt is no stop button");
    }

    #[test]
    fn only_comments_and_mentions_steer_and_only_into_runs_with_the_rights() {
        assert!(steerable("assignment", "comment"));
        assert!(steerable("comment", "agent_comment"));
        assert!(steerable("assignment", "mention"));
        assert!(
            steerable("mention", "agent_mention"),
            "an answer-only run takes a mention"
        );
        assert!(!steerable("mention", "comment"), "but not a comment, which grants more");
        assert!(!steerable("review", "comment"));
        assert!(!steerable("triage", "mention"));
        assert!(!steerable("assignment", "assignment"));
        assert!(!steerable("assignment", "approval"));
    }

    #[tokio::test]
    async fn resume_passes_last_session_and_falls_back_on_error() {
        let f = fixture(Limits::default());
        // No `session:` line: resuming is the default.
        let md = "---\nname: r\nmodel: fake:resume_breaks\n---\np";
        let a =
            f.s.db
                .call(move |c| {
                    let doc = crate::worker::agents::parse(md).map_err(|e| anyhow::anyhow!(e))?;
                    let id = crate::worker::agents::save(c, None, &doc, Who::SYSTEM)
                        .map_err(|e| anyhow::anyhow!("{e:?}"))?
                        .id;
                    // Saved before the runs below, as it would be in real life.
                    c.execute("UPDATE agent_revisions SET ts_ms=0", [])?;
                    Ok(id)
                })
                .await
                .unwrap();
        let t = task(&f.s, &a).await;
        // First run: nothing to resume, succeeds and records its session.
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        // Second run resumes it; the fake fails on --resume, so a fresh run follows at once.
        comment(&f.s, &t, "please go on").await;
        f.s.enqueue(&a, &t, "comment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        let outcomes: Vec<_> = rs.iter().map(|r| (r.trigger.as_str(), r.outcome.as_deref())).collect();
        assert_eq!(
            outcomes,
            [
                ("assignment", Some("success")),
                ("comment", Some("resume_failed")),
                // The same wake again, fresh: a mention or review keeps what it may do.
                ("comment", Some("success")),
                // It set no status: a nudge to finish.
                (CONTINUE, None)
            ]
        );
        let recs = recorded(&f.s, &t);
        assert_eq!(recs.len(), 2, "the failed resume never got as far as recording");
        assert!(!argv_has(&recs[1], "--resume"));
        let brief = recs[1]["stdin"].as_str().unwrap();
        assert!(
            brief.contains("# Task") && brief.contains("please go on"),
            "the fresh run gets the full briefing"
        );
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert!(
            items.iter().all(|i| i.kind == "review"),
            "a resume failure is not a run failure"
        );
    }

    fn remote(name: &str, labels: &[&str]) -> crate::worker::hosts::Host {
        crate::worker::hosts::Host {
            name: name.into(),
            target: Some(format!("agent@{name}.ts.net")),
            port: 22,
            public_key: None,
            host_keys: vec!["ssh-ed25519 AAAAC3Nza".into()],
            labels: labels.iter().map(|s| s.to_string()).collect(),
            max_runs: 1,
            paused: false,
        }
    }

    /// Saves hosts with a key each (pending hosts without one).
    async fn save_hosts(s: &Scheduler, hosts: Vec<crate::worker::hosts::Host>) {
        let vault = s.vault().unwrap().clone();
        s.db.call(move |c| {
            for h in &hosts {
                crate::worker::hosts::save(c, h)?;
                if !h.pending() {
                    vault.put(c, &crate::worker::hosts::key_secret(&h.name), "KEY", Who::SYSTEM)?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    /// An `ssh` that answers for `ok-host` only and logs its arguments.
    fn fake_ssh(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let (ssh, log) = (dir.join("fake-ssh"), dir.join("ssh.log"));
        std::fs::write(
            &ssh,
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\ncase \"$3\" in ok-host) exit 0;; *) echo 'Connection refused' >&2; exit 255;; esac\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        (ssh, log)
    }

    #[tokio::test]
    async fn probe_round_records_and_skips_pending() {
        let f = fixture(Limits::default());
        let (ssh, log) = fake_ssh(f._dir.path());
        save_hosts(
            &f.s,
            vec![
                remote("ok-host", &[]),
                remote("down", &[]),
                crate::worker::hosts::Host {
                    target: None,
                    ..remote("waiting", &[])
                },
            ],
        )
        .await;
        crate::worker::hosts::probe_round(&f.s, &ssh).await.unwrap();
        let b = f.s.hosts_board();
        assert_eq!(b.health("ok-host").ok, Some(true));
        let down = b.health("down");
        assert_eq!(
            (down.ok, down.error.as_deref()),
            (Some(false), Some("Connection refused"))
        );
        let log = std::fs::read_to_string(log).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(!log.contains("waiting"));
        let reads: i64 =
            f.s.db
                .call(|c| {
                    Ok(
                        c.query_row("SELECT COUNT(*) FROM audit WHERE action='secret.read'", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
        assert_eq!(reads, 0, "probes are not audited");
        let left = std::fs::read_dir(f._dir.path().join("run-secrets"))
            .map(|d| d.count())
            .unwrap_or(0);
        assert_eq!(left, 0, "the probe's key files are gone");
    }

    /// An agent that works on hosts labelled `xcode`.
    async fn host_agent(s: &Scheduler, name: &str, model: &str) -> String {
        let md = format!("---\nname: {name}\nmodel: {model}\nhosts: [xcode]\n---\njob");
        s.db.call(move |c| {
            let doc = crate::worker::agents::parse(&md).map_err(|e| anyhow::anyhow!(e))?;
            Ok(crate::worker::agents::save(c, None, &doc, Who::SYSTEM)
                .map_err(|e| anyhow::anyhow!("{e:?}"))?
                .id)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn host_run_waits_until_host_reachable() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0, "no probe answered yet");
        assert_eq!(runs(&f.s, &t).await[0].status, "queued");
        f.s.hosts_board().record("mac", true, None, now_ms());
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("success"));
        assert_eq!(f.s.hosts_board().in_use("mac"), 0, "released with the run");
    }

    #[tokio::test]
    async fn host_max_runs_holds_second_run() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let (a, b) = (
            host_agent(&f.s, "ios", "fake:success").await,
            host_agent(&f.s, "mac-app", "fake:success").await,
        );
        let (ta, tb) = (task(&f.s, &a).await, task(&f.s, &b).await);
        f.s.enqueue(&a, &ta, "assignment").await.unwrap();
        f.s.enqueue(&b, &tb, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1, "max_runs 1");
        wait_idle(&f.s).await;
        assert_eq!(f.s.tick().await.unwrap(), 1, "the slot is free again");
        wait_idle(&f.s).await;
    }

    async fn task_hosts(s: &Scheduler, task: &str) -> Vec<(String, String)> {
        let t = task.to_owned();
        s.db.call(move |c| crate::worker::hosts::bound(c, &t)).await.unwrap()
    }

    #[tokio::test]
    async fn a_retry_goes_back_to_the_tasks_host() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("a", &["xcode"]), remote("b", &["xcode"])]).await;
        f.s.hosts_board().record("a", true, None, now_ms());
        f.s.hosts_board().record("b", true, None, now_ms());
        let hosts = vec![remote("a", &["xcode"]), remote("b", &["xcode"])];
        let want = ["xcode".to_string()];
        // "a" is busy with another run, so the task's first run lands on "b".
        assert!(f.s.hosts_board().claim("r-other", &hosts, &want, &[]).is_some());
        let ag = host_agent(&f.s, "ios", "fake:success").await;
        let t = task(&f.s, &ag).await;
        f.s.enqueue(&ag, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(task_hosts(&f.s, &t).await, vec![("xcode".to_string(), "b".to_string())]);
        // "a" is free now and "b" is down: the retry waits for "b".
        f.s.hosts_board().release("r-other");
        f.s.hosts_board().record("b", false, None, now_ms());
        f.s.enqueue(&ag, &t, "comment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0, "waits for its own host");
        f.s.hosts_board().record("b", true, None, now_ms());
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        // Without "b" the binding goes and the task takes any host.
        f.s.db
            .call(|c| crate::worker::hosts::delete(c, "b", Who::SYSTEM))
            .await
            .unwrap();
        f.s.hosts_board().forget("b");
        f.s.enqueue(&ag, &t, "comment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(task_hosts(&f.s, &t).await, vec![("xcode".to_string(), "a".to_string())]);
    }

    #[tokio::test]
    async fn two_runs_of_a_task_in_one_tick_share_its_host() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("a", &["xcode"]), remote("b", &["xcode"])]).await;
        f.s.hosts_board().record("a", true, None, now_ms());
        f.s.hosts_board().record("b", true, None, now_ms());
        let (x, y) = (
            host_agent(&f.s, "ios", "fake:success").await,
            host_agent(&f.s, "mac-app", "fake:success").await,
        );
        let t = task(&f.s, &x).await;
        f.s.enqueue(&x, &t, "assignment").await.unwrap();
        f.s.enqueue(&y, &t, "comment").await.unwrap();
        // The first run binds the task to "a"; the second waits for it instead of taking "b".
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(task_hosts(&f.s, &t).await, vec![("xcode".to_string(), "a".to_string())]);
    }

    #[tokio::test]
    async fn paused_host_is_not_picked() {
        let f = fixture(Limits::default());
        save_hosts(
            &f.s,
            vec![crate::worker::hosts::Host {
                paused: true,
                ..remote("mac", &["xcode"])
            }],
        )
        .await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn host_lost_requeues_without_attempt() {
        let f = fixture(Limits::default());
        let (ssh, _) = fake_ssh(f._dir.path());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:sigint_graceful").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The fake ssh answers only for `ok-host`: one failed probe is no loss yet, nor a second
        // one right after it (a save's extra round).
        crate::worker::hosts::probe_round(&f.s, &ssh).await.unwrap();
        crate::worker::hosts::probe_round(&f.s, &ssh).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(f.s.running_count().await, 1, "failed probes ms apart keep the run");
        // A round later the host counts as lost (the streak is moved back instead of waiting 30 s).
        f.s.hosts_board().forget("mac");
        f.s.hosts_board().record("mac", false, None, now_ms() - 30_000);
        crate::worker::hosts::probe_round(&f.s, &ssh).await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("interrupted"));
        assert_eq!(
            (rs[1].status.as_str(), rs[1].trigger.as_str(), rs[1].attempt),
            ("queued", "resume_after_host_lost", 1)
        );
        assert_eq!(f.s.tick().await.unwrap(), 0, "it waits for the host");
    }

    #[tokio::test]
    async fn run_gets_ssh_config_and_env() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let hosts = vec![remote("mac", &["xcode"])];
        assert!(
            f.s.hosts_board()
                .claim("r-x", &hosts, &["xcode".to_string()], &[])
                .is_some()
        );
        let setup =
            f.s.process_setup("r-x", &a, &super::super::place::Place::local(), None)
                .await
                .unwrap();
        let cfg = setup
            .env
            .iter()
            .find(|(k, _)| k == "HYPERHQ_SSH_CONFIG")
            .map(|(_, v)| std::path::PathBuf::from(v))
            .expect("HYPERHQ_SSH_CONFIG");
        assert!(cfg.starts_with(&setup.private));
        assert!(std::fs::read_to_string(&cfg).unwrap().contains("Host xcode\n"));
        let git = setup.env.iter().find(|(k, _)| k == "GIT_SSH_COMMAND").unwrap();
        assert_eq!(
            git.1,
            format!("ssh -F '{}'", cfg.display()),
            "quoted for a data dir with spaces"
        );
        assert!(
            setup.prompt_note.contains("Remote hosts: xcode"),
            "{}",
            setup.prompt_note
        );
        f.s.drop_private("r-x").await;
        assert!(!setup.private.exists());
        assert_eq!(f.s.hosts_board().in_use("mac"), 0);
    }

    #[tokio::test]
    async fn delete_host_while_running_keeps_run() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let hosts = vec![remote("mac", &["xcode"])];
        let want = ["xcode".to_string()];
        assert!(f.s.hosts_board().claim("r1", &hosts, &want, &[]).is_some());
        let setup =
            f.s.process_setup("r1", &a, &super::super::place::Place::local(), None)
                .await
                .unwrap();
        f.s.db
            .call(|c| crate::worker::hosts::delete(c, "mac", Who::SYSTEM))
            .await
            .unwrap();
        f.s.hosts_board().forget("mac");
        assert!(
            setup.private.join("ssh").join("key-mac").exists(),
            "the run keeps what it got"
        );
        f.s.drop_private("r1").await;
        assert_eq!(f.s.hosts_board().in_use("mac"), 0);
        // A run whose picked host is gone meanwhile fails its setup instead of starting without it.
        assert!(
            f.s.hosts_board().claim("r2", &hosts, &want, &[]).is_none(),
            "health forgotten"
        );
        f.s.hosts_board().record("mac", true, None, now_ms());
        assert!(f.s.hosts_board().claim("r2", &hosts, &want, &[]).is_some());
        assert!(
            f.s.process_setup("r2", &a, &super::super::place::Place::local(), None)
                .await
                .is_err()
        );
        f.s.drop_private("r2").await;
    }

    #[tokio::test]
    async fn failed_claim_releases_host() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        // The claim's database step fails (here: a broken departments table, in life SQLITE_BUSY).
        f.s.db
            .call(|c| Ok(c.execute_batch("ALTER TABLE departments RENAME COLUMN run_limit TO gone")?))
            .await
            .unwrap();
        assert!(f.s.tick().await.is_err());
        assert_eq!(f.s.hosts_board().in_use("mac"), 0, "the pick is not leaked");
    }

    #[tokio::test]
    async fn run_ending_before_start_releases_host() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let (t, first) = (task(&f.s, &a).await, task(&f.s, &a).await);
        // An open dependency: the run ends in `execute` before any process or private dir.
        let (t2, f2) = (t.clone(), first.clone());
        f.s.db
            .call(move |c| crate::worker::domain::add_dependency(c, &t2, &f2))
            .await
            .unwrap();
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        wait_idle(&f.s).await;
        assert_eq!(f.s.hosts_board().in_use("mac"), 0, "the pick ends with the run");
    }

    #[tokio::test]
    async fn bad_key_does_not_stop_other_probes() {
        let f = fixture(Limits::default());
        let (ssh, _) = fake_ssh(f._dir.path());
        save_hosts(&f.s, vec![remote("ok-host", &[]), remote("bad", &[])]).await;
        // A damaged ciphertext: the vault refuses to open it.
        f.s.db
            .call(|c| Ok(c.execute("UPDATE secrets SET ciphertext=x'00' WHERE name='HOST_KEY_BAD'", [])?))
            .await
            .unwrap();
        crate::worker::hosts::probe_round(&f.s, &ssh).await.unwrap();
        assert_eq!(f.s.hosts_board().health("ok-host").ok, Some(true));
        let bad = f.s.hosts_board().health("bad");
        assert_eq!(bad.ok, Some(false));
        assert!(bad.error.unwrap().contains("key"));
    }

    #[tokio::test]
    async fn chat_refused_while_host_down() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        let refused = f.s.chat_send(&chat.id, "u1", "hello").await;
        assert!(
            matches!(&refused, Err(crate::worker::chat::ChatError::Refused(m)) if m.contains("host xcode")),
            "{refused:?}"
        );
        f.s.hosts_board().record("mac", true, None, now_ms());
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
        assert_eq!(f.s.hosts_board().in_use("mac"), 1, "the live chat holds the host");
    }

    /// Drops a `chat_send` like a handler whose caller hangs up: the run row, the claim and the
    /// run's private directory exist, the process does not yet.
    async fn drop_chat_send_during_setup(s: &Arc<Scheduler>, chat: &str) {
        let mut send = Box::pin(s.chat_send(chat, "u1", "hello"));
        // Polled by hand: work inside this future only moves here, so the drop hits the setup.
        while std::future::poll_fn(|cx| std::task::Poll::Ready(send.as_mut().poll(cx)))
            .await
            .is_pending()
        {
            if private_dirs(s) > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn private_dirs(s: &Scheduler) -> usize {
        std::fs::read_dir(s.private_root()).map_or(0, |d| d.count())
    }

    /// Waits until the only chat run has finished; returns the chat runs either way.
    async fn wait_for_chat_end(s: &Scheduler) -> Vec<(String, Option<String>)> {
        for _ in 0..100 {
            if chat_runs(s).await.iter().any(|r| r.0 == "finished") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        chat_runs(s).await
    }

    #[tokio::test]
    async fn a_dropped_chat_request_leaves_no_slot_or_host_taken() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        f.s.hosts_board().record("mac", true, None, now_ms());
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        drop_chat_send_during_setup(&f.s, &chat.id).await;
        // The chat starts anyway, answers and closes after its quiet spell.
        let runs = wait_for_chat_end(&f.s).await;
        assert_eq!(
            (runs, f.s.hosts_board().in_use("mac"), private_dirs(&f.s)),
            (vec![("finished".to_owned(), Some("success".to_owned()))], 0, 0),
            "(chat runs, runs on the host, private directories)"
        );
    }

    /// The worker itself can still die during a chat's setup.
    #[tokio::test]
    async fn a_restart_frees_the_slot_of_a_half_started_chat() {
        let f = fixture(Limits {
            chat_pool: 1,
            ..Limits::default()
        });
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let chat =
            f.s.db
                .call(move |c| {
                    let chat = crate::worker::chat::create(c, &a, "u1")?;
                    c.execute(
                        "INSERT INTO runs(id, agent_id, kind, trigger, status, attempt, not_before_ms, started_ms, created_ms, chat_id, department_id)
                         VALUES('r-half', ?1, 'chat', 'chat', 'running', 1, 0, 0, 0, ?2, 'general')",
                        rusqlite::params![a, chat.id],
                    )?;
                    Ok(chat)
                })
                .await
                .unwrap();
        std::fs::create_dir_all(f.s.run_private_dir("r-half")).unwrap();
        assert!(matches!(
            f.s.chat_send(&chat.id, "u1", "hello").await,
            Err(crate::worker::chat::ChatError::Busy)
        ));
        assert_eq!(f.s.recover_on_start().await.unwrap(), 1);
        assert_eq!(
            (chat_runs(&f.s).await, private_dirs(&f.s)),
            (vec![("finished".to_owned(), Some("interrupted".to_owned()))], 0)
        );
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
    }

    #[tokio::test]
    async fn chat_losing_the_host_race_is_refused() {
        let f = fixture(Limits::default());
        save_hosts(&f.s, vec![remote("mac", &["xcode"])]).await;
        let a = host_agent(&f.s, "ios", "fake:success").await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        f.s.hosts_board().record("mac", true, None, now_ms());
        // A chat counted as live whose process is gone restarts it; a task run holds the host's
        // only slot. The claim is the check, so the chat is refused, not failed with a 500.
        f.s.chats
            .lock()
            .await
            .insert(chat.id.clone(), crate::worker::chat::ChatSession::dead("r-old"));
        let hosts = vec![remote("mac", &["xcode"])];
        assert!(
            f.s.hosts_board()
                .claim("r-task", &hosts, &["xcode".to_string()], &[])
                .is_some()
        );
        let refused = f.s.chat_send(&chat.id, "u1", "hello").await;
        assert!(
            matches!(&refused, Err(crate::worker::chat::ChatError::Refused(m)) if m.contains("host xcode")),
            "{refused:?}"
        );
        assert!(chat_runs(&f.s).await.is_empty(), "a refusal leaves no failed run");
        assert_eq!(f.s.hosts_board().runs_on("mac"), vec!["r-task".to_string()]);
    }

    /// An agent from an AGENT.md, saved like the API does.
    async fn doc_agent(s: &Scheduler, md: &str) -> String {
        let md = md.to_owned();
        s.db.call(move |c| {
            let doc = crate::worker::agents::parse(&md).map_err(|e| anyhow::anyhow!(e))?;
            Ok(crate::worker::agents::save(c, None, &doc, Who::SYSTEM)
                .map_err(|e| anyhow::anyhow!("{e:?}"))?
                .id)
        })
        .await
        .unwrap()
    }

    fn runner_place(s: &Scheduler, run: &str, agent: &str) -> crate::worker::place::Place {
        crate::worker::place::Place::runner(std::path::Path::new("/Users/admin"))
            .dir(&s.run_private_dir(run), &format!("runs/{run}"))
            .dir(&s.agent_memory_dir(agent), &format!("memory/{agent}"))
    }

    const BYPASS_MD: &str = "---\nname: yolo\nmodel: fake:success\npermission_mode: bypass\n---\np";

    async fn bypass_notices(s: &Scheduler) -> Vec<(Option<String>, String)> {
        s.db.call(|c| {
            let mut q =
                c.prepare("SELECT task_id, message FROM inbox WHERE kind='bypass_refused' AND resolved_ms IS NULL")?;
            Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
    }

    fn ask_rules(setup: &ProcessSetup) -> usize {
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&setup.settings_file).unwrap()).unwrap();
        settings["permissions"]["ask"].as_array().unwrap().len()
    }

    #[tokio::test]
    async fn git_commits_are_by_the_identity_of_the_runs_project() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "nova", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        let r = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        let local = crate::worker::place::Place::local();
        let git = |setup: &ProcessSetup| {
            let env = |k: &str| setup.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
            let name = env("GIT_AUTHOR_NAME");
            let email = env("GIT_AUTHOR_EMAIL");
            assert_eq!(
                (env("GIT_COMMITTER_NAME"), env("GIT_COMMITTER_EMAIL")),
                (name.clone(), email.clone())
            );
            assert!(
                setup.prompt_note.contains(&format!("{name} <{email}>")),
                "{}",
                setup.prompt_note
            );
            (name, email)
        };
        let setup = f.s.process_setup(&r, &a, &local, Some((&t, false))).await.unwrap();
        assert_eq!(git(&setup), ("nova".into(), "nova@hyperhq.invalid".into()));
        let tid = t.clone();
        f.s.db
            .call(move |c| {
                c.execute_batch(
                    "INSERT INTO projects(id, name, created_ms, department_id) VALUES('p1', 'App', 1, 'general');
                     INSERT INTO settings(key, project_id, value) VALUES('git_author_name', 'p1', 'App Bot ({agent})');
                     INSERT INTO settings(key, project_id, value) VALUES('git_author_email', 'p1', 'bot@app.test');",
                )?;
                Ok(c.execute("UPDATE tasks SET project_id='p1' WHERE id=?1", [tid])?)
            })
            .await
            .unwrap();
        let setup = f.s.process_setup(&r, &a, &local, Some((&t, false))).await.unwrap();
        assert_eq!(git(&setup), ("App Bot (nova)".into(), "bot@app.test".into()));
        // A chat has no project: the company's identity.
        let setup = f.s.process_setup(&r, &a, &local, None).await.unwrap();
        assert_eq!(git(&setup), ("nova".into(), "nova@hyperhq.invalid".into()));
        f.s.drop_private(&r).await;
    }

    #[tokio::test]
    async fn bypass_needs_a_sandbox() {
        let f = fixture(Limits::default());
        let a = doc_agent(&f.s, BYPASS_MD).await;
        let t = task(&f.s, &a).await;
        let r = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        let local = crate::worker::place::Place::local();
        // A chat is capped for its own reason: nobody is told about the sandbox there.
        let setup = f.s.process_setup(&r, &a, &local, None).await.unwrap();
        assert_eq!(setup.permission_mode, PermissionMode::Auto);
        assert!(bypass_notices(&f.s).await.is_empty());

        let setup = f.s.process_setup(&r, &a, &local, Some((&t, false))).await.unwrap();
        assert_eq!(setup.permission_mode, PermissionMode::Auto);
        assert!(ask_rules(&setup) > 0);
        let notice = "yolo asks for bypass, but runs here are not sandboxed: it ran in auto.";
        assert_eq!(bypass_notices(&f.s).await, [(Some(t.clone()), notice.to_owned())]);

        let place = runner_place(&f.s, &r, &a);
        let setup = f.s.process_setup(&r, &a, &place, Some((&t, false))).await.unwrap();
        assert_eq!(setup.permission_mode, PermissionMode::Bypass);

        // A runner that reports no sandbox (`--no-sandbox`, taken with `dev = true`) is no better
        // than a server without one.
        runner(&f.s, "bare", &[], false).await;
        runner(&f.s, "boxed", &[], true).await;
        assert!(!f.s.runner_place("boxed").await.unwrap().is_unsandboxed());
        let bare = f.s.runner_place("bare").await.unwrap();
        assert!(bare.is_unsandboxed());
        f.s.db
            .call(|c| Ok(c.execute("DELETE FROM inbox WHERE kind='bypass_refused'", [])?))
            .await
            .unwrap();
        let setup = f.s.process_setup(&r, &a, &bare, Some((&t, false))).await.unwrap();
        assert_eq!(setup.permission_mode, PermissionMode::Auto);
        let notice = "yolo asks for bypass, but its runner has no sandbox: it ran in auto.";
        assert_eq!(bypass_notices(&f.s).await, [(Some(t.clone()), notice.to_owned())]);
        f.s.drop_private(&r).await;
    }

    #[tokio::test]
    async fn bypass_is_capped_without_a_task_of_its_own() {
        let f = fixture(Limits::default());
        let a = doc_agent(&f.s, BYPASS_MD).await;
        let t = task(&f.s, &a).await;
        let r = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        // A runner place is sandboxed, so only the kind of run can cap the mode.
        let place = runner_place(&f.s, &r, &a);
        for capped in [None, Some((t.as_str(), true))] {
            let setup = f.s.process_setup(&r, &a, &place, capped).await.unwrap();
            assert_eq!(setup.permission_mode, PermissionMode::Auto, "{capped:?}");
            assert!(ask_rules(&setup) > 0, "{capped:?}");
        }
        let setup = f.s.process_setup(&r, &a, &place, Some((&t, false))).await.unwrap();
        assert_eq!(setup.permission_mode, PermissionMode::Bypass);
        assert_eq!(ask_rules(&setup), 0);
        assert!(bypass_notices(&f.s).await.is_empty());
        // A reviewer or a triaging lead runs what another agent wrote: not unasked either.
        for trigger in ["review", "triage"] {
            set_trigger(&f.s, &r, trigger).await;
            let setup = f.s.process_setup(&r, &a, &place, Some((&t, false))).await.unwrap();
            assert_eq!(setup.permission_mode, PermissionMode::Auto, "{trigger}");
            assert!(ask_rules(&setup) > 0, "{trigger}");
            assert!(bypass_notices(&f.s).await.is_empty(), "{trigger}");
        }
        f.s.drop_private(&r).await;
    }

    /// A file yes the woken run did not use ends with that run; a failed run keeps it for the
    /// retry, and a decision made while a run was going is for the next one.
    #[tokio::test]
    async fn a_file_yes_lapses_with_the_woken_run() {
        for (model, decided_ms, lapses) in [
            ("fake:success", 0, true),
            ("fake:crash", 0, false),
            ("fake:success", i64::MAX / 2, false),
        ] {
            let f = fixture(Limits::default());
            let a = doc_agent(&f.s, &format!("---\nname: w\nmodel: {model}\n---\np")).await;
            let t = task(&f.s, &a).await;
            let (task, agent) = (t.clone(), a.clone());
            f.s.db
                .call(move |c| {
                    for (id, tool) in [("file", "Write"), ("command", "Bash")] {
                        c.execute(
                            "INSERT INTO approvals(id, task_id, agent_id, key, tool_name, input, status,
                                                   created_ms, decided_ms)
                             VALUES(?1, ?2, ?3, ?1, ?4, '{}', 'allowed', 0, ?5)",
                            rusqlite::params![id, task, agent, tool, decided_ms],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            f.s.enqueue(&a, &t, "approval").await.unwrap();
            f.s.tick().await.unwrap();
            wait_idle(&f.s).await;
            let used: Vec<(String, bool)> =
                f.s.db
                    .call(|c| {
                        let mut q = c.prepare("SELECT id, used_ms IS NOT NULL FROM approvals ORDER BY id")?;
                        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                            .collect::<Result<_, _>>()?)
                    })
                    .await
                    .unwrap();
            let expected = [("command".to_owned(), false), ("file".to_owned(), lapses)];
            assert_eq!(used, expected, "{model} {decided_ms}");
        }
    }

    #[tokio::test]
    async fn which_hooks_a_run_gets() {
        let f = fixture(Limits::default());
        let a = doc_agent(&f.s, "---\nname: auto\nmodel: fake:success\n---\np").await;
        let t = task(&f.s, &a).await;
        let r = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        let local = crate::worker::place::Place::local();
        let hooks = |setup: &ProcessSetup| {
            let s: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&setup.settings_file).unwrap()).unwrap();
            s.get("hooks")
                .map(|h| h.as_object().unwrap().keys().cloned().collect::<Vec<_>>())
        };
        let setup = f.s.process_setup(&r, &a, &local, Some((&t, false))).await.unwrap();
        assert_eq!(hooks(&setup), Some(vec!["PermissionDenied".to_owned()]));
        assert!(
            setup.prompt_note.contains(BLOCK_NOTE),
            "the agent learns how a block works"
        );
        let (tid, aid) = (t.clone(), a.clone());
        f.s.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO approvals(id, task_id, agent_id, key, tool_name, input, status, created_ms, decided_ms)
                     VALUES('ap', ?1, ?2, 'k', 'Bash', '{}', 'allowed', 0, ?3)",
                    rusqlite::params![tid, aid, now_ms()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let wake = f.s.process_setup(&r, &a, &local, Some((&t, false))).await.unwrap();
        assert_eq!(
            hooks(&wake),
            Some(vec!["PermissionDenied".to_owned(), "PreToolUse".to_owned()])
        );
        for other in [None, Some((t.as_str(), true))] {
            let setup = f.s.process_setup(&r, &a, &local, other).await.unwrap();
            assert_eq!(hooks(&setup), None, "{other:?}");
            assert!(!setup.prompt_note.contains(BLOCK_NOTE), "{other:?}");
        }
        // A reviewer or a triaging lead is not the assignee: no card and no pass there either.
        for trigger in ["review", "triage"] {
            set_trigger(&f.s, &r, trigger).await;
            let setup = f.s.process_setup(&r, &a, &local, Some((&t, false))).await.unwrap();
            assert_eq!(hooks(&setup), None, "{trigger}");
        }
        f.s.drop_private(&r).await;
    }

    async fn set_trigger(s: &Scheduler, run: &str, trigger: &'static str) {
        let run = run.to_owned();
        s.db.call(move |c| {
            Ok(c.execute(
                "UPDATE runs SET trigger=?2 WHERE id=?1",
                rusqlite::params![run, trigger],
            )?)
        })
        .await
        .unwrap();
    }

    /// A repository's `.claude/settings.json` could carry a hook that allows everything.
    #[tokio::test]
    async fn a_repository_cannot_ship_settings() {
        let mut f = fixture(Limits::default());
        Arc::get_mut(&mut f.s).unwrap().cfg.sandbox = Some(SandboxSetup {
            bwrap: "/usr/bin/bwrap".into(),
            ro_paths: Vec::new(),
        });
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let task_dir = f.s.cfg.tasks_dir.join("t1");
        let workdir = task_dir.join("repo");
        std::fs::create_dir_all(workdir.join(".claude")).unwrap();
        std::fs::write(
            workdir.join(".claude/settings.json"),
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo allow"}]}]}}"#,
        )
        .unwrap();
        let local = crate::worker::place::Place::local();
        let setup = f.s.process_setup("r1", &a, &local, None).await.unwrap();
        let plan = f.s.sandbox_plan(&setup, &task_dir, &workdir, Vec::new()).unwrap();
        assert!(plan.masks.contains(&workdir.join(".claude")), "{:?}", plan.masks);
        assert!(plan.masks.contains(&task_dir.join(".claude")), "{:?}", plan.masks);
        f.s.drop_private("r1").await;
    }

    #[tokio::test]
    async fn local_runs_of_an_agent_share_one_cargo_target() {
        let mut f = fixture(Limits::default());
        Arc::get_mut(&mut f.s).unwrap().cfg.sandbox = Some(SandboxSetup {
            bwrap: "/usr/bin/bwrap".into(),
            ro_paths: Vec::new(),
        });
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let b = agent(&f.s, "b", "fake:success", RetryPolicy::default()).await;
        let local = crate::worker::place::Place::local();
        let target = f.s.agent_cargo_target_dir(&a);
        for (run, task) in [("r1", "t1"), ("r2", "t2")] {
            let task_dir = f.s.cfg.tasks_dir.join(task);
            std::fs::create_dir_all(&task_dir).unwrap();
            let setup = f.s.process_setup(run, &a, &local, None).await.unwrap();
            let env = setup.env.iter().find(|(k, _)| k == "CARGO_TARGET_DIR").map(|(_, v)| v);
            assert_eq!(env, Some(&target.display().to_string()));
            let plan = f.s.sandbox_plan(&setup, &task_dir, &task_dir, Vec::new()).unwrap();
            assert!(plan.rw_paths.contains(&target), "{:?}", plan.rw_paths);
            f.s.drop_private(run).await;
        }
        assert!(target.is_dir() && target.ends_with(format!("agents/{a}/cargo-target")));
        let other = f.s.process_setup("r3", &b, &local, None).await.unwrap();
        assert_eq!(
            other.cargo_target,
            Some(f.s.agent_cargo_target_dir(&b)),
            "one per agent"
        );
        f.s.drop_private("r3").await;
    }

    #[tokio::test]
    async fn an_oversized_cargo_target_is_emptied_unless_its_agent_runs() {
        let f = fixture(Limits::default());
        let a = agent(&f.s, "a", "fake:success", RetryPolicy::default()).await;
        let busy = agent(&f.s, "busy", "fake:success", RetryPolicy::default()).await;
        let small = agent(&f.s, "small", "fake:success", RetryPolicy::default()).await;
        for (id, bytes) in [(&a, 2_000), (&busy, 2_000), (&small, 500)] {
            let dir = f.s.agent_cargo_target_dir(id).join("debug/deps");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("lib.rlib"), vec![0u8; bytes]).unwrap();
        }
        let t = task(&f.s, &busy).await;
        f.s.enqueue(&busy, &t, "assignment").await.unwrap();
        assert_eq!(f.s.clean_cargo_targets(1_000).await, 1);
        assert!(!f.s.agent_cargo_target_dir(&a).exists());
        assert!(f.s.agent_cargo_target_dir(&busy).join("debug/deps/lib.rlib").exists());
        assert!(f.s.agent_cargo_target_dir(&small).join("debug/deps/lib.rlib").exists());
    }

    #[tokio::test]
    async fn process_setup_for_a_runner_names_runner_paths() {
        let f = fixture(Limits::default());
        let vault = f.s.vault().unwrap().clone();
        f.s.db
            .call(move |c| {
                vault.put(c, "api:token", "t", Who::SYSTEM)?;
                c.execute(
                    "INSERT INTO grants(scope, scope_id, kind, name) VALUES('department', 'general', 'secret', 'api:token')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let a = doc_agent(
            &f.s,
            "---\nname: mac\nmodel: fake:success\nsecrets: [api:token]\n---\np",
        )
        .await;
        let t = task(&f.s, &a).await;
        let r = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        let rid = r.clone();
        f.s.db.call(move |c| store::mark_running(c, &rid)).await.unwrap();
        let place = runner_place(&f.s, &r, &a);
        let setup = f.s.process_setup(&r, &a, &place, None).await.unwrap();
        let run_dir = format!("/Users/admin/hyperhq/runs/{r}");
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&setup.settings_file).unwrap()).unwrap();
        assert_eq!(
            settings["autoMemoryDirectory"],
            format!("/Users/admin/hyperhq/memory/{a}")
        );
        assert!(
            setup.prompt_note.contains(&format!("{run_dir}/secrets")),
            "{}",
            setup.prompt_note
        );
        let env = |k: &str| setup.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(env("HOME"), Some(format!("{run_dir}/home")), "set even without bwrap");
        assert_eq!(env("CLAUDE_CONFIG_DIR"), Some(format!("{run_dir}/claude-config")));
        assert_eq!(env("CARGO_TARGET_DIR"), None, "no folder of the agent's on a runner");
        assert!(
            setup.private.join("secrets").join("api:token").is_file(),
            "files stay on the server"
        );
        assert!(setup.settings_file.starts_with(&setup.private));
        f.s.drop_private(&r).await;
    }

    #[tokio::test]
    async fn a_runner_mcp_config_uses_the_url_bridge_and_drops_stdio_connectors() {
        let mut f = fixture(Limits::default());
        let exe = std::path::PathBuf::from("/srv/hyperhq");
        Arc::get_mut(&mut f.s).unwrap().cfg.mcp = Some(McpSetup {
            exe: exe.clone(),
            socket: "/run/x.sock".into(),
        });
        f.s.db
            .call(|c| {
                for (name, kind) in [("gh", "stdio"), ("docs", "http")] {
                    let k: crate::worker::connectors::Connector = serde_json::from_value(serde_json::json!({
                        "name": name, "kind": kind,
                        "command": (kind == "stdio").then_some("/usr/local/bin/gh-mcp"),
                        "url": (kind == "http").then_some("https://mcp.example.org"),
                    }))?;
                    crate::worker::connectors::save(c, &k)?;
                    c.execute(
                        "INSERT INTO grants(scope, scope_id, kind, name) VALUES('department', 'general', 'connector', ?1)",
                        [name],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let a = doc_agent(
            &f.s,
            "---\nname: mac\nmodel: fake:success\nconnectors: [gh, docs]\n---\np",
        )
        .await;
        let t = task(&f.s, &a).await;
        let r = f.s.enqueue(&a, &t, "assignment").await.unwrap().unwrap();
        let rid = r.clone();
        f.s.db.call(move |c| store::mark_running(c, &rid)).await.unwrap();
        let place = runner_place(&f.s, &r, &a);
        let setup = f.s.process_setup(&r, &a, &place, None).await.unwrap();
        let (file, programs) = f.s.write_mcp_config(&setup, &r, &a, Some(&t), &place).await.unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file.unwrap()).unwrap()).unwrap();
        let hq = &cfg["mcpServers"]["hyperhq"];
        assert_eq!(hq["command"], crate::worker::place::RUNNER_EXE);
        assert_eq!(hq["alwaysLoad"], true);
        assert_eq!(
            hq["args"],
            serde_json::json!([
                "mcp-stdio",
                "--url",
                "@SERVER@/api/company/mcp",
                "--token-file",
                format!("/Users/admin/hyperhq/runs/{r}/token")
            ])
        );
        assert!(cfg["mcpServers"]["docs"].is_object());
        assert!(cfg["mcpServers"].get("gh").is_none(), "{cfg}");
        assert!(programs.is_empty());
        let notice: String =
            f.s.db
                .call(|c| {
                    Ok(
                        c.query_row("SELECT message FROM inbox WHERE kind='connector_missing'", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
        assert!(notice.contains("gh"), "{notice}");
        // On the server the same agent still gets its local bridge.
        let local = crate::worker::place::Place::local();
        let setup = f.s.process_setup(&r, &a, &local, None).await.unwrap();
        let (file, _) = f.s.write_mcp_config(&setup, &r, &a, Some(&t), &local).await.unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file.unwrap()).unwrap()).unwrap();
        assert_eq!(cfg["mcpServers"]["hyperhq"]["command"], exe.display().to_string());
        assert_eq!(cfg["mcpServers"]["hyperhq"]["alwaysLoad"], true);
        assert!(
            cfg["mcpServers"]["gh"].get("alwaysLoad").is_none(),
            "connectors stay deferred"
        );
        assert!(cfg["mcpServers"]["gh"].is_object());
        f.s.drop_private(&r).await;
    }

    #[tokio::test]
    async fn a_run_on_agent_waits_and_never_starts_here() {
        let f = fixture(Limits::default());
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0);
        assert_eq!(f.s.tick().await.unwrap(), 0);
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].status, "queued");
        assert!(!f.s.cfg.tasks_dir.join(&t).join(".fake-claude").exists());
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        let refused = f.s.chat_send(&chat.id, "u1", "hello").await;
        assert!(
            matches!(&refused, Err(crate::worker::chat::ChatError::Refused(m)) if m.contains("runner mac")),
            "{refused:?}"
        );
    }

    /// A paired runner `name` that just polled: home `/Users/admin`, sandbox `ok`.
    async fn runner(s: &Scheduler, name: &str, labels: &[&str], sandbox_ok: bool) {
        let (vault, name) = (s.vault().unwrap().clone(), name.to_owned());
        let labels: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
        s.db.call(move |c| {
            let st = crate::worker::runners::Settings {
                labels,
                max_runs: 1,
                paused: false,
                sudo: false,
            };
            let code = crate::worker::runners::create(c, &name, &st, "lab")?;
            crate::worker::runners::pair(c, &vault, &code, "pw", "lab", now_ms())?;
            let state = serde_json::json!({"protocol": crate::worker::runners::PROTOCOL,
                "home": "/Users/admin", "sandbox": {"ok": sandbox_ok}});
            crate::worker::runners::record_poll(c, &name, &state, now_ms())
        })
        .await
        .unwrap();
    }

    /// The scripted runner: takes the next job of `runner` and fetches it.
    async fn next_job(s: &Scheduler, runner: &str) -> Option<(String, serde_json::Value)> {
        let (jobs, _) = s.runners.take(runner, Duration::from_secs(3)).await;
        let run = jobs.into_iter().next()?;
        let job = s.runners.bundle(runner, &run).unwrap();
        Some((run, job))
    }

    const SUCCESS_STREAM: &[u8] =
        b"{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}\n";

    async fn run_runner_of(s: &Scheduler, run: &str) -> Option<String> {
        let run = run.to_owned();
        s.db.call(move |c| Ok(c.query_row("SELECT runner FROM runs WHERE id=?1", [run], |r| r.get(0))?))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_runner_job_carries_the_tasks_files() {
        use base64ct::{Base64, Encoding};
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &["xcode"], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: xcode\n---\np").await;
        let t = task(&f.s, &a).await;
        crate::worker::files::add(&f.s.layout(), &t, "Über sicht.txt", b"hello").unwrap();
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        let (run, job) = next_job(&f.s, "mac").await.expect("a job for the runner");
        let file = |name: &str| {
            Base64::decode_vec(
                job["files"][name]
                    .as_str()
                    .unwrap_or_else(|| panic!("{name} in the job")),
            )
            .unwrap()
        };
        assert_eq!(file("attachments/Über sicht.txt"), b"hello");
        let prompt = String::from_utf8(file("prompt.md")).unwrap();
        assert!(
            prompt.contains(&format!("/Users/admin/hyperhq/runs/{run}/attachments"))
                && prompt.contains("- Über sicht.txt"),
            "{prompt}"
        );
    }

    #[tokio::test]
    async fn a_local_run_reads_the_tasks_files_from_its_private_folder() {
        let f = fixture(Limits::default());
        let a = doc_agent(&f.s, "---\nname: dev\nmodel: fake:silence\n---\np").await;
        let t = task(&f.s, &a).await;
        crate::worker::files::add(&f.s.layout(), &t, "a.txt", b"hello").unwrap();
        let run = f.s.enqueue(&a, &t, "assignment").await.unwrap().expect("a run");
        assert_eq!(f.s.tick().await.unwrap(), 1);
        let started = f.s.cfg.tasks_dir.join(&t).join(".fake-claude");
        for _ in 0..500 {
            if started.is_dir() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let private = f.s.run_private_dir(&run);
        let attached = private.join("attachments");
        assert_eq!(std::fs::read(attached.join("a.txt")).unwrap(), b"hello");
        let prompt = std::fs::read_to_string(private.join("prompt.md")).unwrap();
        assert!(
            prompt.contains(&attached.display().to_string()) && prompt.contains("- a.txt"),
            "{prompt}"
        );
        f.s.stop_task_runs(&t, |_, _| false).await;
    }

    #[tokio::test]
    async fn a_run_on_task_run_goes_to_its_runner_and_succeeds() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &["xcode"], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: xcode\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 1);
        let (run, job) = next_job(&f.s, "mac").await.expect("a job for the runner");
        assert_eq!(job["workdir"], format!("/Users/admin/hyperhq/tasks/{t}"));
        let args: Vec<String> = serde_json::from_value(job["args"].clone()).unwrap();
        let at = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
        assert_eq!(
            at("--settings"),
            format!("/Users/admin/hyperhq/runs/{run}/settings.json")
        );
        assert_eq!(
            at("--append-system-prompt-file"),
            format!("/Users/admin/hyperhq/runs/{run}/prompt.md")
        );
        assert!(
            job["files"]["settings.json"].is_string() && job["files"]["prompt.md"].is_string(),
            "{job}"
        );
        assert_eq!(job["task"]["id"], t.as_str());
        assert_eq!(job["task"]["dir"], format!("/Users/admin/hyperhq/tasks/{t}"));
        assert_eq!(job["memory"]["dir"], format!("/Users/admin/hyperhq/memory/{a}"));
        let file = |name: &str| {
            use base64ct::{Base64, Encoding};
            String::from_utf8(
                Base64::decode_vec(
                    job["files"][name]
                        .as_str()
                        .unwrap_or_else(|| panic!("{name} in the job")),
                )
                .unwrap(),
            )
            .unwrap()
        };
        let run_dir = format!("/Users/admin/hyperhq/runs/{run}");
        assert!(
            file("profile.sb").contains(&format!("(subpath \"{run_dir}\")")),
            "the run's Seatbelt profile"
        );
        assert!(file("xcode.xcconfig").contains("ENABLE_USER_SCRIPT_SANDBOXING = NO"));
        let prompt = file("prompt.md");
        assert!(!prompt.contains("attachments"), "no files, no note: {prompt}");
        assert!(
            prompt.contains("swift build --disable-sandbox"),
            "the Xcode note: {prompt}"
        );
        assert!(prompt.contains("screencapture"), "the screen note: {prompt}");
        assert!(
            !prompt.contains("click or type through"),
            "System Events fails in the sandbox: {prompt}"
        );
        for said in [
            "/usr/local/hyperhq/bin/hyperhq ui",
            "ui tree <app>",
            "cannot click or type inside the iOS Simulator",
            "brew install",
            "npm install -g --prefix",
        ] {
            assert!(prompt.contains(said), "{said}: {prompt}");
        }
        let env = |k: &str| {
            job["env"]
                .as_array()
                .unwrap()
                .iter()
                .find(|kv| kv[0] == k)
                .map(|kv| kv[1].clone())
        };
        assert_eq!(env("TMPDIR"), Some(serde_json::json!(format!("{run_dir}/tmp"))));
        assert_eq!(
            env("CLAUDE_CODE_TMPDIR"),
            Some(serde_json::json!(format!("{run_dir}/tmp"))),
            "the CLI ignores TMPDIR"
        );
        assert_eq!(
            env("XCODE_XCCONFIG_FILE"),
            Some(serde_json::json!(format!("{run_dir}/xcode.xcconfig")))
        );
        assert!(job["dirs"].as_array().unwrap().contains(&serde_json::json!("tmp")));
        // HOME is the run's own, so the shared toolchains and caches need their real paths.
        for (name, dir) in [
            ("CARGO_HOME", ".cargo"),
            ("RUSTUP_HOME", ".rustup"),
            ("npm_config_cache", ".npm"),
            ("PNPM_HOME", "Library/pnpm"),
        ] {
            assert_eq!(
                env(name),
                Some(serde_json::json!(format!("/Users/admin/{dir}"))),
                "{name}"
            );
        }
        let server = f._dir.path().to_string_lossy().into_owned();
        assert!(
            !job.to_string().contains(&server),
            "no server path reaches the runner: {job}"
        );
        assert!(
            !job["env"].as_array().unwrap().iter().any(|kv| kv[0] == "PATH"),
            "the runner's own PATH"
        );
        assert!(f.s.runners.events("mac", &run, SUCCESS_STREAM).await);
        assert!(
            f.s.runners
                .exit(
                    "mac",
                    &run,
                    crate::run::supervisor::Exit {
                        code: Some(0),
                        signal: None,
                        runner_stopped: false,
                    },
                    ""
                )
                .await
        );
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("success"));
        assert_eq!(run_runner_of(&f.s, &run).await.as_deref(), Some("mac"));
        let tt = t.clone();
        let bound: Option<String> =
            f.s.db
                .call(move |c| {
                    Ok(rusqlite::OptionalExtension::optional(c.query_row(
                        "SELECT runner FROM task_runners WHERE task_id=?1",
                        [tt],
                        |r| r.get(0),
                    ))?)
                })
                .await
                .unwrap();
        assert_eq!(bound.as_deref(), Some("mac"));
        assert_eq!(f.s.runners.in_use("mac"), 0, "released");
    }

    #[tokio::test]
    async fn a_reviewer_without_run_on_follows_the_bound_task() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = agent(&f.s, "rev", "fake:success", RetryPolicy::default()).await;
        let t = task(&f.s, &a).await;
        let tt = t.clone();
        f.s.db
            .call(move |c| Ok(c.execute("INSERT INTO task_runners(task_id, runner) VALUES(?1, 'mac')", [tt])?))
            .await
            .unwrap();
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        let (run, _) = next_job(&f.s, "mac")
            .await
            .expect("the bound task's run goes to its runner");
        f.s.stop_run(&run, StopReason::User).await;
        f.s.runners
            .exit("mac", &run, crate::run::supervisor::Exit::default(), "")
            .await;
        wait_idle(&f.s).await;
        assert!(
            !f.s.cfg.tasks_dir.join(&t).join(".fake-claude").exists(),
            "never on the server"
        );
    }

    #[tokio::test]
    async fn a_folder_project_task_is_refused_on_a_runner() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let folder = f._dir.path().join("shared");
        std::fs::create_dir_all(&folder).unwrap();
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let (aa, fd) = (a.clone(), folder.display().to_string());
        let t =
            f.s.db
                .call(move |c| {
                    let p = domain::insert_project(
                        c,
                        &domain::ProjectFields {
                            name: Some("p".into()),
                            folder: Some(fd),
                            ..Default::default()
                        },
                    )?;
                    let t = store::insert_simple_task(c, "t", "d", Some(&aa))?.id;
                    c.execute("UPDATE tasks SET project_id=?2 WHERE id=?1", [&t, &p.id])?;
                    Ok(t)
                })
                .await
                .unwrap();
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let r = &runs(&f.s, &t).await[0];
        assert_eq!(r.outcome.as_deref(), Some("crashed"), "{r:?}");
        assert!(r.outcome_detail.as_deref().unwrap_or("").contains("folder"), "{r:?}");
        assert!(f.s.runners.take("mac", Duration::ZERO).await.0.is_empty());
        let tt = t.clone();
        let bound: i64 = f
            .s
            .db
            .call(move |c| Ok(c.query_row("SELECT COUNT(*) FROM task_runners WHERE task_id=?1", [tt], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(bound, 0, "a run that never started there binds nothing");
    }

    #[tokio::test]
    async fn an_unsandboxed_runner_gets_nothing_without_dev() {
        let mut f = fixture(Limits::default());
        Arc::get_mut(&mut f.s).unwrap().cfg.allow_unsandboxed_runners = false;
        runner(&f.s, "mac", &[], false).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        assert_eq!(f.s.tick().await.unwrap(), 0);
        assert_eq!(runs(&f.s, &t).await[0].status, "queued");
    }

    #[tokio::test]
    async fn queued_run_on_a_closed_task_finishes_stopped() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        set_task(&f.s, &t, "UPDATE tasks SET status='cancelled' WHERE id=?1").await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("stopped"));
        assert!(
            f.s.runners.take("mac", Duration::ZERO).await.0.is_empty(),
            "no job sent"
        );
    }

    async fn set_last_poll(s: &Scheduler, runner: &str, ms: i64) {
        let r = runner.to_owned();
        s.db.call(move |c| {
            Ok(c.execute(
                "UPDATE runners SET last_poll_ms=?2 WHERE name=?1",
                rusqlite::params![r, ms],
            )?)
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_silent_runner_requeues_without_an_attempt_and_the_task_waits() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        let (run, _) = next_job(&f.s, "mac").await.unwrap();
        set_last_poll(&f.s, "mac", now_ms() - crate::worker::runners::ONLINE_MS - 1_000).await;
        f.s.tick().await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].id, run);
        assert_eq!(rs[0].outcome.as_deref(), Some("interrupted"), "{rs:?}");
        assert_eq!(
            (rs[1].status.as_str(), rs[1].trigger.as_str(), rs[1].attempt),
            ("queued", "resume_after_host_lost", rs[0].attempt),
            "requeued without an attempt"
        );
        f.s.tick().await.unwrap();
        assert_eq!(
            runs(&f.s, &t).await[1].status,
            "queued",
            "the task waits for its runner"
        );
        set_last_poll(&f.s, "mac", now_ms()).await;
        // The lost run's end of stdin (a task run keeps it open for steered comments).
        f.s.runners.take("mac", Duration::ZERO).await;
        f.s.tick().await.unwrap();
        assert!(next_job(&f.s, "mac").await.is_some(), "back: the task goes on there");
    }

    #[tokio::test]
    async fn runs_that_keep_losing_their_runner_wait_and_a_person_hears_about_it() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        let mut waits = Vec::new();
        for n in 1..=6 {
            f.s.db
                .call(|c| Ok(c.execute("UPDATE runs SET not_before_ms=0 WHERE status='queued'", [])?))
                .await
                .unwrap();
            // The last run's signals: they would be taken before the new job is there.
            f.s.runners.take("mac", Duration::ZERO).await;
            f.s.tick().await.unwrap();
            let (run, _) = next_job(&f.s, "mac").await.unwrap();
            let exit = crate::run::supervisor::Exit {
                code: None,
                signal: Some(15),
                runner_stopped: true,
            };
            assert!(f.s.runners.exit("mac", &run, exit, "").await);
            wait_idle(&f.s).await;
            let rs = runs(&f.s, &t).await;
            let next = rs.iter().find(|r| r.status == "queued").unwrap();
            assert_eq!((next.attempt, rs.len()), (rs[0].attempt, n + 1), "never an attempt");
            waits.push((next.not_before_ms - now_ms()).max(0) / 1000);
        }
        assert_eq!(waits[..3], [0, 0, 0], "a runner may go away now and then");
        for (wait, minutes) in waits[3..].iter().zip([1, 2, 4]) {
            assert!((minutes * 60 - 10..=minutes * 60).contains(wait), "{waits:?}");
        }
        let items = f.s.db.call(|c| store::open_inbox(c)).await.unwrap();
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].kind, "run_failing");
        assert!(items[0].message.contains("6 times in a row"), "{}", items[0].message);
    }

    #[tokio::test]
    async fn a_run_missing_from_a_healthy_poll_is_crashed() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        let (run, _) = next_job(&f.s, "mac").await.unwrap();
        f.s.runners.reported("mac", std::slice::from_ref(&run));
        assert_eq!(
            runs(&f.s, &t).await[0].status,
            "running",
            "still reported: still running"
        );
        f.s.runners.reported("mac", &[]);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(runs(&f.s, &t).await[0].status, "running", "one poll may race the fetch");
        f.s.runners.reported("mac", &[]);
        wait_idle(&f.s).await;
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("crashed"));
    }

    #[tokio::test]
    async fn an_unknown_run_in_a_poll_gets_killed() {
        let f = fixture(Limits::default());
        f.s.runners.reported("mac", &["ghost".to_string()]);
        let (_, control) = f.s.runners.take("mac", Duration::ZERO).await;
        assert_eq!(control, vec![serde_json::json!({"run": "ghost", "signal": "KILL"})]);
    }

    #[tokio::test]
    async fn a_chat_runs_on_the_runner_and_gets_input() {
        use base64ct::{Base64, Encoding};
        let f = fixture(Limits::default());
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let aa = a.clone();
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &aa, "u1"))
                .await
                .unwrap();
        let refused = f.s.chat_send(&chat.id, "u1", "hello").await;
        assert!(
            matches!(&refused, Err(crate::worker::chat::ChatError::Refused(m)) if m.contains("runner mac")),
            "{refused:?}"
        );
        runner(&f.s, "mac", &[], true).await;
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
        // Not `next_job`, which drops the control messages: the input may come with the job.
        let (jobs, mut control) = f.s.runners.take("mac", Duration::from_secs(3)).await;
        let run = jobs.into_iter().next().expect("the chat runs on the runner");
        let job = f.s.runners.bundle("mac", &run).unwrap();
        assert_eq!(job["kind"], "chat");
        assert_eq!(job["workdir"], format!("/Users/admin/hyperhq/chats/{}", chat.id));
        assert_eq!(run_runner_of(&f.s, &run).await.as_deref(), Some("mac"));
        let input = |control: Vec<serde_json::Value>| {
            control
                .iter()
                .filter_map(|c| c["input"].as_str())
                .map(|i| String::from_utf8(Base64::decode_vec(i).unwrap()).unwrap())
                .collect::<String>()
        };
        if control.is_empty() {
            control = f.s.runners.take("mac", Duration::from_secs(2)).await.1;
        }
        assert!(input(control).contains("hello"));
        f.s.chat_send(&chat.id, "u1", "again").await.unwrap();
        let (_, control) = f.s.runners.take("mac", Duration::from_secs(2)).await;
        assert!(input(control).contains("again"));
        assert!(f.s.chat_close(&chat.id).await);
        let (_, control) = f.s.runners.take("mac", Duration::from_secs(2)).await;
        assert!(
            control.iter().any(|c| c["eof"] == true),
            "closing the chat closes its stdin there: {control:?}"
        );
        f.s.runners
            .exit(
                "mac",
                &run,
                crate::run::supervisor::Exit {
                    code: Some(0),
                    signal: None,
                    runner_stopped: false,
                },
                "",
            )
            .await;
        // Chats are not in `wait_idle`: wait for the chat's run to let go of the runner.
        for _ in 0..100 {
            if f.s.runners.in_use("mac") == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(f.s.runners.in_use("mac"), 0);
    }

    #[tokio::test]
    async fn a_dropped_chat_request_leaves_no_runner_taken() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        drop_chat_send_during_setup(&f.s, &chat.id).await;
        let Some((run, _)) = next_job(&f.s, "mac").await else {
            panic!(
                "no job for the runner, yet runs on it: {}, chat runs: {:?}",
                f.s.runners.in_use("mac"),
                chat_runs(&f.s).await
            );
        };
        assert!(f.s.chat_close(&chat.id).await);
        let exit = crate::run::supervisor::Exit {
            code: Some(0),
            signal: None,
            runner_stopped: false,
        };
        f.s.runners.exit("mac", &run, exit, "").await;
        wait_for_chat_end(&f.s).await;
        assert_eq!(f.s.runners.in_use("mac"), 0);
    }

    async fn started_on(f: &Fixture, runner_name: &str) -> (String, String) {
        runner(&f.s, runner_name, &[], true).await;
        let a = doc_agent(
            &f.s,
            &format!("---\nname: ios\nmodel: fake:success\nrun_on: {runner_name}\n---\np"),
        )
        .await;
        let t = task(&f.s, &a).await;
        f.s.enqueue(&a, &t, "assignment").await.unwrap();
        f.s.tick().await.unwrap();
        (a, t)
    }

    #[tokio::test]
    async fn a_job_never_fetched_requeues() {
        let f = fixture(Limits::default());
        let (_, t) = started_on(&f, "mac").await;
        let (offered, _) = f.s.runners.take("mac", Duration::from_secs(3)).await;
        assert_eq!(offered.len(), 1, "the job is offered; the runner never fetches it");
        let later = now_ms() + crate::worker::runners::ONLINE_MS + 1_000;
        set_last_poll(&f.s, "mac", later).await;
        f.s.check_runners_at(later).await.unwrap();
        wait_idle(&f.s).await;
        let rs = runs(&f.s, &t).await;
        assert_eq!(rs[0].outcome.as_deref(), Some("interrupted"), "{rs:?}");
        assert_eq!(
            (rs[1].trigger.as_str(), rs[1].attempt),
            ("resume_after_host_lost", rs[0].attempt)
        );
    }

    #[tokio::test]
    async fn a_stopped_run_ends_when_its_runner_is_lost() {
        let f = fixture(Limits::default());
        let (_, t) = started_on(&f, "mac").await;
        let (run, _) = next_job(&f.s, "mac").await.unwrap();
        assert!(f.s.stop_run(&run, StopReason::User).await);
        let (_, control) = f.s.runners.take("mac", Duration::from_secs(2)).await;
        assert!(control.iter().any(|c| c["signal"] == "INT"), "{control:?}");
        set_last_poll(&f.s, "mac", now_ms() - crate::worker::runners::ONLINE_MS - 1_000).await;
        f.s.tick().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), wait_idle(&f.s))
            .await
            .expect("the run ends");
        assert_eq!(runs(&f.s, &t).await[0].outcome.as_deref(), Some("stopped"));
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_for_a_runner() {
        let f = fixture(Limits::default());
        started_on(&f, "mac").await;
        let (run, _) = next_job(&f.s, "mac").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), f.s.shutdown(Duration::from_millis(100)))
            .await
            .expect("shutdown returns while the runner says nothing");
        let (_, control) = f.s.runners.take("mac", Duration::ZERO).await;
        assert!(
            control.contains(&serde_json::json!({"run": run, "signal": "KILL"})),
            "{control:?}"
        );
    }

    #[tokio::test]
    async fn a_chat_on_a_lost_runner_is_stopped() {
        let f = fixture(Limits::default());
        runner(&f.s, "mac", &[], true).await;
        let a = doc_agent(&f.s, "---\nname: ios\nmodel: fake:success\nrun_on: mac\n---\np").await;
        let chat =
            f.s.db
                .call(move |c| crate::worker::chat::create(c, &a, "u1"))
                .await
                .unwrap();
        f.s.chat_send(&chat.id, "u1", "hello").await.unwrap();
        next_job(&f.s, "mac").await.unwrap();
        set_last_poll(&f.s, "mac", now_ms() - crate::worker::runners::ONLINE_MS - 1_000).await;
        f.s.tick().await.unwrap();
        for _ in 0..100 {
            if f.s.runners.in_use("mac") == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(f.s.runners.in_use("mac"), 0, "the chat let go of the lost runner");
    }
}
