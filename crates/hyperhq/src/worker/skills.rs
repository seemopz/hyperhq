//! The company's skill library (spec §9): Claude Code skills (a folder with `SKILL.md` and
//! optional extra files) kept in the company database. An agent's `skills:` list picks them; each
//! run gets its own copy under `<private>/skills/.claude/skills/`, passed with `--add-dir`.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use anyhow::{Context, ensure};
use rusqlite::{Connection, params};
use serde::Serialize;

use crate::db::now_ms;

const MAX_FILES: usize = 100;
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub updated_ms: i64,
}

pub fn valid_name(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && n != "synced"
}

fn valid_path(p: &str) -> bool {
    !p.is_empty() && p.len() <= 200 && Path::new(p).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The `description:` line of SKILL.md's front matter, if any.
fn description(skill_md: &str) -> String {
    let Some(rest) = skill_md.strip_prefix("---") else {
        return String::new();
    };
    let front = rest.split("\n---").next().unwrap_or_default();
    front
        .lines()
        .find_map(|l| l.trim().strip_prefix("description:"))
        .map(|d| d.trim().trim_matches(['"', '\'']).to_owned())
        .unwrap_or_default()
}

/// Replaces a skill with these files (`path` → text). `SKILL.md` is required.
pub fn save(c: &Connection, name: &str, files: &BTreeMap<String, String>) -> anyhow::Result<Skill> {
    ensure!(valid_name(name), "skill names use a-z, 0-9 and -, up to 64 characters");
    ensure!(
        !files.is_empty() && files.len() <= MAX_FILES,
        "a skill has 1 to {MAX_FILES} files"
    );
    let skill_md = files.get("SKILL.md").context("a skill needs a SKILL.md")?;
    ensure!(
        files.values().map(String::len).sum::<usize>() <= MAX_BYTES,
        "a skill may hold at most 2 MiB"
    );
    for p in files.keys() {
        ensure!(valid_path(p), "file paths are relative, without . or .. ({p:?})");
    }
    let now = now_ms();
    let s = Skill {
        name: name.to_owned(),
        description: description(skill_md),
        updated_ms: now,
    };
    c.execute("DELETE FROM skill_files WHERE skill=?1", [name])?;
    for (p, text) in files {
        c.execute(
            "INSERT INTO skill_files(skill, path, content) VALUES(?1, ?2, ?3)",
            params![name, p, text],
        )?;
    }
    c.execute(
        "INSERT INTO skills(name, description, updated_ms) VALUES(?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET description=?2, updated_ms=?3",
        params![name, s.description, now],
    )?;
    Ok(s)
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Skill>> {
    let mut q = c.prepare("SELECT name, description, updated_ms FROM skills ORDER BY name")?;
    Ok(q.query_map([], |r| {
        Ok(Skill {
            name: r.get(0)?,
            description: r.get(1)?,
            updated_ms: r.get(2)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

pub fn files(c: &Connection, name: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let mut q = c.prepare("SELECT path, content FROM skill_files WHERE skill=?1 ORDER BY path")?;
    Ok(q.query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

pub fn delete(c: &Connection, name: &str) -> anyhow::Result<bool> {
    c.execute("DELETE FROM skill_files WHERE skill=?1", [name])?;
    Ok(c.execute("DELETE FROM skills WHERE name=?1", [name])? > 0)
}

/// Writes the named skills into `root/.claude/skills/` and returns the names that do not exist.
pub fn materialize(c: &Connection, names: &[String], root: &Path) -> anyhow::Result<Vec<String>> {
    let mut missing = Vec::new();
    for n in names {
        let f = files(c, n)?;
        if !valid_name(n) || f.is_empty() {
            missing.push(n.clone());
            continue;
        }
        let dir = root.join(".claude/skills").join(n);
        for (p, text) in f {
            // Paths were checked on save; the root is fresh and private, so nothing to follow.
            let file = dir.join(&p);
            std::fs::create_dir_all(file.parent().expect("has a parent"))?;
            // Scripts a skill calls (`./scripts/run.sh`) must run; only text is stored, so the
            // shebang says which file is one.
            let executable = text.starts_with("#!");
            std::fs::write(&file, text)?;
            if executable {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
            }
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    #[test]
    fn skills_are_checked_stored_and_written_per_run() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let md = "---\nname: deploy-guest\ndescription: Deploys a guest VM. Use when asked to deploy.\n---\nSteps…";
        let files = BTreeMap::from([
            ("SKILL.md".to_owned(), md.to_owned()),
            ("scripts/run.sh".to_owned(), "#!/bin/sh\necho".to_owned()),
        ]);
        let s = save(&c, "deploy-guest", &files).unwrap();
        assert_eq!(s.description, "Deploys a guest VM. Use when asked to deploy.");
        let bad = BTreeMap::from([
            ("SKILL.md".to_owned(), "x".to_owned()),
            ("../x".to_owned(), "y".to_owned()),
        ]);
        assert!(save(&c, "evil", &bad).is_err());
        assert!(save(&c, "nomd", &BTreeMap::from([("a.md".to_owned(), "x".to_owned())])).is_err());
        assert!(save(&c, "Bad Name", &files).is_err());
        let dir = tempfile::tempdir().unwrap();
        let missing = materialize(&c, &["deploy-guest".into(), "nope".into()], dir.path()).unwrap();
        assert_eq!(missing, ["nope"]);
        let script = dir.path().join(".claude/skills/deploy-guest/scripts/run.sh");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&script).unwrap().permissions().mode() & 0o111,
            0o111,
            "scripts can run"
        );
        let md = dir.path().join(".claude/skills/deploy-guest/SKILL.md");
        assert_eq!(
            std::fs::metadata(&md).unwrap().permissions().mode() & 0o111,
            0,
            "text stays text"
        );
    }
}
