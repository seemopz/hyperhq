//! Task folders (spec §6.5): every task gets its own folder; a project with a repository gives the
//! task its own git worktree, a project with a folder gets a link to it. Deliverables go to
//! `results/` and are copied to the project's shared results folder before cleanup.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::process::Command;

use super::domain::Project;

const GIT_TIMEOUT: Duration = Duration::from_secs(600);

async fn git(args: &[&str], cwd: Option<&Path>) -> anyhow::Result<()> {
    let mut cmd = Command::new("git");
    cmd.args(args).kill_on_drop(true).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(d) = cwd {
        cmd.current_dir(d);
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
    Ok(())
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

    pub fn project_results(&self, project_id: &str) -> PathBuf {
        self.company_dir.join("projects").join(project_id).join("results")
    }

    /// Prepares the task folder and returns the directory the agent works in: the worktree for a
    /// repository project, else the task folder itself.
    pub async fn prepare(&self, task_id: &str, project: Option<&Project>) -> anyhow::Result<PathBuf> {
        let dir = self.task_dir(task_id);
        tokio::fs::create_dir_all(dir.join("results")).await?;
        let Some(p) = project else { return Ok(dir) };
        if let Some(url) = p.repo_url.as_deref().filter(|u| !u.is_empty()) {
            let work = dir.join("repo");
            if work.join(".git").exists() {
                return Ok(work);
            }
            let bare = self.bare_repo(&p.id);
            if bare.exists() {
                git(
                    &["fetch", "--prune", "origin", "+refs/heads/*:refs/heads/*"],
                    Some(&bare),
                )
                .await?;
            } else {
                tokio::fs::create_dir_all(bare.parent().expect("has parent")).await?;
                git(
                    &["clone", "--bare", url, bare.to_str().context("path is not UTF-8")?],
                    None,
                )
                .await?;
            }
            let branch = format!("task/{task_id}");
            git(
                &[
                    "worktree",
                    "add",
                    "-B",
                    &branch,
                    work.to_str().context("path is not UTF-8")?,
                ],
                Some(&bare),
            )
            .await?;
            return Ok(work);
        }
        if let Some(folder) = p.folder.as_deref().filter(|f| !f.is_empty()) {
            let link = dir.join("project");
            if tokio::fs::symlink_metadata(&link).await.is_err() {
                tokio::fs::symlink(folder, &link).await?;
            }
        }
        Ok(dir)
    }

    /// Copies the task's `results/` into the project's results folder, then removes the task
    /// folder (and its worktree). Results without a project stay under `projects/_none`.
    pub async fn clean(&self, task_id: &str, project: Option<&Project>) -> anyhow::Result<()> {
        let dir = self.task_dir(task_id);
        if !dir.exists() {
            return Ok(());
        }
        let results = dir.join("results");
        if has_entries(&results).await {
            let target = self
                .project_results(project.map_or("_none", |p| p.id.as_str()))
                .join(task_id);
            copy_dir(&results, &target)
                .await
                .context("copying results before cleanup")?;
        }
        if let Some(p) = project
            && dir.join("repo").exists()
        {
            let bare = self.bare_repo(&p.id);
            let work = dir.join("repo");
            git(
                &[
                    "worktree",
                    "remove",
                    "--force",
                    work.to_str().context("path is not UTF-8")?,
                ],
                Some(&bare),
            )
            .await?;
        }
        tokio::fs::remove_dir_all(&dir).await?;
        Ok(())
    }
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
            created_ms: 0,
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
    async fn worktree_created_for_repo_project_and_cleaned() {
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
    async fn folder_project_gets_link_and_plain_task_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        let p = project("p2", None, Some(shared.to_str().unwrap().to_owned()));
        let work = layout.prepare("t3", Some(&p)).await.unwrap();
        assert_eq!(std::fs::read_link(work.join("project")).unwrap(), shared);
        let plain = layout.prepare("t4", None).await.unwrap();
        assert!(
            plain.join("results").is_dir(),
            "tasks without a project still get a folder"
        );
        layout.clean("t4", None).await.unwrap();
        assert!(!plain.exists());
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
