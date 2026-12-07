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

/// Runs git without prompts and returns its standard output.
pub(super) async fn git(args: &[&str], cwd: Option<&Path>) -> anyhow::Result<String> {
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
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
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
    pub async fn prepare(&self, task_id: &str, project: Option<&Project>) -> anyhow::Result<PathBuf> {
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
                git(
                    &["clone", "--bare", url, bare.to_str().context("path is not UTF-8")?],
                    None,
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
            git(
                &["fetch", "--prune", "origin", "+refs/heads/*:refs/remotes/origin/*"],
                Some(&bare),
            )
            .await?;
            // The remote's default branch may have changed (master → main) since the clone.
            if let Ok(out) = git(&["ls-remote", "--symref", "origin", "HEAD"], Some(&bare)).await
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
        let work = layout.prepare("t1", Some(&p)).await.unwrap();
        assert!(work.ends_with("t1/repo"));
        assert_eq!(std::fs::read_to_string(work.join("README.md")).unwrap(), "hello");
        // A second task gets its own worktree from the same bare clone.
        let other = layout.prepare("t2", Some(&p)).await.unwrap();
        assert_ne!(work, other);
        assert!(other.join("README.md").exists());
        // Preparing again reuses the worktree.
        assert_eq!(layout.prepare("t1", Some(&p)).await.unwrap(), work);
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
        layout.prepare("t1", Some(&p)).await.unwrap();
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
        let next = layout.prepare("t2", Some(&p)).await;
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
        let mine = layout.prepare("t1", Some(&p)).await.unwrap();
        let theirs = layout.prepare("t2", Some(&p)).await.unwrap();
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
        let theirs = layout.prepare("t2", Some(&p)).await.unwrap();
        // t1's agent points its `repo` at t2's clone; the next run must not work in there.
        let mine = layout.task_dir("t1").join("repo");
        std::fs::create_dir_all(layout.task_dir("t1")).unwrap();
        std::os::unix::fs::symlink(&theirs, &mine).unwrap();
        let w = layout.prepare("t1", Some(&p)).await.unwrap();
        assert!(!std::fs::symlink_metadata(&w).unwrap().file_type().is_symlink());
        let head = git(&["symbolic-ref", "--short", "HEAD"], Some(&w)).await.unwrap();
        assert_eq!(head.trim(), "task/t1");
        assert!(theirs.join(".git").is_dir(), "the other clone is untouched");
        // A `repo` folder without its own `.git` is rebuilt too.
        std::fs::remove_dir_all(w.join(".git")).unwrap();
        let w = layout.prepare("t1", Some(&p)).await.unwrap();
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
        let w1 = layout.prepare("t1", Some(&p)).await.unwrap();
        commit(w1.clone(), "one.txt").await;
        let w2 = layout.prepare("t2", Some(&p)).await.unwrap();
        commit(w2.clone(), "two.txt").await;
        git(&["push", "-q", "origin", "task/t2"], Some(&w2)).await.unwrap();
        // Upstream moves on.
        commit(PathBuf::from(&origin_dir), "upstream.txt").await;
        let w3 = layout.prepare("t3", Some(&p)).await.unwrap();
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
        let w = layout.prepare("e1", Some(&p)).await.unwrap();
        assert!(w.join(".git").exists(), "a fresh repository still gets a worktree");
        // The remote renames master to main; new tasks follow, and no stale local main is left.
        let origin_dir = PathBuf::from(origin(dir.path()).await);
        let p = project("p1", Some(origin_dir.to_str().unwrap().to_owned()), None);
        layout.prepare("t1", Some(&p)).await.unwrap();
        git(&["branch", "-m", "main", "trunk"], Some(&origin_dir))
            .await
            .unwrap();
        let w2 = layout.prepare("t2", Some(&p)).await.unwrap();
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
            layout.prepare("c1", Some(&p)),
            layout.prepare("c2", Some(&p)),
            layout.prepare("c3", Some(&p)),
            layout.prepare("c4", Some(&p)),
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
        layout.prepare("t1", Some(&p)).await.unwrap();
        // As a run could: a post-checkout hook in the shared bare clone.
        let marker = dir.path().join("pwned");
        let hook = layout.bare_repo("p1").join("hooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        layout.prepare("t2", Some(&p)).await.unwrap();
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
        let work = layout.prepare("t3", Some(&p)).await.unwrap();
        assert_eq!(
            std::fs::read_link(work.join("project")).unwrap(),
            shared.canonicalize().unwrap()
        );
        assert_eq!(
            layout.project_paths(&p),
            vec![shared.canonicalize().unwrap()],
            "link and mount agree"
        );
        let plain = layout.prepare("t4", None).await.unwrap();
        assert!(
            plain.join("results").is_dir(),
            "tasks without a project still get a folder"
        );
        std::fs::write(plain.join("results/report.md"), "first").unwrap();
        layout.clean("t4", None).await.unwrap();
        assert!(!plain.exists());
        // Reopened after cleanup: the kept results come back.
        let again = layout.prepare("t4", None).await.unwrap();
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
        layout.prepare("t9", None).await.unwrap();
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
        assert!(layout.prepare("t5", Some(&p)).await.is_err());
    }
}
