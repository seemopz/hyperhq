//! The company's connector library (spec §7, §9): MCP servers an admin set up, local (`stdio`, a
//! program on the server) or remote (`http`). An agent's `connectors:` list picks them; they are
//! written into the run's own `mcp.json` next to HyperHQ's server. Values of the form
//! `secret:NAME` are company secrets, resolved per run and never stored in the clear.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::audit::Who;
use super::secrets::Vault;
use crate::db::now_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Stdio,
    Http,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connector {
    pub name: String,
    pub kind: Kind,
    /// `stdio`: absolute path of the program.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// `http`: the server's URL.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

pub fn validate(k: &Connector) -> anyhow::Result<()> {
    ensure!(
        (1..=40).contains(&k.name.len())
            && k.name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && k.name != "hyperhq",
        "connector names use a-z, 0-9 and -, up to 40 characters (not \"hyperhq\")"
    );
    match k.kind {
        Kind::Stdio => {
            let cmd = k.command.as_deref().context("a stdio connector needs a command")?;
            ensure!(
                cmd.starts_with('/') && !cmd.split('/').any(|s| s == ".." || s == "."),
                "the command must be an absolute path without . or .."
            );
            ensure!(
                k.url.is_none() && k.headers.is_empty(),
                "stdio connectors have no URL or headers"
            );
        }
        Kind::Http => {
            let url = k.url.as_deref().context("an http connector needs a URL")?;
            ensure!(
                url.starts_with("https://") || url.starts_with("http://"),
                "the URL must be http(s)"
            );
            ensure!(
                k.command.is_none() && k.args.is_empty() && k.env.is_empty(),
                "http connectors have no command"
            );
        }
    }
    for key in k.env.keys().chain(k.headers.keys()) {
        ensure!(
            !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "bad variable or header name {key:?}"
        );
    }
    Ok(())
}

pub fn save(c: &Connection, k: &Connector) -> anyhow::Result<()> {
    validate(k)?;
    c.execute(
        "INSERT INTO connectors(name, config, updated_ms) VALUES(?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET config=?2, updated_ms=?3",
        params![k.name, serde_json::to_string(k)?, now_ms()],
    )?;
    Ok(())
}

/// The connectors a run gets: the agent's own that are in `granted` (org model §7: granted to the
/// task's department or project), then its task's project defaults, each once. Also returns the
/// agent's connectors that were dropped for want of a grant.
/// Personal agents get only their own: a project manager could otherwise let a member's agent
/// into the project and so hand it the secrets of the company's connectors.
pub fn for_run(
    c: &Connection,
    agent_id: &str,
    agent: &[String],
    granted: &HashSet<String>,
    task_id: Option<&str>,
) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let personal: bool = c
        .query_row(
            "SELECT owner_user_id IS NOT NULL FROM agents WHERE id=?1",
            [agent_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(true);
    let project: Option<String> = match task_id.filter(|_| !personal) {
        Some(t) => c
            .query_row(
                "SELECT p.connectors FROM tasks t JOIN projects p ON p.id=t.project_id WHERE t.id=?1",
                [t],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let (mut names, not_granted): (Vec<String>, Vec<String>) = agent.iter().cloned().partition(|n| granted.contains(n));
    for n in project
        .and_then(|p| serde_json::from_str::<Vec<String>>(&p).ok())
        .unwrap_or_default()
    {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    Ok((names, not_granted))
}

pub fn get(c: &Connection, name: &str) -> anyhow::Result<Option<Connector>> {
    let cfg: Option<String> = c
        .query_row("SELECT config FROM connectors WHERE name=?1", [name], |r| r.get(0))
        .optional()?;
    cfg.map(|s| serde_json::from_str(&s).context("damaged connector"))
        .transpose()
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Connector>> {
    let names: Vec<String> = c
        .prepare("SELECT name FROM connectors ORDER BY name")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(names.iter().filter_map(|n| get(c, n).ok().flatten()).collect())
}

pub fn delete(c: &Connection, name: &str) -> anyhow::Result<bool> {
    // A later connector of the same name starts without grants.
    c.execute("DELETE FROM grants WHERE kind='connector' AND name=?1", [name])?;
    Ok(c.execute("DELETE FROM connectors WHERE name=?1", [name])? > 0)
}

/// `secret:NAME` is the secret's value; `Bearer secret:NAME` puts `Bearer ` before it, so a header
/// can use the same raw token as an env var, merge lock included.
fn resolve(c: &Connection, vault: Option<&Vault>, value: &str, who: Who, may_merge: bool) -> anyhow::Result<String> {
    let (scheme, rest) = value.strip_prefix("Bearer ").map_or(("", value), |r| ("Bearer ", r));
    match rest.strip_prefix("secret:") {
        Some(name) => {
            anyhow::ensure!(
                !super::secrets::worker_only(c, name)?,
                "secret {name} is for HyperHQ only"
            );
            let name = super::secrets::locked_name(name, may_merge);
            let vault = vault.context("this worker has no secret store")?;
            let secret = vault
                .read(c, name, who)?
                .with_context(|| format!("secret {name} does not exist"))?;
            Ok(format!("{scheme}{secret}"))
        }
        None => Ok(value.to_owned()),
    }
}

/// What a run gets from its agent's connector list.
#[derive(Debug, Default)]
pub struct Rendered {
    /// `mcpServers` entries.
    pub servers: Map<String, Value>,
    /// Programs the sandbox must be able to read.
    pub programs: Vec<std::path::PathBuf>,
    /// Names that could not be set up, with why.
    pub problems: Vec<String>,
}

pub fn render(
    c: &Connection,
    vault: Option<&Vault>,
    names: &[String],
    who: Who,
    may_merge: bool,
) -> anyhow::Result<Rendered> {
    let mut out = Rendered::default();
    for name in names {
        let Some(k) = get(c, name)? else {
            out.problems.push(format!("{name}: no such connector"));
            continue;
        };
        let resolved = |m: &BTreeMap<String, String>| -> anyhow::Result<Map<String, Value>> {
            m.iter()
                .map(|(key, v)| Ok((key.clone(), Value::String(resolve(c, vault, v, who, may_merge)?))))
                .collect()
        };
        let entry = match k.kind {
            Kind::Stdio => resolved(&k.env).map(|env| {
                let cmd = k.command.clone().unwrap_or_default();
                out.programs.push(cmd.clone().into());
                json!({"type": "stdio", "command": cmd, "args": k.args, "env": env})
            }),
            Kind::Http => resolved(&k.headers).map(|h| json!({"type": "http", "url": k.url, "headers": h})),
        };
        match entry {
            Ok(v) => {
                out.servers.insert(name.clone(), v);
            }
            Err(e) => out.problems.push(format!("{name}: {e:#}")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    #[test]
    fn connectors_render_with_secrets_and_report_problems() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        vault.put(&c, "GH", "ghp_x", Who::SYSTEM).unwrap();
        let gh = Connector {
            name: "github".into(),
            kind: Kind::Stdio,
            command: Some("/usr/local/bin/github-mcp".into()),
            args: vec!["stdio".into()],
            env: BTreeMap::from([("GITHUB_TOKEN".into(), "secret:GH".into())]),
            url: None,
            headers: BTreeMap::new(),
        };
        save(&c, &gh).unwrap();
        let web = Connector {
            name: "docs".into(),
            kind: Kind::Http,
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            url: Some("https://mcp.example.org".into()),
            headers: BTreeMap::from([("Authorization".into(), "secret:MISSING".into())]),
        };
        save(&c, &web).unwrap();
        let names = vec!["github".into(), "docs".into(), "nope".into()];
        let r = render(&c, Some(&vault), &names, Who::SYSTEM, true).unwrap();
        assert_eq!(r.servers["github"]["env"]["GITHUB_TOKEN"], "ghp_x");
        assert_eq!(r.programs, [std::path::PathBuf::from("/usr/local/bin/github-mcp")]);
        assert!(!r.servers.contains_key("docs"));
        assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
        let cfg = crate::worker::store::AgentConfig::default();
        let a = crate::worker::store::insert_agent(&c, "a", "m", "medium", "p", &cfg)
            .unwrap()
            .id;
        let mine = crate::worker::store::insert_agent(&c, "mine", "m", "medium", "p", &cfg)
            .unwrap()
            .id;
        c.execute("UPDATE agents SET owner_user_id='u' WHERE id=?1", [&mine])
            .unwrap();
        let t = crate::worker::store::insert_simple_task(&c, "t", "", None).unwrap().id;
        let granted = HashSet::from(["docs".to_owned()]);
        assert_eq!(
            for_run(&c, &a, &["docs".into(), "github".into()], &granted, Some(&t)).unwrap(),
            (vec!["docs".to_owned()], vec!["github".to_owned()]),
            "the agent's own connectors need a grant"
        );
        let names = |agent: &str, task: Option<&str>| for_run(&c, agent, &["docs".into()], &granted, task).unwrap().0;
        let p = crate::worker::domain::insert_project(
            &c,
            &crate::worker::domain::ProjectFields {
                name: Some("infra".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let f = crate::worker::domain::ProjectFields {
            connectors: Some(vec!["github".into(), "docs".into()]),
            ..Default::default()
        };
        crate::worker::domain::update_project(&c, &p.id, &f).unwrap();
        c.execute("UPDATE tasks SET project_id=?2 WHERE id=?1", params![t, p.id])
            .unwrap();
        assert_eq!(
            names(&a, Some(&t)),
            ["docs", "github"],
            "project defaults join the agent's own, once"
        );
        assert_eq!(names(&a, None), ["docs"], "chats have no project");
        assert_eq!(names(&mine, Some(&t)), ["docs"], "personal agents: their own only");
        let bad = crate::worker::domain::ProjectFields {
            connectors: Some(vec!["nope".into()]),
            ..Default::default()
        };
        assert!(crate::worker::domain::update_project(&c, &p.id, &bad).is_err());
        let mut bad = gh.clone();
        bad.command = Some("github-mcp".into());
        assert!(save(&c, &bad).is_err(), "relative command");
        bad.name = "hyperhq".into();
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn a_bearer_header_keeps_the_merge_lock() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        vault.put(&c, "GITHUB_TOKEN", "merge", Who::SYSTEM).unwrap();
        let gh = Connector {
            name: "github".into(),
            kind: Kind::Http,
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            url: Some("https://api.githubcopilot.com/mcp/".into()),
            headers: BTreeMap::from([
                ("Authorization".into(), "Bearer secret:GITHUB_TOKEN".into()),
                ("X-Plain".into(), "Bearer abc".into()),
            ]),
        };
        save(&c, &gh).unwrap();
        let names = vec!["github".to_owned()];
        let header = |may_merge| {
            let r = render(&c, Some(&vault), &names, Who::SYSTEM, may_merge).unwrap();
            (r.servers.get("github").map(|s| s["headers"].clone()), r.problems)
        };
        let (h, problems) = header(false);
        assert!(h.is_none(), "no twin: no connector rather than the merging token");
        assert!(problems[0].contains("GITHUB_TOKEN_NO_MERGE"), "{problems:?}");
        vault.put(&c, "GITHUB_TOKEN_NO_MERGE", "nomerge", Who::SYSTEM).unwrap();
        assert_eq!(header(false).0.unwrap()["Authorization"], "Bearer nomerge");
        let h = header(true).0.unwrap();
        assert_eq!(h["Authorization"], "Bearer merge");
        assert_eq!(h["X-Plain"], "Bearer abc");
    }
}
