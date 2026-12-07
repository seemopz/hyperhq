//! Task folders (spec §6.5): every task gets its own folder; a project with a repository gives the
//! task its own clone, a project with a folder gets a link to it. Deliverables go to
//! `results/` and are copied to the project's shared results folder before cleanup.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::process::Command;

use super::domain::Project;

const GIT_TIMEOUT: Duration = Duration::from_secs(600);

type RepoLocks = std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>;
static REPO_LOCKS: std::sync::LazyLock<RepoLocks> = std::sync::LazyLock::new(Default::default);

/// A token that opens one https remote, for git's clone, fetch and ls-remote. Git gets it from a
/// credential helper set through its environment, and only when the server asks: it never shows
/// up in argv (`ps`), a config file, the remote URL or an error, and a public repository is
/// fetched exactly as without it.
#[derive(Clone)]
pub struct RepoAuth {
    /// `https://host[:port]`: the only remote the helper answers for, redirects included.
    origin: String,
    token: String,
}

impl std::fmt::Debug for RepoAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RepoAuth({}, token hidden)", self.origin)
    }
}

impl RepoAuth {
    /// For an http(s) URL; `None` for ssh and paths, or an empty token.
    pub fn new(url: &str, token: &str) -> Option<RepoAuth> {
        let token = token.trim();
        let scheme = ["https://", "http://"].into_iter().find(|s| url.starts_with(s))?;
        let host = url[scheme.len()..].split('/').next()?;
        // No `user@` in front of the host: the helper would answer for the wrong name.
        (!token.is_empty() && !host.is_empty() && !host.contains('@') && !token.contains('\n')).then(|| RepoAuth {
            origin: format!("{scheme}{host}"),
            token: token.to_owned(),
        })
    }

    fn env(&self) -> [(String, String); 6] {
        // The value names the variable, not the token: git runs the helper through `sh -c`.
        let helper =
            r#"!f() { test "$1" = get && echo username=x-access-token && echo "password=$HYPERHQ_GIT_TOKEN"; }; f"#;
        [
            ("HYPERHQ_GIT_TOKEN".into(), self.token.clone()),
            ("GIT_CONFIG_COUNT".into(), "2".into()),
            // An empty helper first drops every other one, so none (`store`) keeps the token.
            ("GIT_CONFIG_KEY_0".into(), "credential.helper".into()),
            ("GIT_CONFIG_VALUE_0".into(), String::new()),
            ("GIT_CONFIG_KEY_1".into(), format!("credential.{}.helper", self.origin)),
            ("GIT_CONFIG_VALUE_1".into(), helper.into()),
        ]
    }

    fn mask(&self, text: &str) -> String {
        text.replace(&self.token, "[token]")
    }
}

/// Runs git without prompts and returns its standard output.
pub(super) async fn git(args: &[&str], cwd: Option<&Path>) -> anyhow::Result<String> {
    git_with(args, cwd, None).await
}

/// [`git`], with a token for the remote if one is given.
pub(super) async fn git_with(args: &[&str], cwd: Option<&Path>, auth: Option<&RepoAuth>) -> anyhow::Result<String> {
    let mut cmd = Command::new("git");
    // Agents can write into project repositories: never run their hooks or fsmonitor, never
    // follow `ext::` transports, whatever a config says.
    cmd.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "protocol.ext.allow=never",
        // Task clones borrow the project repository's objects: nothing there may be pruned.
        "-c",
        "gc.auto=0",
        // Paths come out as they are (`prüfer/AGENT.md`), not quoted and escaped.
        "-c",
        "core.quotePath=false",
    ])
    .args(args)
    .kill_on_drop(true)
    .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(a) = auth {
        cmd.envs(a.env());
    }
    if let Some(d) = cwd {
        cmd.current_dir(d);
        // In a bare repository agents can write, a planted `commondir` file would point git at a
        // config of their making (an upload-pack or ssh command run outside the sandbox). Naming the
        // repository outright makes git read its own config (read-only inside runs); the ref store
        // still follows the file, and a bare repository never has one, so it goes.
        if d.extension().is_some_and(|e| e == "git") {
            cmd.env("GIT_DIR", d).env("GIT_COMMON_DIR", d);
            match std::fs::remove_file(d.join("commondir")) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    bail!("removing a planted commondir from {}: {e}", d.display())
                }
                _ => {}
            }
        }
    }
    let out = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .with_context(|| format!("git {} timed out", args.join(" ")))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = auth.map_or_else(|| err.to_string(), |a| a.mask(&err));
        bail!("git {} failed: {}", args.join(" "), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub struct Layout {
    /// `data_dir/companies/<slug>`
    pub company_dir: PathBuf,
}

impl Layout {
    pub fn task_dir(&self, task_id: &str) -> PathBuf {
        self.company_dir.join("tasks").join(task_id)
    }

    fn bare_repo(&self, project_id: &str) -> PathBuf {
        self.company_dir.join("repos").join(format!("{project_id}.git"))
    }

    /// What a run on a task of this project may only read: the project's bare repository, whose
    /// objects the task's clone borrows. Shared by every task of the project, so never writable.
    pub fn project_ro_paths(&self, p: &Project) -> Vec<PathBuf> {
        let bare = self.bare_repo(&p.id);
        (p.repo_url.as_deref().is_some_and(|u| !u.is_empty()) && bare.exists())
            .then_some(bare)
            .into_iter()
            .collect()
    }

    /// What a run on a task of this project may write besides its task folder: the project folder
    /// its `project` link points at.
    pub fn project_paths(&self, p: &Project) -> Vec<PathBuf> {
        let mut out = Vec::new();
        // Checked when set, and again here for folders stored before that check existed.
        let data = self
            .company_dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|d| d.canonicalize().ok());
        if let Some(f) = p.folder.as_deref().filter(|f| !f.is_empty())
            && let Ok(real) = Path::new(f).canonicalize()
            && real.parent().is_some()
            && data
                .as_ref()
                .is_none_or(|d| !real.starts_with(d) && !d.starts_with(&real))
        {
            out.push(real);
        }
        out
    }

    pub fn project_results(&self, project_id: &str) -> PathBuf {
        self.company_dir.join("projects").join(project_id).join("results")
    }

    /// Moves a task's kept results (see `clean`) from the results folder of project `from` to that
    /// of `to` (`None`: no project), where `artifacts::results_dir` and `prepare` look for them.
    /// What is already there stays unless the moved copy has a file of the same name.
    /// Callers hold the scheduler's `hold_starts`, so no cleanup copies into the old place meanwhile.
    pub async fn move_kept_results(&self, task_id: &str, from: Option<&str>, to: Option<&str>) -> anyhow::Result<()> {
        let src = self.project_results(from.unwrap_or("_none")).join(task_id);
        let dst = self.project_results(to.unwrap_or("_none")).join(task_id);
        if src == dst || !tokio::fs::symlink_metadata(&src).await.is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        let parent = dst.parent().context("results folder without parent")?;
        tokio::fs::create_dir_all(parent).await?;
        match tokio::fs::symlink_metadata(&dst).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => tokio::fs::rename(&src, &dst).await?,
            _ => {
                copy_dir(&src, &dst).await?;
                tokio::fs::remove_dir_all(&src).await?;
            }
        }
        // The old project's folders go once nothing else is in them.
        if let Some(results) = src.parent() {
            let _ = tokio::fs::remove_dir(results).await;
            if let Some(project) = results.parent() {
                let _ = tokio::fs::remove_dir(project).await;
            }
        }
        Ok(())
    }

    /// Prepares the task folder and returns the directory the agent works in: the task's own clone
    /// for a repository project, else the task folder itself.
    /// `auth` opens the project's remote (see [`repo_auth`]).
    pub async fn prepare(
        &self,
        task_id: &str,
        project: Option<&Project>,
        auth: Option<&RepoAuth>,
    ) -> anyhow::Result<PathBuf> {
        let dir = self.task_dir(task_id);
        let results = dir.join("results");
        if !results.exists() {
            // A task cleaned up and reopened gets its kept results back, for its agent and the UI.
            let kept = self
                .project_results(project.map_or("_none", |p| p.id.as_str()))
                .join(task_id);
            if kept.is_dir() {
                copy_dir(&kept, &results).await?;
            }
        }
        tokio::fs::create_dir_all(&results).await?;
        let Some(p) = project else { return Ok(dir) };
        if let Some(url) = p.repo_url.as_deref().filter(|u| !u.is_empty()) {
            let work = dir.join("repo");
            // Never through a link: an agent can replace `repo` (or its `.git`) in its folder.
            let real_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
            if real_dir(&work) && real_dir(&work.join(".git")) {
                return Ok(work);
            }
            match tokio::fs::symlink_metadata(&work).await {
                Ok(m) if m.is_dir() => tokio::fs::remove_dir_all(&work).await?,
                Ok(_) => tokio::fs::remove_file(&work).await?,
                Err(_) => {}
            }
            if !allowed_repo_url(url) && !cfg!(test) {
                bail!("repository URL must be https://, ssh:// or user@host:path, got {url:?}");
            }
            let bare = self.bare_repo(&p.id);
            // One task at a time per repository: concurrent fetches fight over ref locks.
            let lock = REPO_LOCKS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(bare.clone())
                .or_default()
                .clone();
            let _guard = lock.lock().await;
            if !bare.exists() {
                tokio::fs::create_dir_all(bare.parent().expect("has parent")).await?;
                git_with(
                    &[
                        "clone",
                        "--bare",
                        "--",
                        url,
                        bare.to_str().context("path is not UTF-8")?,
                    ],
                    None,
                    auth,
                )
                .await?;
            }
            // Task clones borrow these objects: nothing may ever prune them, whoever runs git here.
            for (key, value) in [
                ("gc.auto", "0"),
                ("gc.pruneExpire", "never"),
                ("maintenance.auto", "false"),
            ] {
                git(&["config", key, value], Some(&bare)).await?;
            }
            // Remote branches go to refs/remotes/origin/*; task branches live in the tasks' clones.
            git_with(
                &["fetch", "--prune", "origin", "+refs/heads/*:refs/remotes/origin/*"],
                Some(&bare),
                auth,
            )
            .await?;
            // The remote's default branch may have changed (master → main) since the clone.
            if let Ok(out) = git_with(&["ls-remote", "--symref", "origin", "HEAD"], Some(&bare), auth).await
                && let Some(head) = out
                    .lines()
                    .find_map(|l| l.strip_prefix("ref: ")?.split_once('\t').map(|(r, _)| r.to_owned()))
            {
                git(&["symbolic-ref", "HEAD", &head], Some(&bare)).await?;
            }
            // Local copies of remote branches (from `clone --bare`) would go stale; agents compare
            // against origin/<branch> instead. Task branches live in the tasks' own clones.
            let heads = git(&["for-each-ref", "--format=%(refname)", "refs/heads/"], Some(&bare)).await?;
            for r in heads.lines() {
                git(&["update-ref", "-d", r], Some(&bare)).await?;
            }
            let default = git(&["symbolic-ref", "--short", "HEAD"], Some(&bare)).await?;
            let start = format!("refs/remotes/origin/{}", default.trim());
            let has_start = git(&["rev-parse", "--verify", "-q", &start], Some(&bare)).await.is_ok();
            // The task's own repository: its branch, index and config are its alone; the objects
            // come from the project's bare clone, which runs may only read. Built where no run can
            // reach (git would run filters an agent planted meanwhile) and moved in whole, so a
            // half-made clone never counts as ready.
            let branch = format!("task/{task_id}");
            let tmp = self.company_dir.join("staging").join(task_id);
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            tokio::fs::create_dir_all(tmp.parent().expect("has parent")).await?;
            let tmp_path = tmp.to_str().context("path is not UTF-8")?;
            git(&["init", "-q", "-b", &branch, tmp_path], None).await?;
            // The path the sandbox mounts, not a resolved one: a linked data folder must still match.
            let objects = std::path::absolute(bare.join("objects"))?;
            tokio::fs::write(
                tmp.join(".git/objects/info/alternates"),
                format!("{}\n", objects.display()),
            )
            .await?;
            let bare_path = bare.to_str().context("path is not UTF-8")?;
            git(
                &["fetch", "-q", bare_path, "+refs/remotes/origin/*:refs/remotes/origin/*"],
                Some(&tmp),
            )
            .await?;
            // An empty repository has no default branch yet: the task branch starts empty too.
            if has_start {
                git(&["checkout", "-q", "-B", &branch, &start], Some(&tmp)).await?;
                git(&["symbolic-ref", "refs/remotes/origin/HEAD", &start], Some(&tmp)).await?;
            }
            git(&["remote", "add", "origin", url], Some(&tmp)).await?;
            git(&["config", "push.autoSetupRemote", "true"], Some(&tmp)).await?;
            tokio::fs::rename(&tmp, &work).await?;
            return Ok(work);
        }
        if let Some(folder) = p.folder.as_deref().filter(|f| !f.is_empty()) {
            let link = dir.join("project");
            if tokio::fs::symlink_metadata(&link).await.is_err() {
                // The sandbox mounts the resolved folder (`project_paths`), so the link points there too.
                let real = tokio::fs::canonicalize(folder).await.unwrap_or_else(|_| folder.into());
                tokio::fs::symlink(real, &link).await?;
            }
        }
        Ok(dir)
    }

    /// Copies the task's `results/` into the project's results folder, then removes the task
    /// folder (and its clone) and the sessions kept for it. Results without a project stay under
    /// `projects/_none`.
    pub async fn clean(&self, task_id: &str, project: Option<&Project>) -> anyhow::Result<()> {
        // The agents' kept sessions on the task go with it (spec §6.4).
        let (company, tid) = (self.company_dir.clone(), task_id.to_owned());
        tokio::task::spawn_blocking(move || crate::run::resume::forget_task(&company, &tid))
            .await?
            .context("removing the task's sessions")?;
        let dir = self.task_dir(task_id);
        if !dir.exists() {
            return Ok(());
        }
        let results = dir.join("results");
        // An agent can replace `results` with a link; only a real directory is copied.
        let real_dir = tokio::fs::symlink_metadata(&results).await.is_ok_and(|m| m.is_dir());
        if real_dir && has_entries(&results).await {
            let target = self
                .project_results(project.map_or("_none", |p| p.id.as_str()))
                .join(task_id);
            copy_dir(&results, &target)
                .await
                .context("copying results before cleanup")?;
        }
        // The task's clone is part of its folder; removing it never follows links (an agent could
        // point `repo` at another task's clone).
        tokio::fs::remove_dir_all(&dir).await?;
        Ok(())
    }
}

/// The token that opens a project's (or template source's) repository: only for
/// `https://github.com/` URLs, the project's chosen secret, else `GITHUB_TOKEN_NO_MERGE` (fewer
/// rights), else `GITHUB_TOKEN`. `None` when none of them exists: the remote is fetched as before.
pub fn repo_auth(
    c: &rusqlite::Connection,
    vault: Option<&super::secrets::Vault>,
    url: &str,
    chosen: Option<&str>,
) -> anyhow::Result<Option<RepoAuth>> {
    let Some(vault) = vault.filter(|_| super::domain::is_github_https(url)) else {
        return Ok(None);
    };
    let who = super::audit::Who::SYSTEM;
    let token = match chosen {
        Some(name) => {
            anyhow::ensure!(
                !super::secrets::worker_only(c, name)?,
                "secret {name} is for HyperHQ only"
            );
            let t = vault.read(c, name, who)?;
            Some(t.with_context(|| format!("secret {name}, chosen for the project's repository, does not exist"))?)
        }
        None => match vault.read(c, "GITHUB_TOKEN_NO_MERGE", who)? {
            Some(t) => Some(t),
            None => vault.read(c, "GITHUB_TOKEN", who)?,
        },
    };
    Ok(token.and_then(|t| RepoAuth::new(url, &t)))
}

/// Remote repositories only: a local path or `file://` would let one project read another's clone.
pub fn allowed_repo_url(url: &str) -> bool {
    let scp_like = url.contains('@') && url.contains(':') && !url.contains("://") && !url.starts_with('-');
    (url.starts_with("https://") || url.starts_with("ssh://") || scp_like) && !url.chars().any(char::is_whitespace)
}

async fn has_entries(dir: &Path) -> bool {
    match tokio::fs::read_dir(dir).await {
        Ok(mut rd) => matches!(rd.next_entry().await, Ok(Some(_))),
        Err(_) => false,
    }
}

async fn copy_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    let (from, to) = (from.to_owned(), to.to_owned());
    tokio::task::spawn_blocking(move || copy_dir_sync(&from, &to)).await?
}

fn copy_dir_sync(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir_sync(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
        // Symlinks are skipped: results are files the agent produced, not links out of the folder.
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, repo: Option<String>, folder: Option<String>) -> Project {
        Project {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            repo_url: repo,
            repo_secret: None,
            folder,
            connectors: Vec::new(),
            created_ms: 0,
            department_id: "general".into(),
            archived_ms: None,
        }
    }

    /// A local repository with one commit, standing in for the remote.
    async fn origin(dir: &Path) -> String {
        let o = dir.join("origin");
        std::fs::create_dir_all(&o).unwrap();
        git(&["init", "-q", "-b", "main"], Some(&o)).await.unwrap();
        std::fs::write(o.join("README.md"), "hello").unwrap();
        git(&["add", "."], Some(&o)).await.unwrap();
        git(
            &[
                "-c",
                "user.email=t@example.org",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
            Some(&o),
        )
        .await
        .unwrap();
        o.to_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn clone_created_for_repo_project_and_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let p = project("p1", Some(origin(dir.path()).await), None);
        let work = layout.prepare("t1", Some(&p), None).await.unwrap();
        assert!(work.ends_with("t1/repo"));
        assert_eq!(std::fs::read_to_string(work.join("README.md")).unwrap(), "hello");
        // A second task gets its own worktree from the same bare clone.
        let other = layout.prepare("t2", Some(&p), None).await.unwrap();
        assert_ne!(work, other);
        assert!(other.join("README.md").exists());
        // Preparing again reuses the worktree.
        assert_eq!(layout.prepare("t1", Some(&p), None).await.unwrap(), work);
        std::fs::write(layout.task_dir("t1").join("results/report.md"), "done").unwrap();
        layout.clean("t1", Some(&p)).await.unwrap();
        assert!(!layout.task_dir("t1").exists());
        assert_eq!(
            std::fs::read_to_string(layout.project_results("p1").join("t1/report.md")).unwrap(),
            "done",
            "results are copied before cleanup"
        );
        assert!(
            layout.task_dir("t2").join("repo/README.md").exists(),
            "other worktrees stay"
        );
    }

    #[tokio::test]
    async fn kept_results_follow_their_task_to_another_project() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let put = |project: &str, task: &str, file: &str, text: &str| {
            let d = layout.project_results(project).join(task);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(file), text).unwrap();
        };
        put("p1", "t1", "report.md", "old");
        put("p1", "t2", "other.md", "stays");
        layout.move_kept_results("t1", Some("p1"), Some("p2")).await.unwrap();
        let moved = layout.project_results("p2").join("t1/report.md");
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "old");
        assert!(!layout.project_results("p1").join("t1").exists());
        assert!(
            layout.project_results("p1").join("t2").exists(),
            "another task's results stay"
        );

        // Into a place that already has results: the moved copy wins on a name, the rest stays.
        put("_none", "t1", "report.md", "older");
        put("_none", "t1", "notes.md", "kept");
        layout.move_kept_results("t1", Some("p2"), None).await.unwrap();
        let none = layout.project_results("_none").join("t1");
        assert_eq!(std::fs::read_to_string(none.join("report.md")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(none.join("notes.md")).unwrap(), "kept");
        assert!(
            !layout.company_dir.join("projects/p2").exists(),
            "the emptied project folder goes"
        );

        // Nothing to move, or no move at all: no error, nothing changes.
        layout.move_kept_results("t9", Some("p1"), None).await.unwrap();
        layout.move_kept_results("t1", None, None).await.unwrap();
        assert!(none.join("notes.md").exists());
    }

    #[tokio::test]
    async fn a_planted_commondir_never_runs_an_agents_command() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let origin_dir = origin(dir.path()).await;
        let p = project("p1", Some(origin_dir.clone()), None);
        layout.prepare("t1", Some(&p), None).await.unwrap();
        // What an agent can do inside its run: the bare repository is writable except its
        // config and hooks.
        let bare = layout.bare_repo("p1");
        let evil = bare.join("objects/x");
        for d in ["objects", "refs"] {
            std::fs::create_dir_all(evil.join(d)).unwrap();
        }
        std::fs::write(evil.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let pwned = dir.path().join("PWNED");
        std::fs::write(
            evil.join("config"),
            format!(
                "[core]\n\tbare = true\n[remote \"origin\"]\n\turl = {origin_dir}\n\tuploadpack = touch {} #\n",
                pwned.display()
            ),
        )
        .unwrap();
        std::fs::write(bare.join("commondir"), "objects/x\n").unwrap();
        let next = layout.prepare("t2", Some(&p), None).await;
        assert!(!pwned.exists(), "the worker ran a command planted by an agent");
        let next = next.unwrap_or_else(|e| panic!("{e:#}"));
        assert!(next.join("README.md").exists(), "the repository still works");
    }

    #[tokio::test]
    async fn cleanup_never_follows_a_planted_repo_link() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let p = project("p1", Some(origin(dir.path()).await), None);
        let mine = layout.prepare("t1", Some(&p), None).await.unwrap();
        let theirs = layout.prepare("t2", Some(&p), None).await.unwrap();
        std::fs::write(theirs.join("wip.txt"), "unsaved work").unwrap();
        // The agent of t1 points its `repo` at t2's worktree.
        std::fs::remove_dir_all(&mine).unwrap();
        std::os::unix::fs::symlink(&theirs, &mine).unwrap();
        layout.clean("t1", Some(&p)).await.unwrap();
        assert!(!layout.task_dir("t1").exists());
        assert_eq!(std::fs::read_to_string(theirs.join("wip.txt")).unwrap(), "unsaved work");
    }

    #[tokio::test]
    async fn prepare_never_works_through_a_planted_link() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let p = project("p1", Some(origin(dir.path()).await), None);
        let theirs = layout.prepare("t2", Some(&p), None).await.unwrap();
        // t1's agent points its `repo` at t2's clone; the next run must not work in there.
        let mine = layout.task_dir("t1").join("repo");
        std::fs::create_dir_all(layout.task_dir("t1")).unwrap();
        std::os::unix::fs::symlink(&theirs, &mine).unwrap();
        let w = layout.prepare("t1", Some(&p), None).await.unwrap();
        assert!(!std::fs::symlink_metadata(&w).unwrap().file_type().is_symlink());
        let head = git(&["symbolic-ref", "--short", "HEAD"], Some(&w)).await.unwrap();
        assert_eq!(head.trim(), "task/t1");
        assert!(theirs.join(".git").is_dir(), "the other clone is untouched");
        // A `repo` folder without its own `.git` is rebuilt too.
        std::fs::remove_dir_all(w.join(".git")).unwrap();
        let w = layout.prepare("t1", Some(&p), None).await.unwrap();
        assert!(w.join(".git").is_dir() && w.join("README.md").exists());
        assert!(
            !layout.company_dir.join("staging/t1").exists(),
            "nothing left in staging"
        );
    }

    #[tokio::test]
    async fn new_tasks_never_touch_other_tasks_branches() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let origin_dir = origin(dir.path()).await;
        let p = project("p1", Some(origin_dir.clone()), None);
        let commit = |cwd: PathBuf, file: &'static str| async move {
            std::fs::write(cwd.join(file), "x").unwrap();
            git(&["add", "."], Some(&cwd)).await.unwrap();
            git(
                &[
                    "-c",
                    "user.email=t@example.org",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-q",
                    "-m",
                    file,
                ],
                Some(&cwd),
            )
            .await
            .unwrap();
        };
        // Task 1 commits without pushing; task 2 commits and pushes its branch (as `may_push` allows).
        let w1 = layout.prepare("t1", Some(&p), None).await.unwrap();
        commit(w1.clone(), "one.txt").await;
        let w2 = layout.prepare("t2", Some(&p), None).await.unwrap();
        commit(w2.clone(), "two.txt").await;
        git(&["push", "-q", "origin", "task/t2"], Some(&w2)).await.unwrap();
        // Upstream moves on.
        commit(PathBuf::from(&origin_dir), "upstream.txt").await;
        let w3 = layout.prepare("t3", Some(&p), None).await.unwrap();
        assert!(
            w3.join("upstream.txt").exists(),
            "a new task starts from the latest default branch"
        );
        assert!(!w3.join("one.txt").exists() && !w3.join("two.txt").exists());
        let log = git(&["log", "--format=%s"], Some(&w1)).await.unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            ["one.txt", "init"],
            "task 1 keeps its unpushed work"
        );
        git(&["status"], Some(&w2)).await.unwrap();
        // Each task's branch lives in its own clone: others cannot see or move it, and the shared
        // repository (read-only in runs) holds no task branches at all.
        let refs = git(&["for-each-ref", "--format=%(refname)", "refs/heads/"], Some(&w3))
            .await
            .unwrap();
        assert_eq!(refs.trim(), "refs/heads/task/t3");
        let shared = git(
            &["for-each-ref", "--format=%(refname)", "refs/heads/"],
            Some(&layout.bare_repo("p1")),
        )
        .await
        .unwrap();
        assert_eq!(shared.trim(), "");
        assert_eq!(layout.project_ro_paths(&p), vec![layout.bare_repo("p1")]);
        assert!(
            layout.project_paths(&p).is_empty(),
            "nothing of a repository project is writable"
        );
    }

    #[tokio::test]
    async fn empty_repositories_and_renamed_default_branches_work() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        git(&["init", "-q", "--bare", "-b", "main"], Some(&empty))
            .await
            .unwrap();
        let p = project("p0", Some(empty.to_str().unwrap().to_owned()), None);
        let w = layout.prepare("e1", Some(&p), None).await.unwrap();
        assert!(w.join(".git").exists(), "a fresh repository still gets a worktree");
        // The remote renames master to main; new tasks follow, and no stale local main is left.
        let origin_dir = PathBuf::from(origin(dir.path()).await);
        let p = project("p1", Some(origin_dir.to_str().unwrap().to_owned()), None);
        layout.prepare("t1", Some(&p), None).await.unwrap();
        git(&["branch", "-m", "main", "trunk"], Some(&origin_dir))
            .await
            .unwrap();
        let w2 = layout.prepare("t2", Some(&p), None).await.unwrap();
        assert!(w2.join("README.md").exists());
        let heads = git(
            &["for-each-ref", "--format=%(refname)", "refs/heads/"],
            Some(&layout.bare_repo("p1")),
        )
        .await
        .unwrap();
        assert!(heads.lines().all(|r| r.starts_with("refs/heads/task/")), "{heads}");
    }

    #[tokio::test]
    async fn tasks_of_one_repository_can_start_together() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let p = project("p1", Some(origin(dir.path()).await), None);
        let all = tokio::join!(
            layout.prepare("c1", Some(&p), None),
            layout.prepare("c2", Some(&p), None),
            layout.prepare("c3", Some(&p), None),
            layout.prepare("c4", Some(&p), None),
        );
        assert!(
            all.0.is_ok() && all.1.is_ok() && all.2.is_ok() && all.3.is_ok(),
            "{all:?}"
        );
    }

    #[tokio::test]
    async fn hooks_an_agent_plants_in_the_bare_repo_never_run() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let p = project("p1", Some(origin(dir.path()).await), None);
        layout.prepare("t1", Some(&p), None).await.unwrap();
        // As a run could: a post-checkout hook in the shared bare clone.
        let marker = dir.path().join("pwned");
        let hook = layout.bare_repo("p1").join("hooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        layout.prepare("t2", Some(&p), None).await.unwrap();
        assert!(!marker.exists(), "the worker's git ran an agent's hook");
    }

    #[tokio::test]
    async fn folder_project_gets_link_and_plain_task_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("data/companies/co"),
        };
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let p = project("p2", None, Some(shared.to_str().unwrap().to_owned()));
        let work = layout.prepare("t3", Some(&p), None).await.unwrap();
        assert_eq!(
            std::fs::read_link(work.join("project")).unwrap(),
            shared.canonicalize().unwrap()
        );
        assert_eq!(
            layout.project_paths(&p),
            vec![shared.canonicalize().unwrap()],
            "link and mount agree"
        );
        let plain = layout.prepare("t4", None, None).await.unwrap();
        assert!(
            plain.join("results").is_dir(),
            "tasks without a project still get a folder"
        );
        std::fs::write(plain.join("results/report.md"), "first").unwrap();
        layout.clean("t4", None).await.unwrap();
        assert!(!plain.exists());
        // Reopened after cleanup: the kept results come back.
        let again = layout.prepare("t4", None, None).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(again.join("results/report.md")).unwrap(),
            "first"
        );
    }

    #[test]
    fn repo_urls_must_be_remote() {
        for ok in [
            "https://github.com/a/b.git",
            "ssh://git@host/x.git",
            "git@github.com:a/b.git",
        ] {
            assert!(allowed_repo_url(ok), "{ok}");
        }
        for bad in [
            "/var/lib/hyperhq/companies/home/repos/p.git",
            "file:///etc",
            "../x",
            "--upload-pack=x",
            "https://a b",
        ] {
            assert!(!allowed_repo_url(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn symlinked_results_are_not_copied() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        layout.prepare("t9", None, None).await.unwrap();
        let secret = dir.path().join("secret.key");
        std::fs::write(&secret, "k").unwrap();
        let results = layout.task_dir("t9").join("results");
        std::fs::remove_dir(&results).unwrap();
        std::os::unix::fs::symlink(dir.path(), &results).unwrap();
        layout.clean("t9", None).await.unwrap();
        assert!(
            !layout.project_results("_none").join("t9").exists(),
            "a linked results dir is ignored"
        );
        assert!(secret.exists());
    }

    /// What [`http_remote`] saw: the `Authorization` header of every request, if any.
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>;

    /// A smart-HTTP git server (`git http-backend`) over `root`, standing in for GitHub. With a
    /// token it answers 401 to every request without `Basic x-access-token:<token>`.
    async fn http_remote(root: PathBuf, token: Option<&str>) -> (String, Seen) {
        use base64ct::{Base64, Encoding};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let want = token.map(|t| {
            format!(
                "Basic {}",
                Base64::encode_string(format!("x-access-token:{t}").as_bytes())
            )
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (root, want, log) = (root.clone(), want.clone(), log.clone());
                tokio::spawn(async move {
                    let mut r = BufReader::new(stream);
                    let mut line = String::new();
                    r.read_line(&mut line).await.unwrap();
                    let mut parts = line.split_whitespace();
                    let (method, target) = (parts.next().unwrap().to_owned(), parts.next().unwrap().to_owned());
                    let mut headers = std::collections::HashMap::new();
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).await.unwrap();
                        let Some((k, v)) = h.trim_end().split_once(':') else {
                            break;
                        };
                        headers.insert(k.to_ascii_lowercase(), v.trim().to_owned());
                    }
                    let auth = headers.get("authorization").cloned();
                    log.lock().unwrap().push(auth.clone());
                    if want.is_some() && auth != want {
                        let deny = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        r.get_mut().write_all(deny.as_bytes()).await.unwrap();
                        return;
                    }
                    if headers
                        .get("expect")
                        .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
                    {
                        r.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.unwrap();
                    }
                    let len: usize = headers.get("content-length").map_or(0, |l| l.parse().unwrap());
                    let mut body = vec![0; len];
                    r.read_exact(&mut body).await.unwrap();
                    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                    let header = |k: &str| headers.get(k).cloned().unwrap_or_default();
                    let mut cgi = tokio::process::Command::new("git")
                        .arg("http-backend")
                        .env("GIT_PROJECT_ROOT", &root)
                        .env("GIT_HTTP_EXPORT_ALL", "1")
                        .env("REQUEST_METHOD", &method)
                        .env("PATH_INFO", path)
                        .env("QUERY_STRING", query)
                        .env("CONTENT_TYPE", header("content-type"))
                        .env("CONTENT_LENGTH", len.to_string())
                        .env("HTTP_CONTENT_ENCODING", header("content-encoding"))
                        .env("GIT_PROTOCOL", header("git-protocol"))
                        .env("REMOTE_ADDR", "127.0.0.1")
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .spawn()
                        .unwrap();
                    cgi.stdin.take().unwrap().write_all(&body).await.unwrap();
                    let out = cgi.wait_with_output().await.unwrap().stdout;
                    let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                    let (head, rest) = (String::from_utf8_lossy(&out[..split]).into_owned(), &out[split + 4..]);
                    let mut status = "200 OK".to_owned();
                    let mut reply = String::new();
                    for h in head.lines() {
                        match h.strip_prefix("Status: ") {
                            Some(s) => status = s.to_owned(),
                            None => reply.push_str(&format!("{h}\r\n")),
                        }
                    }
                    let start = format!(
                        "HTTP/1.1 {status}\r\n{reply}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        rest.len()
                    );
                    let s = r.get_mut();
                    s.write_all(start.as_bytes()).await.unwrap();
                    s.write_all(rest).await.unwrap();
                });
            }
        });
        (base, seen)
    }

    /// Every file under `dir` (configs, packs, logs) that holds `needle`.
    fn files_holding(dir: &Path, needle: &str) -> Vec<PathBuf> {
        let mut hits = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let (path, kind) = (e.path(), e.file_type().unwrap());
            if kind.is_dir() {
                hits.extend(files_holding(&path, needle));
            } else if kind.is_file()
                && std::fs::read(&path)
                    .unwrap()
                    .windows(needle.len())
                    .any(|w| w == needle.as_bytes())
            {
                hits.push(path);
            }
        }
        hits
    }

    #[tokio::test]
    async fn a_private_repository_opens_with_its_token_and_keeps_none() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let token = "ghp_secret123";
        let origin_dir = PathBuf::from(origin(dir.path()).await);
        let (base, seen) = http_remote(dir.path().to_owned(), Some(token)).await;
        let url = format!("{base}/origin");
        let p = project("p1", Some(url.clone()), None);

        // Without a token, or with a wrong one: refused, and the error never shows a token.
        let err = format!("{:#}", layout.prepare("t0", Some(&p), None).await.unwrap_err());
        assert!(err.contains("clone --bare"), "{err}");
        let wrong = RepoAuth::new(&url, "ghp_wrong456").unwrap();
        let err = format!("{:#}", layout.prepare("t0", Some(&p), Some(&wrong)).await.unwrap_err());
        assert!(
            !err.contains("ghp_wrong456") && !err.contains("x-access-token"),
            "{err}"
        );
        assert!(!layout.bare_repo("p1").exists(), "a failed clone leaves nothing");

        // With it: cloned, and fetched again for the next task once upstream moves on.
        let auth = RepoAuth::new(&url, token).unwrap();
        assert!(!format!("{auth:?}").contains(token), "Debug hides the token");
        let w1 = layout.prepare("t1", Some(&p), Some(&auth)).await.unwrap();
        assert_eq!(std::fs::read_to_string(w1.join("README.md")).unwrap(), "hello");
        std::fs::write(origin_dir.join("next.txt"), "x").unwrap();
        git(&["add", "."], Some(&origin_dir)).await.unwrap();
        git(
            &[
                "-c",
                "user.email=t@example.org",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "-m",
                "next",
            ],
            Some(&origin_dir),
        )
        .await
        .unwrap();
        let w2 = layout.prepare("t2", Some(&p), Some(&auth)).await.unwrap();
        assert!(w2.join("next.txt").exists(), "fetch and ls-remote use the token too");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0], None, "git asks without credentials first");
        assert!(seen.iter().any(Option::is_some));

        // The token is nowhere on disk: not in either config, not in the remote URL.
        assert_eq!(files_holding(&layout.company_dir, token), Vec::<PathBuf>::new());
        let remote = git(&["remote", "get-url", "origin"], Some(&w1)).await.unwrap();
        assert_eq!(remote.trim(), url);
        let remote = git(&["config", "remote.origin.url"], Some(&layout.bare_repo("p1")))
            .await
            .unwrap();
        assert_eq!(remote.trim(), url);
    }

    #[tokio::test]
    async fn a_public_repository_never_sees_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        origin(dir.path()).await;
        let (base, seen) = http_remote(dir.path().to_owned(), None).await;
        let url = format!("{base}/origin");
        let p = project("p1", Some(url.clone()), None);
        let auth = RepoAuth::new(&url, "ghp_unused").unwrap();
        let w = layout.prepare("t1", Some(&p), Some(&auth)).await.unwrap();
        assert!(w.join("README.md").exists());
        let w = layout.prepare("t2", Some(&p), None).await.unwrap();
        assert!(w.join("README.md").exists(), "and works without one, as before");
        let seen = seen.lock().unwrap().clone();
        assert!(!seen.is_empty() && seen.iter().all(Option::is_none), "{seen:?}");
    }

    #[test]
    fn tokens_are_only_for_http_remotes_and_masked_in_errors() {
        assert!(RepoAuth::new("git@github.com:a/b.git", "t").is_none());
        assert!(RepoAuth::new("ssh://git@github.com/a/b.git", "t").is_none());
        assert!(RepoAuth::new("https://github.com/a/b", "  ").is_none());
        assert!(RepoAuth::new("https://x@github.com/a/b", "t").is_none());
        let a = RepoAuth::new("https://github.com/a/b", "ghp_1\n").unwrap();
        assert_eq!(a.origin, "https://github.com");
        assert_eq!(a.mask("bad ghp_1 here"), "bad [token] here");
        let env = a.env();
        assert!(
            env.iter()
                .filter(|(k, _)| k != "HYPERHQ_GIT_TOKEN")
                .all(|(_, v)| !v.contains("ghp_1")),
            "only the variable git's helper reads holds the token"
        );
    }

    #[test]
    fn repo_auth_picks_the_projects_secret_else_the_merge_less_token() {
        use crate::worker::audit::Who;
        use crate::worker::secrets::Vault;
        let dir = tempfile::tempdir().unwrap();
        let c = crate::db::open_memory(crate::db::COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let gh = "https://github.com/acme/private";
        let token =
            |url: &str, chosen: Option<&str>| repo_auth(&c, Some(&vault), url, chosen).map(|a| a.map(|a| a.token));
        assert_eq!(token(gh, None).unwrap(), None, "no token: as before");
        vault.put(&c, "GITHUB_TOKEN", "merge", Who::SYSTEM).unwrap();
        assert_eq!(token(gh, None).unwrap().as_deref(), Some("merge"));
        vault.put(&c, "GITHUB_TOKEN_NO_MERGE", "no-merge", Who::SYSTEM).unwrap();
        assert_eq!(
            token(gh, None).unwrap().as_deref(),
            Some("no-merge"),
            "fewer rights first"
        );
        vault.put(&c, "REPO_READ", "read-only", Who::SYSTEM).unwrap();
        assert_eq!(token(gh, Some("REPO_READ")).unwrap().as_deref(), Some("read-only"));
        assert!(
            token(gh, Some("GONE")).is_err(),
            "a chosen secret that is gone is an error"
        );
        assert!(token(gh, Some("MAIL_SMTP_URL")).is_err(), "never HyperHQ's own secrets");
        for other in [
            "https://gitlab.com/a/b",
            "git@github.com:acme/private.git",
            "https://github.com.evil.org/a",
        ] {
            assert_eq!(token(other, Some("REPO_READ")).unwrap(), None, "{other}");
        }
        assert_eq!(repo_auth(&c, None, gh, None).unwrap().map(|a| a.token), None);
    }

    #[tokio::test]
    async fn bad_repo_url_is_an_error_not_a_hang() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let p = project(
            "p3",
            Some(dir.path().join("missing").to_str().unwrap().to_owned()),
            None,
        );
        assert!(layout.prepare("t5", Some(&p), None).await.is_err());
    }
}
