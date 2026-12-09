//! Files people attach to a task. The originals live in `company_dir/attachments/<task>/`, which
//! only the worker writes and no run mounts; each task run gets a copy (`copy_into`). Listing and
//! opening go through `artifacts`. The folder is outside the task folder, so cleanup keeps it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::artifacts;
use super::workspace::Layout;

/// What the front lets through in one request.
pub const MAX_FILE: usize = 16 << 20;
/// A runner gets all of a task's files inside one job response, with 60 s to download it.
pub const MAX_TOTAL: u64 = 32 << 20;
pub const MAX_COUNT: usize = 50;

#[derive(Debug)]
pub enum AddError {
    Name,
    Exists,
    TooLarge,
    Full,
    Io(std::io::Error),
}

impl From<std::io::Error> for AddError {
    fn from(e: std::io::Error) -> Self {
        AddError::Io(e)
    }
}

/// One plain, visible path component that fits a file system and a line of the agent's prompt.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.chars().any(|c| c == '/' || c == '\\' || c.is_control())
}

pub fn dir(layout: &Layout, task_id: &str) -> PathBuf {
    layout.company_dir.join("attachments").join(task_id)
}

pub fn add(layout: &Layout, task_id: &str, name: &str, data: &[u8]) -> Result<(), AddError> {
    // Between the checks and the rename nothing else may add a file.
    static ADDING: Mutex<()> = Mutex::new(());
    if !valid_name(name) {
        return Err(AddError::Name);
    }
    if data.len() > MAX_FILE {
        return Err(AddError::TooLarge);
    }
    // Written aside first: a broken or crashed upload is never listed or copied into a run.
    let staging = layout.company_dir.join("staging");
    std::fs::create_dir_all(&staging)?;
    let tmp = staging.join(format!("upload-{}", crate::db::new_id()));
    let added = std::fs::write(&tmp, data).map_err(AddError::from).and_then(|()| {
        let _one = ADDING.lock().unwrap_or_else(|e| e.into_inner());
        let to = dir(layout, task_id);
        let there = artifacts::list(&to);
        // A runner on macOS would see two names that differ only in case as one file.
        let lower = name.to_lowercase();
        if there.iter().any(|e| e.path.to_lowercase() == lower) {
            return Err(AddError::Exists);
        }
        let total: u64 = there.iter().map(|e| e.bytes).sum();
        if there.len() >= MAX_COUNT || total + data.len() as u64 > MAX_TOTAL {
            return Err(AddError::Full);
        }
        std::fs::create_dir_all(&to)?;
        Ok(std::fs::rename(&tmp, to.join(name))?)
    });
    if added.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    added
}

/// Whether there was such a file.
pub fn remove(layout: &Layout, task_id: &str, name: &str) -> std::io::Result<bool> {
    if !valid_name(name) {
        return Ok(false);
    }
    match std::fs::remove_file(dir(layout, task_id).join(name)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Copies the task's files to `to` (created only if there are any); returns their names, sorted.
pub fn copy_into(layout: &Layout, task_id: &str, to: &Path) -> std::io::Result<Vec<String>> {
    let from = dir(layout, task_id);
    let names: Vec<String> = artifacts::list(&from).into_iter().map(|e| e.path).collect();
    if !names.is_empty() {
        std::fs::create_dir_all(to)?;
    }
    for name in &names {
        std::fs::copy(from.join(name), to.join(name))?;
    }
    Ok(names)
}

/// What the prompt says about the copies in `dir`, as the run sees it.
pub fn prompt_note(dir: &Path, names: &[String]) -> String {
    let list: String = names.iter().map(|n| format!("\n- {n}")).collect();
    format!(
        "\n\nPeople attached files to this task. Copies are in {} (this run's folder: the path differs \
         in every run, and changes there are lost):{list}",
        dir.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> (tempfile::TempDir, Layout) {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            company_dir: dir.path().join("co"),
        };
        (dir, layout)
    }

    fn names(layout: &Layout, task: &str) -> Vec<String> {
        artifacts::list(&dir(layout, task))
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    #[test]
    fn names_are_one_plain_component() {
        let long = "x".repeat(201);
        for bad in ["", "a/b", "a\\b", ".x", ".", "..", "a\nb", "a\0b", long.as_str()] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        let longest = "x".repeat(200);
        for good in ["Über sicht (1).pdf", "a.tar.gz", "noext", longest.as_str()] {
            assert!(valid_name(good), "{good:?}");
        }
    }

    #[test]
    fn add_refuses_what_exists_and_what_does_not_fit() {
        let (_d, l) = layout();
        add(&l, "t", "a.txt", b"a").unwrap();
        assert!(matches!(add(&l, "t", "../x", b"x"), Err(AddError::Name)));
        assert!(matches!(add(&l, "t", "a.txt", b"b"), Err(AddError::Exists)));
        assert!(matches!(add(&l, "t", "A.TXT", b"b"), Err(AddError::Exists)));
        assert!(matches!(
            add(&l, "t", "big", &vec![0; MAX_FILE + 1]),
            Err(AddError::TooLarge)
        ));
        add(&l, "t", "empty", b"").unwrap();
        assert_eq!(names(&l, "t"), ["a.txt", "empty"]);
        assert_eq!(std::fs::read(dir(&l, "t").join("a.txt")).unwrap(), b"a");

        add(&l, "total", "one", &vec![0; MAX_FILE]).unwrap();
        add(&l, "total", "two", &vec![0; MAX_FILE]).unwrap();
        assert!(matches!(add(&l, "total", "three", b"x"), Err(AddError::Full)));
        for i in 0..MAX_COUNT {
            add(&l, "count", &format!("f{i}"), b"").unwrap();
        }
        assert!(matches!(add(&l, "count", "one-more", b""), Err(AddError::Full)));
        assert_eq!(
            std::fs::read_dir(l.company_dir.join("staging")).unwrap().count(),
            0,
            "no temporary file stays, refused or not"
        );
    }

    #[tokio::test]
    async fn files_survive_cleanup_and_are_copied_for_a_run() {
        let (d, l) = layout();
        l.prepare("t", None, None).await.unwrap();
        add(&l, "t", "b.txt", b"b").unwrap();
        add(&l, "t", "a.txt", b"a").unwrap();
        l.clean("t", None).await.unwrap();
        assert_eq!(names(&l, "t"), ["a.txt", "b.txt"], "cleanup leaves them");

        let to = d.path().join("run/attachments");
        assert_eq!(copy_into(&l, "t", &to).unwrap(), ["a.txt", "b.txt"]);
        assert_eq!(std::fs::read(to.join("b.txt")).unwrap(), b"b");
        let none = d.path().join("run2/attachments");
        assert!(copy_into(&l, "other", &none).unwrap().is_empty());
        assert!(!none.exists(), "no files, no folder");

        assert!(remove(&l, "t", "a.txt").unwrap());
        assert!(!remove(&l, "t", "a.txt").unwrap());
        assert!(!remove(&l, "t", "../b.txt").unwrap(), "only plain names");
        assert_eq!(names(&l, "t"), ["b.txt"]);
    }
}
