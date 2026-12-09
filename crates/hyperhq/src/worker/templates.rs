//! Agent templates (spec §11): `AGENT.md` files in git repositories, always read at a pinned
//! commit. Moving a source to a new commit is an explicit step that shows the diff first.

use std::path::PathBuf;

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::workspace::{Layout, RepoAuth, allowed_repo_url, git, git_with};
use crate::db::{new_id, now_ms};

/// Largest template file or diff returned.
const MAX_TEXT: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub url: String,
    pub commit: String,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Template {
    pub source_id: String,
    pub source: String,
    pub path: String,
    /// The agent name and description from the file's front matter, if it parses.
    pub name: Option<String>,
    pub description: Option<String>,
    /// People may create personal agents from it.
    pub personal: bool,
}

pub fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn repo(layout: &Layout, id: &str) -> PathBuf {
    layout.company_dir.join("templates").join(format!("{id}.git"))
}

/// Clones the source (bare) or fetches it, then checks that `commit` exists there. `auth` opens a
/// private repository (see `workspace::repo_auth`).
pub async fn fetch(layout: &Layout, id: &str, url: &str, commit: &str, auth: Option<&RepoAuth>) -> anyhow::Result<()> {
    if !is_commit(commit) {
        bail!("pin a full commit hash (40 hex characters), not a branch or tag");
    }
    if !allowed_repo_url(url) && !cfg!(test) {
        bail!("repository URL must be https://, ssh:// or user@host:path");
    }
    // One fetch at a time: two first fetches would clone into the same folder, and git's ref
    // locks make concurrent fetches fail.
    static FETCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _fetching = FETCHING.lock().await;
    let dir = repo(layout, id);
    if dir.exists() {
        git_with(
            &["fetch", "--prune", "--tags", "origin", "+refs/heads/*:refs/heads/*"],
            Some(&dir),
            auth,
        )
        .await?;
    } else {
        // Cloned aside and moved in whole: a half-done clone must never count as this worker's copy.
        let tmp = dir.with_extension("git.partial");
        tokio::fs::create_dir_all(dir.parent().expect("has parent")).await?;
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        git_with(
            &["clone", "--bare", "--", url, tmp.to_str().context("path is not UTF-8")?],
            None,
            auth,
        )
        .await?;
        tokio::fs::rename(&tmp, &dir).await?;
    }
    git(&["cat-file", "-e", &format!("{commit}^{{commit}}")], Some(&dir))
        .await
        .with_context(|| format!("commit {commit} is not in {url}"))?;
    Ok(())
}

/// Template files at `commit`: every `AGENT.md`, at any depth.
pub async fn files(layout: &Layout, id: &str, commit: &str) -> anyhow::Result<Vec<String>> {
    let out = git(&["ls-tree", "-r", "--name-only", commit], Some(&repo(layout, id))).await?;
    Ok(out
        .lines()
        .filter(|p| *p == "AGENT.md" || p.ends_with("/AGENT.md"))
        .map(str::to_owned)
        .collect())
}

/// Whether this worker has a copy of the source (else it must be fetched once).
pub fn has_copy(layout: &Layout, id: &str) -> bool {
    repo(layout, id).is_dir()
}

/// One template file at `commit`; `path` must be one of [`files`].
pub async fn read(layout: &Layout, id: &str, commit: &str, path: &str) -> anyhow::Result<String> {
    if !files(layout, id, commit).await?.iter().any(|p| p == path) {
        bail!("no template {path:?} at this commit");
    }
    show(layout, id, commit, path).await
}

/// A file at `commit` whose path came from [`files`].
pub async fn show(layout: &Layout, id: &str, commit: &str, path: &str) -> anyhow::Result<String> {
    let text = git(&["show", &format!("{commit}:{path}")], Some(&repo(layout, id))).await?;
    if text.len() > MAX_TEXT {
        bail!("template {path:?} is larger than 256 KiB");
    }
    Ok(text)
}

/// What changes in the templates when moving from `old` to `new`.
pub async fn diff(layout: &Layout, id: &str, old: &str, new: &str) -> anyhow::Result<String> {
    let mut text = git(
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            old,
            new,
            "--",
            "AGENT.md",
            "*/AGENT.md",
        ],
        Some(&repo(layout, id)),
    )
    .await?;
    if text.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[diff truncated]\n");
    }
    Ok(text)
}

/// A fresh source id, for [`fetch`] before [`insert`].
pub fn new_source_id() -> String {
    new_id()
}

pub fn insert(c: &Connection, id: &str, name: &str, url: &str, commit: &str) -> anyhow::Result<Source> {
    let now = now_ms();
    let s = Source {
        id: id.to_owned(),
        name: name.trim().to_owned(),
        url: url.to_owned(),
        commit: commit.to_owned(),
        updated_ms: now,
    };
    anyhow::ensure!(
        !s.name.is_empty() && s.name.len() <= 80,
        "a source needs a name of up to 80 characters"
    );
    c.execute(
        "INSERT INTO template_sources(id, name, url, commit_sha, created_ms, updated_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?5)",
        params![s.id, s.name, s.url, s.commit, now],
    )
    .context("a source with this name exists")?;
    Ok(s)
}

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Source>> {
    Ok(c.query_row(
        "SELECT id, name, url, commit_sha, updated_ms FROM template_sources WHERE id=?1",
        [id],
        |r| {
            Ok(Source {
                id: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                commit: r.get(3)?,
                updated_ms: r.get(4)?,
            })
        },
    )
    .optional()?)
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Source>> {
    let ids: Vec<String> = c
        .prepare("SELECT id FROM template_sources ORDER BY name")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids.iter().filter_map(|i| get(c, i).ok().flatten()).collect())
}

pub fn pin(c: &Connection, id: &str, commit: &str) -> anyhow::Result<()> {
    c.execute(
        "UPDATE template_sources SET commit_sha=?2, updated_ms=?3 WHERE id=?1",
        params![id, commit, now_ms()],
    )?;
    Ok(())
}

pub fn approved(c: &Connection, source: &str, path: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM template_approvals WHERE source_id=?1 AND path=?2)",
        params![source, path],
        |r| r.get(0),
    )?)
}

pub fn set_approved(c: &Connection, source: &str, path: &str, on: bool) -> anyhow::Result<()> {
    if on {
        c.execute(
            "INSERT OR IGNORE INTO template_approvals(source_id, path) VALUES(?1, ?2)",
            params![source, path],
        )?;
    } else {
        c.execute(
            "DELETE FROM template_approvals WHERE source_id=?1 AND path=?2",
            params![source, path],
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A local repository with one template; returns its path and the commit.
    pub fn sample_repo(dir: &std::path::Path, body: &str) -> (PathBuf, String) {
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("reviewer")).unwrap();
        std::fs::write(src.join("reviewer/AGENT.md"), body).unwrap();
        std::fs::write(src.join("README.md"), "catalogue").unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
                .args(args)
                .current_dir(&src)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };
        if !src.join(".git").exists() {
            run(&["init", "-q"]);
        }
        run(&["add", "."]);
        run(&["commit", "-qm", "templates"]);
        let head = run(&["rev-parse", "HEAD"]).trim().to_owned();
        (src, head)
    }

    #[tokio::test]
    async fn templates_with_non_ascii_paths_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("company"),
        };
        let (src, _) = sample_repo(dir.path(), "---\nname: reviewer\nmodel: m\n---\nv1");
        std::fs::create_dir_all(src.join("prüfer")).unwrap();
        std::fs::write(src.join("prüfer/AGENT.md"), "---\nname: pruefer\nmodel: m\n---\np").unwrap();
        let (_, head) = sample_repo(dir.path(), "---\nname: reviewer\nmodel: m\n---\nv2");
        fetch(&layout, "s1", src.to_str().unwrap(), &head, None).await.unwrap();
        let found = files(&layout, "s1", &head).await.unwrap();
        assert!(found.iter().any(|p| p == "prüfer/AGENT.md"), "{found:?}");
        assert!(
            read(&layout, "s1", &head, "prüfer/AGENT.md")
                .await
                .unwrap()
                .contains("pruefer")
        );
    }

    #[test]
    fn commits_are_full_hashes() {
        assert!(is_commit(&"a".repeat(40)));
        assert!(!is_commit("main"));
        assert!(!is_commit(&"A".repeat(40)));
    }

    #[tokio::test]
    async fn templates_are_read_at_the_pinned_commit() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("company"),
        };
        let (src, first) = sample_repo(dir.path(), "---\nname: reviewer\nmodel: m\n---\nreview v1");
        let (_, second) = sample_repo(dir.path(), "---\nname: reviewer\nmodel: m\n---\nreview v2");
        // Local paths pass only in tests (as for project repositories).
        let url = src.to_str().unwrap();
        assert!(
            fetch(&layout, "s1", url, "main", None).await.is_err(),
            "branches are not pins"
        );
        // Two first fetches at once (two people opening the template list): both succeed.
        let (one, two) = tokio::join!(
            fetch(&layout, "s1", url, &first, None),
            fetch(&layout, "s1", url, &first, None)
        );
        one.unwrap();
        two.unwrap();
        assert!(!layout.company_dir.join("templates/s1.git.partial").exists());
        assert_eq!(files(&layout, "s1", &first).await.unwrap(), ["reviewer/AGENT.md"]);
        assert!(
            read(&layout, "s1", &first, "reviewer/AGENT.md")
                .await
                .unwrap()
                .contains("v1")
        );
        assert!(
            read(&layout, "s1", &first, "README.md").await.is_err(),
            "only AGENT.md files"
        );
        let d = diff(&layout, "s1", &first, &second).await.unwrap();
        assert!(d.contains("-review v1") && d.contains("+review v2"), "{d}");
    }
}
