//! Where a run executes, and the paths it sees there. Files are always prepared on the server;
//! for a run on a remote runner every path written into them names the runner's copy instead.

use std::path::{Path, PathBuf};

/// The `hyperhq` binary inside a runner VM (root-owned, installed by `hyperhq mac`).
pub const RUNNER_EXE: &str = "/usr/local/hyperhq/bin/hyperhq";
/// Stands for the server's URL in files sent to a runner; the runner puts in the one it polls.
pub const SERVER_PLACEHOLDER: &str = "@SERVER@";

#[derive(Debug, Clone, Default)]
pub struct Place {
    /// (server dir, the run's view of it)
    dirs: Vec<(PathBuf, PathBuf)>,
    home: Option<PathBuf>,
    /// A runner that reports no working sandbox (`--no-sandbox`, taken only with `dev = true`).
    unsandboxed: bool,
}

impl Place {
    /// On the server itself: every path is what it is.
    pub fn local() -> Place {
        Place::default()
    }

    /// On a runner whose user's home is `home`; its files live under `home/hyperhq`.
    pub fn runner(home: &Path) -> Place {
        Place {
            dirs: Vec::new(),
            home: Some(home.to_owned()),
            unsandboxed: false,
        }
    }

    pub fn unsandboxed(mut self) -> Place {
        self.unsandboxed = true;
        self
    }

    pub fn is_unsandboxed(&self) -> bool {
        self.unsandboxed
    }

    /// Maps the server's `local` dir to `<home>/hyperhq/<rel>` on the runner.
    pub fn dir(mut self, local: &Path, rel: &str) -> Place {
        if let Some(home) = &self.home {
            self.dirs.push((local.to_owned(), home.join("hyperhq").join(rel)));
        }
        self
    }

    /// The runner user's home, for a runner place.
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn is_runner(&self) -> bool {
        self.home.is_some()
    }

    /// `p` as the run sees it: below the longest mapped dir that contains it, else unchanged.
    pub fn see(&self, p: &Path) -> PathBuf {
        self.dirs
            .iter()
            .filter(|(local, _)| p.starts_with(local))
            .max_by_key(|(local, _)| local.components().count())
            .map_or_else(
                || p.to_owned(),
                |(local, there)| match p.strip_prefix(local).expect("checked by starts_with") {
                    // `join("")` would add a trailing slash.
                    rest if rest.as_os_str().is_empty() => there.clone(),
                    rest => there.join(rest),
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn see_maps_each_dir_and_keeps_the_rest() {
        let p = Place::runner(Path::new("/Users/admin"))
            .dir(Path::new("/d/run-secrets/r1"), "runs/r1")
            .dir(Path::new("/d/agents/a1/memory"), "memory/a1")
            .dir(Path::new("/d/run-secrets/r1/skills/x"), "elsewhere");
        assert!(p.is_runner());
        assert_eq!(
            p.see(Path::new("/d/run-secrets/r1/secrets/X")),
            Path::new("/Users/admin/hyperhq/runs/r1/secrets/X")
        );
        assert_eq!(
            p.see(Path::new("/d/agents/a1/memory")).to_str(),
            Some("/Users/admin/hyperhq/memory/a1"),
            "no trailing slash: the string goes into settings and env"
        );
        assert_eq!(
            p.see(Path::new("/d/run-secrets/r1/skills/x/SKILL.md")),
            Path::new("/Users/admin/hyperhq/elsewhere/SKILL.md"),
            "the longest matching dir wins"
        );
        assert_eq!(p.see(Path::new("/d/run-secrets/r10")), Path::new("/d/run-secrets/r10"));
        assert_eq!(p.see(Path::new("/usr/bin/git")), Path::new("/usr/bin/git"));
        let local = Place::local();
        assert!(!local.is_runner());
        assert_eq!(
            local.see(Path::new("/d/run-secrets/r1/token")),
            Path::new("/d/run-secrets/r1/token")
        );
    }
}
