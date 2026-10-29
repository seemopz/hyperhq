//! A task's result files (spec §12 "Artifacts"): listed, previewed and downloaded from the task's
//! `results/` folder, or from the project's results folder once the task folder is cleaned up.
//! Agents write these folders, so nothing here ever follows a link: every path component is
//! opened relative to its parent with `O_NOFOLLOW`.

use std::fs::File;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

use nix::fcntl::{OFlag, openat};
use nix::sys::stat::Mode;
use serde::Serialize;

use super::store::Task;
use super::workspace::Layout;

/// Largest file served (the front buffers responses).
pub const MAX_FILE: u64 = 64 << 20;
const MAX_ENTRIES: usize = 1000;
const MAX_DEPTH: usize = 8;

#[derive(Debug, Serialize, PartialEq)]
pub struct Entry {
    /// Relative to the results folder, `/`-separated.
    pub path: String,
    pub bytes: u64,
    pub modified_ms: i64,
}

/// Where a task's results are now: its live folder, else the copy kept after cleanup.
pub fn results_dir(layout: &Layout, task: &Task) -> PathBuf {
    let live = layout.task_dir(&task.id).join("results");
    if std::fs::symlink_metadata(&live).is_ok_and(|m| m.is_dir()) {
        return live;
    }
    layout
        .project_results(task.project_id.as_deref().unwrap_or("_none"))
        .join(&task.id)
}

/// Regular files below `root`, sorted. Links and special files are left out.
// shortcut: walks by path, so a directory swapped for a link between the check and the read can
// list foreign names (not contents); reading files goes through `open`, which cannot be fooled.
pub fn list(root: &Path) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_owned(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if out.len() >= MAX_ENTRIES {
                break;
            }
            let Ok(meta) = e.path().symlink_metadata() else {
                continue;
            };
            let name = e.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if meta.is_file() {
                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                out.push(Entry {
                    path: rel,
                    bytes: meta.len(),
                    modified_ms,
                });
            } else if meta.is_dir() && depth + 1 < MAX_DEPTH {
                stack.push((e.path(), rel, depth + 1));
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Opens `rel` below `root` without following any link on the way. Only plain names are accepted.
pub fn open(root: &Path, rel: &str) -> std::io::Result<(File, u64)> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a result file");
    let parts: Vec<&std::ffi::OsStr> = Path::new(rel)
        .components()
        .map(|c| match c {
            Component::Normal(n) => Ok(n),
            _ => Err(invalid()),
        })
        .collect::<Result<_, _>>()?;
    let Some((file, dirs)) = parts.split_last() else {
        return Err(invalid());
    };
    let dir_flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut fd: OwnedFd = nix::fcntl::open(root, dir_flags, Mode::empty())?;
    for d in dirs {
        fd = openat(&fd, *d, dir_flags, Mode::empty())?;
    }
    let f = File::from(openat(
        &fd,
        *file,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::empty(),
    )?);
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    Ok((f, meta.len()))
}

/// The content type and whether the browser may show it inline. Scriptable types (HTML, SVG)
/// are downloads only; text is served as plain text so it cannot run in the app's origin.
pub fn content_type(name: &str) -> (&'static str, bool) {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "md" | "markdown" | "txt" | "log" | "csv" | "json" | "yaml" | "yml" | "toml" | "diff" | "patch" => {
            ("text/plain; charset=utf-8", true)
        }
        "png" => ("image/png", true),
        "jpg" | "jpeg" => ("image/jpeg", true),
        "gif" => ("image/gif", true),
        "webp" => ("image/webp", true),
        "pdf" => ("application/pdf", true),
        _ => ("application/octet-stream", false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_opens_only_real_files_below_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("results");
        std::fs::create_dir_all(root.join("charts")).unwrap();
        std::fs::write(root.join("report.md"), "# Done").unwrap();
        std::fs::write(root.join("charts/a.png"), [0x89, b'P']).unwrap();
        let secret = dir.path().join("secret.key");
        std::fs::write(&secret, "k").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("key.md")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        let names: Vec<String> = list(&root).into_iter().map(|e| e.path).collect();
        assert_eq!(names, ["charts/a.png", "report.md"]);
        let (_, len) = open(&root, "charts/a.png").unwrap();
        assert_eq!(len, 2);
        for bad in ["key.md", "up/secret.key", "../secret.key", "/etc/passwd", "", "charts"] {
            assert!(open(&root, bad).is_err(), "{bad} must not open");
        }
    }

    #[test]
    fn scriptable_types_are_downloads() {
        assert_eq!(content_type("r.MD"), ("text/plain; charset=utf-8", true));
        assert_eq!(content_type("x.pdf"), ("application/pdf", true));
        assert!(!content_type("page.html").1);
        assert!(!content_type("logo.svg").1);
        assert!(!content_type("noext").1);
    }
}
