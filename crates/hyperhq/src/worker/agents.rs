//! Agents as `AGENT.md` documents (spec §5): Claude Code subagent frontmatter plus HyperHQ fields.
//! The database is the source of truth; every change is a new revision that can be restored.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::audit::{self, Who};
use super::departments;
use super::store::{self, Agent, AgentConfig, AgentLimits, AskHuman, PermissionMode};
use crate::db::{new_id, now_ms};
use crate::run::retry::RetryPolicy;

pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const ROLES: &[&str] = &["manager", "reviewer", "worker"];
/// Per-agent switches for actions that otherwise need confirmation (spec §5, §7).
pub const PERMISSIONS: &[&str] = &[
    "may_push",
    "may_merge",
    "may_edit_agents",
    "may_delete_data",
    "may_push_protected",
    "may_send_mail",
    "may_restart_servers",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly_tokens: Option<u64>,
}

/// The frontmatter of an AGENT.md file. Field names follow the spec §5 example.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Front {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `manager`, `reviewer` or `worker`; sets the default effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connectors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// Labels of remote hosts the agent works on (`hosts`); it starts only while one is usable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    /// Servers the agent may read and run commands on through HyperGate (`server_read`, `server_run`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<String>,
    /// Label of the remote runner the agent's CLI runs on (`runners`); it never runs on the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_on: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permissions: BTreeMap<String, bool>,
    #[serde(default)]
    pub limits: AgentLimits,
    #[serde(default)]
    pub retry: RetryPolicy,
    #[serde(default)]
    pub ask_human: AskHuman,
    #[serde(default, skip_serializing_if = "is_default_mode")]
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    /// `fresh` (default) or `resume` (spec §6.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Seed of the generated pixel avatar; without one the name is the seed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

fn is_default_mode(mode: &PermissionMode) -> bool {
    *mode == PermissionMode::default()
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentDoc {
    pub front: Front,
    /// The job description, appended to Claude Code's default system prompt.
    pub prompt: String,
}

impl AgentDoc {
    /// The effective effort: explicit, else by role (managers and reviewers `high`, workers `medium`).
    pub fn effort(&self) -> String {
        self.front.effort.clone().unwrap_or_else(|| {
            match self.front.role.as_deref() {
                Some("manager" | "reviewer") => "high",
                _ => "medium",
            }
            .to_owned()
        })
    }
}

/// A document from the plain fields of the JSON API.
pub fn front_from(name: &str, model: &str, effort: Option<&str>, config: &AgentConfig) -> Front {
    Front {
        name: name.into(),
        description: String::new(),
        model: model.into(),
        effort: effort.map(str::to_owned),
        title: None,
        role: None,
        reports_to: None,
        connectors: vec![],
        skills: vec![],
        secrets: vec![],
        hosts: vec![],
        servers: vec![],
        run_on: None,
        permissions: BTreeMap::new(),
        limits: config.limits.clone(),
        retry: config.retry,
        ask_human: config.ask_human.clone(),
        permission_mode: config.permission_mode,
        budget: None,
        session: None,
        avatar: None,
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn parse(text: &str) -> Result<AgentDoc, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let rest = text
        .strip_prefix("---\n")
        .ok_or("AGENT.md must start with a '---' frontmatter line")?;
    let (yaml, body) = match rest.find("\n---\n") {
        Some(i) => (&rest[..i], &rest[i + 5..]),
        None => match rest.strip_suffix("\n---") {
            Some(y) => (y, ""),
            None => return Err("the frontmatter has no closing '---' line".into()),
        },
    };
    let front: Front = serde_yaml_ng::from_str(yaml).map_err(|e| format!("frontmatter: {e}"))?;
    let doc = AgentDoc {
        front,
        prompt: body.trim().to_owned(),
    };
    validate(&doc)?;
    Ok(doc)
}

pub fn validate(doc: &AgentDoc) -> Result<(), String> {
    let f = &doc.front;
    if !valid_name(&f.name) {
        return Err("name: use a-z, 0-9 and '-' (it is how people @mention the agent)".into());
    }
    if f.model.trim().is_empty() {
        return Err("model is required".into());
    }
    if let Some(e) = &f.effort
        && !EFFORTS.contains(&e.as_str())
    {
        return Err(format!("effort must be one of {}", EFFORTS.join(", ")));
    }
    if let Some(r) = &f.role
        && !ROLES.contains(&r.as_str())
    {
        return Err(format!("role must be one of {}", ROLES.join(", ")));
    }
    if let Some(s) = &f.session
        && !matches!(s.as_str(), "fresh" | "resume")
    {
        return Err("session must be fresh or resume".into());
    }
    if let Some(a) = &f.avatar
        && (a.is_empty() || a.len() > 64 || a.chars().any(char::is_control))
    {
        return Err("avatar: use 1 to 64 characters".into());
    }
    if let Some(h) = f.hosts.iter().find(|h| !super::hosts::valid_label(h)) {
        return Err(format!(
            "hosts: {h:?} is not a host label (a-z, 0-9 and '-', up to 32 characters)"
        ));
    }
    if let Some(s) = f.servers.iter().find(|s| !super::hosts::valid_label(s)) {
        return Err(format!(
            "servers: {s:?} is not a server name (a-z, 0-9 and '-', up to 32 characters)"
        ));
    }
    if let Some(r) = &f.run_on {
        if !super::hosts::valid_label(r) {
            return Err(format!(
                "run_on: {r:?} is not a runner label (a-z, 0-9 and '-', up to 32 characters)"
            ));
        }
        // The ssh config of `hosts` names files on the server, which a runner run cannot reach.
        if !f.hosts.is_empty() {
            return Err("run_on and hosts cannot be combined: a runner run has no ssh hosts".into());
        }
    }
    if let Some(k) = f.permissions.keys().find(|k| !PERMISSIONS.contains(&k.as_str())) {
        return Err(format!("unknown permission {k:?}; known: {}", PERMISSIONS.join(", ")));
    }
    // 0 would mean "no tokens at all" and divide by zero in the budget warning; pause the agent
    // instead. The cap keeps the value an SQLite integer.
    if let Some(t) = f.budget.as_ref().and_then(|b| b.monthly_tokens)
        && !(1..=i64::MAX as u64).contains(&t)
    {
        return Err("budget.monthly_tokens must be at least 1 (pause the agent to stop it)".into());
    }
    Ok(())
}

pub fn render(doc: &AgentDoc) -> String {
    let yaml = serde_yaml_ng::to_string(&doc.front).expect("frontmatter always serialises");
    format!("---\n{yaml}---\n{}\n", doc.prompt)
}

/// The document of a stored agent.
pub fn doc_of(c: &Connection, agent_id: &str) -> anyhow::Result<Option<AgentDoc>> {
    let row: Option<(String, String)> = c
        .query_row("SELECT front, prompt FROM agents WHERE id=?1", [agent_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((front, prompt)) = row else { return Ok(None) };
    if let Ok(front) = serde_json::from_str::<Front>(&front) {
        return Ok(Some(AgentDoc { front, prompt }));
    }
    // Agents saved before AGENT.md storage have `front = '{}'`: rebuild it from their columns.
    let agent = store::get_agent(c, agent_id)?.ok_or_else(|| anyhow::anyhow!("agent {agent_id} vanished"))?;
    let mut front = front_from(&agent.name, &agent.model, Some(&agent.effort), &agent.config);
    front.description = agent.description;
    front.title = agent.title;
    front.role = agent.role;
    front.reports_to = agent.reports_to;
    Ok(Some(AgentDoc { front, prompt }))
}

/// Rejects a `reports_to` that names nobody or closes a loop of agents.
fn check_reports_to(c: &Connection, agent_name: &str, reports_to: Option<&str>) -> Result<(), String> {
    let Some(mut boss) = reports_to.map(str::to_owned) else {
        return Ok(());
    };
    let db = |e: rusqlite::Error| e.to_string();
    let is_member: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM members WHERE user_id=?1 OR name=?1)",
            [&boss],
            |r| r.get(0),
        )
        .map_err(db)?;
    let is_agent: bool = c
        .query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE name=?1)", [&boss], |r| {
            r.get(0)
        })
        .map_err(db)?;
    if !is_member && !is_agent && boss != agent_name {
        return Err(format!("reports_to: no agent or member named {boss:?}"));
    }
    for _ in 0..256 {
        if boss == agent_name {
            return Err("reports_to would create a reporting loop".into());
        }
        let next: Option<Option<String>> = c
            .query_row("SELECT reports_to FROM agents WHERE name=?1", [&boss], |r| r.get(0))
            .optional()
            .map_err(db)?;
        match next.flatten() {
            Some(n) => boss = n,
            None => return Ok(()),
        }
    }
    Err("reports_to chain is too long".into())
}

#[derive(Debug)]
pub enum SaveError {
    Invalid(String),
    Db(anyhow::Error),
}

impl From<rusqlite::Error> for SaveError {
    fn from(e: rusqlite::Error) -> Self {
        SaveError::Db(e.into())
    }
}

impl From<anyhow::Error> for SaveError {
    fn from(e: anyhow::Error) -> Self {
        SaveError::Db(e)
    }
}

/// Creates (`id = None`) or updates an agent from a document, writes a revision and an audit row.
/// Call inside a transaction.
pub fn save(c: &Connection, id: Option<&str>, doc: &AgentDoc, who: Who) -> Result<Agent, SaveError> {
    save_in(c, id, doc, who, None)
}

/// `save`, with the department a new agent starts in (it must exist); an update keeps the agent's.
pub fn save_in(
    c: &Connection,
    id: Option<&str>,
    doc: &AgentDoc,
    who: Who,
    department: Option<&str>,
) -> Result<Agent, SaveError> {
    validate(doc).map_err(SaveError::Invalid)?;
    check_reports_to(c, &doc.front.name, doc.front.reports_to.as_deref()).map_err(SaveError::Invalid)?;
    // Without one, a new agent starts in its creator's department; `move_agent` changes it later.
    let department = match id {
        Some(id) => c
            .query_row("SELECT department_id FROM agents WHERE id=?1", [id], |r| r.get(0))
            .optional()?,
        None => department.map(str::to_owned),
    };
    let department: String = match department {
        Some(d) => d,
        None => departments::default_for(c, None, who)?,
    };
    if let Some(boss) = doc.front.reports_to.as_deref() {
        departments::check_reports_to(c, &department, id, boss).map_err(SaveError::Invalid)?;
    }
    let taken: Option<String> = c
        .query_row("SELECT id FROM agents WHERE name=?1", [&doc.front.name], |r| r.get(0))
        .optional()?;
    if taken.is_some() && taken.as_deref() != id {
        return Err(SaveError::Invalid(format!(
            "an agent named {:?} exists",
            doc.front.name
        )));
    }
    let f = &doc.front;
    let config = AgentConfig {
        limits: f.limits.clone(),
        retry: f.retry,
        ask_human: f.ask_human.clone(),
        permission_mode: f.permission_mode,
    };
    let config_json = serde_json::to_string(&config).map_err(anyhow::Error::from)?;
    let front_json = serde_json::to_string(f).map_err(anyhow::Error::from)?;
    let created = id.is_none();
    let id = match id {
        Some(id) => {
            let old_name: Option<String> = c
                .query_row("SELECT name FROM agents WHERE id=?1", [id], |r| r.get(0))
                .optional()?;
            // Renamed: the agents reporting to it follow, in the column and in their stored AGENT.md,
            // each with a revision of its own (an editor holding the old one then gets a conflict).
            if let Some(old) = old_name.filter(|o| *o != f.name) {
                let reports: Vec<String> = c
                    .prepare("SELECT id FROM agents WHERE reports_to=?1 AND id!=?2")?
                    .query_map(params![old, id], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                c.execute(
                    "UPDATE agents SET reports_to=?2, front=json_set(front, '$.reports_to', ?2)
                     WHERE reports_to=?1 AND id!=?3",
                    params![old, f.name, id],
                )?;
                for r in reports {
                    if let Some(d) = doc_of(c, &r)? {
                        add_revision(c, &r, &d, who, "agent.update")?;
                    }
                }
            }
            let n = c.execute(
                "UPDATE agents SET name=?2, model=?3, effort=?4, prompt=?5, config=?6, description=?7, title=?8,
                 role=?9, reports_to=?10, front=?11 WHERE id=?1",
                params![
                    id,
                    f.name,
                    f.model,
                    doc.effort(),
                    doc.prompt,
                    config_json,
                    f.description,
                    f.title,
                    f.role,
                    f.reports_to,
                    front_json
                ],
            )?;
            if n == 0 {
                return Err(SaveError::Invalid(format!("no agent {id}")));
            }
            id.to_owned()
        }
        None => {
            let id = new_id();
            c.execute(
                "INSERT INTO agents(id, name, model, effort, prompt, config, created_ms, description, title, role,
                                    reports_to, front, department_id)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    id,
                    f.name,
                    f.model,
                    doc.effort(),
                    doc.prompt,
                    config_json,
                    now_ms(),
                    f.description,
                    f.title,
                    f.role,
                    f.reports_to,
                    front_json,
                    department
                ],
            )?;
            id
        }
    };
    add_revision(c, &id, doc, who, if created { "agent.create" } else { "agent.update" })?;
    Ok(store::get_agent(c, &id)?.expect("just saved"))
}

/// The agent's newest revision number; 0 before its first.
pub fn latest_rev(c: &Connection, id: &str) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT COALESCE(MAX(rev), 0) FROM agent_revisions WHERE agent_id=?1",
        [id],
        |r| r.get(0),
    )
}

/// Takes a secret off the agent's list as a new revision (its direct grant was removed). The stored
/// document is not validated again: a removal must not fail over something else in it.
pub fn unlist_secret(c: &Connection, id: &str, name: &str, who: Who) -> anyhow::Result<()> {
    let Some(mut doc) = doc_of(c, id)? else { return Ok(()) };
    if !doc.front.secrets.iter().any(|s| s == name) {
        return Ok(());
    }
    doc.front.secrets.retain(|s| s != name);
    c.execute(
        "UPDATE agents SET front=?2 WHERE id=?1",
        params![id, serde_json::to_string(&doc.front)?],
    )?;
    add_revision(c, id, &doc, who, "agent.update")
}

/// Stores `doc` as the agent's next revision and records it in the audit log.
fn add_revision(c: &Connection, id: &str, doc: &AgentDoc, who: Who, action: &str) -> anyhow::Result<()> {
    let rev: i64 = c.query_row(
        "SELECT COALESCE(MAX(rev), 0) + 1 FROM agent_revisions WHERE agent_id=?1",
        [id],
        |r| r.get(0),
    )?;
    c.execute(
        "INSERT INTO agent_revisions(agent_id, rev, body, actor_kind, actor_id, ts_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, rev, render(doc), who.kind, who.id, now_ms()],
    )?;
    audit::record(
        c,
        who,
        action,
        id,
        &serde_json::json!({"name": doc.front.name, "rev": rev}),
    )?;
    Ok(())
}

/// True if `new` would give the agent anything its editor (`editor`) lacks, or more budget/limits
/// than it has now (`current`). Agents can never grant rights they do not have (spec §7).
pub fn grants_beyond(editor: &Front, current: Option<&Front>, new: &Front) -> bool {
    let perm = |f: &Front, k: &str| f.permissions.get(k).copied().unwrap_or(false);
    let new_perm = new
        .permissions
        .iter()
        .any(|(k, v)| *v && !perm(editor, k) && !current.is_some_and(|c| perm(c, k)));
    let outside = |list: &[String], allowed: &[String], had: Option<&[String]>| {
        list.iter()
            .any(|x| !allowed.contains(x) && !had.is_some_and(|h| h.contains(x)))
    };
    let new_secret = outside(&new.secrets, &editor.secrets, current.map(|c| c.secrets.as_slice()));
    let new_host = outside(&new.hosts, &editor.hosts, current.map(|c| c.hosts.as_slice()));
    let new_server = outside(&new.servers, &editor.servers, current.map(|c| c.servers.as_slice()));
    let new_runner =
        new.run_on.is_some() && new.run_on != editor.run_on && current.is_none_or(|c| c.run_on != new.run_on);
    let new_connector = outside(
        &new.connectors,
        &editor.connectors,
        current.map(|c| c.connectors.as_slice()),
    );
    let more_budget = match (
        current.and_then(|c| c.budget.as_ref()).and_then(|b| b.monthly_tokens),
        new.budget.as_ref().and_then(|b| b.monthly_tokens),
    ) {
        (Some(old), Some(n)) => n > old,
        (Some(_), None) => true,
        _ => false,
    };
    let longer = |old: u32, n: u32| old > 0 && (n == 0 || n > old);
    let chat_idle = |m: u32| if m == 0 { 10 } else { m };
    let more_limits = current.is_some_and(|c| {
        longer(c.limits.max_run_min, new.limits.max_run_min)
            || longer(c.limits.silence_timeout_min, new.limits.silence_timeout_min)
            // 0 is the default of 10 minutes here, not "off".
            || chat_idle(new.limits.chat_idle_min) > chat_idle(c.limits.chat_idle_min)
    });
    let renamed = current.is_some_and(|c| c.name != new.name);
    let new_skill = outside(&new.skills, &editor.skills, current.map(|c| c.skills.as_slice()));
    // How the agent works and whom it answers to: a manager turning itself into a worker would
    // skip plan approval, `assume` silences its questions, a pricier model or more retries cost.
    let reshaped = current.is_some_and(|c| {
        c.role != new.role
            || c.reports_to != new.reports_to
            || c.ask_human != new.ask_human
            || c.retry != new.retry
            || c.model != new.model
            || c.effort != new.effort
            || c.session != new.session
            // Where it runs moves its secrets and working copy: a runner and the server alike.
            || c.run_on != new.run_on
    });
    let looser_mode = current.is_some_and(|c| new.permission_mode > c.permission_mode)
        || new.permission_mode > editor.permission_mode;
    new_perm
        || looser_mode
        || new_secret
        || new_host
        || new_server
        || new_runner
        || new_connector
        || more_budget
        || more_limits
        || renamed
        || new_skill
        || reshaped
}

/// Claude Code permission rules for a run (spec §7). Without the matching right, pushing and merging
/// are denied outright; the dangerous actions ask a person (through the permission-prompt tool),
/// except in bypass mode, which asks nothing and keeps only the denials.
/// shortcut: rules match command prefixes, so a script can get around them; the hard locks for the
/// top risks live in credentials (M8), as the spec says.
pub fn permission_rules(perms: &BTreeMap<String, bool>, mode: PermissionMode) -> serde_json::Value {
    let may = |k: &str| perms.get(k).copied().unwrap_or(false);
    // Only hooks call these two: denied, the model cannot see them despite the `allow` below.
    let mut deny: Vec<&str> = vec!["mcp__hyperhq__pre_tool_use", "mcp__hyperhq__permission_denied"];
    let mut ask: Vec<&str> = vec![];
    if !may("may_push") {
        deny.push("Bash(git push *)");
    } else if !may("may_push_protected") {
        ask.extend([
            "Bash(git push --force *)",
            "Bash(git push -f *)",
            "Bash(git push --force-with-lease *)",
        ]);
    }
    if !may("may_merge") {
        deny.extend(["Bash(gh pr merge *)", "Bash(git merge *)"]);
    }
    if !may("may_delete_data") {
        ask.extend(["Bash(rm -rf *)", "Bash(rm -r *)", "Bash(rm -fr *)"]);
    }
    if !may("may_restart_servers") {
        ask.extend([
            "Bash(systemctl restart *)",
            "Bash(systemctl stop *)",
            "Bash(reboot *)",
            "Bash(shutdown *)",
        ]);
    }
    if !may("may_send_mail") {
        ask.extend(["Bash(sendmail *)", "Bash(mail *)", "Bash(mutt *)"]);
    }
    if mode == PermissionMode::Bypass {
        ask.clear();
    }
    // HyperHQ's own tools are never left to auto mode's classifier, which once refused set_status.
    serde_json::json!({ "permissions": { "allow": ["mcp__hyperhq__*"], "deny": deny, "ask": ask } })
}

#[derive(Debug, Clone, Serialize)]
pub struct Revision {
    pub rev: i64,
    pub actor_kind: String,
    pub actor_id: String,
    pub ts_ms: i64,
}

pub fn revisions(c: &Connection, agent_id: &str) -> anyhow::Result<Vec<Revision>> {
    let mut st =
        c.prepare("SELECT rev, actor_kind, actor_id, ts_ms FROM agent_revisions WHERE agent_id=?1 ORDER BY rev DESC")?;
    Ok(st
        .query_map([agent_id], |r| {
            Ok(Revision {
                rev: r.get(0)?,
                actor_kind: r.get(1)?,
                actor_id: r.get(2)?,
                ts_ms: r.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

pub fn revision_body(c: &Connection, agent_id: &str, rev: i64) -> anyhow::Result<Option<String>> {
    Ok(c.query_row(
        "SELECT body FROM agent_revisions WHERE agent_id=?1 AND rev=?2",
        params![agent_id, rev],
        |r| r.get(0),
    )
    .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    /// The example from spec §5, verbatim.
    const SPEC_EXAMPLE: &str = "---
name: heimdall
description: Server operator for the homelab
model: claude-sonnet-5-5
effort: medium
# HyperHQ fields
title: Server Operator
reports_to: sapi
connectors: [github, nextcloud]
skills: [deploy-guest, check-mediaserver]
secrets: [ssh:svc-ops, github:token]
permissions:
  may_push: true
  may_merge: false
  may_edit_agents: false
limits: { silence_timeout_min: 10, max_run_min: 60 }
retry: { mode: backoff }   # or { mode: fixed, attempts: 2 }
ask_human: block           # block | assume
budget: { monthly_tokens: 20000000 }
---
You are Heimdall, the server operator… (job description = prompt)
";

    #[test]
    fn agent_md_roundtrip_matches_spec_example() {
        let doc = parse(SPEC_EXAMPLE).unwrap();
        assert_eq!(doc.front.name, "heimdall");
        assert_eq!(doc.front.secrets, ["ssh:svc-ops", "github:token"]);
        assert_eq!(doc.front.permissions.get("may_push"), Some(&true));
        assert_eq!(doc.front.retry, RetryPolicy::Backoff { notify_after: 3 });
        assert_eq!(
            doc.front.budget,
            Some(Budget {
                monthly_tokens: Some(20_000_000)
            })
        );
        assert_eq!(
            doc.prompt,
            "You are Heimdall, the server operator… (job description = prompt)"
        );
        assert_eq!(parse(&render(&doc)).unwrap(), doc);
    }

    #[test]
    fn invalid_documents_rejected() {
        let ok = "---\nname: a\nmodel: m\n---\nhi";
        assert!(parse(ok).is_ok());
        assert!(parse("name: a").is_err(), "no frontmatter");
        assert!(
            parse("---\nname: a\nmodel: m\nwhatever: 1\n---\n")
                .unwrap_err()
                .contains("whatever")
        );
        assert!(parse("---\nname: A B\nmodel: m\n---\n").is_err());
        assert!(parse("---\nname: a\nmodel: m\neffort: huge\n---\n").is_err());
        assert!(
            parse("---\nname: a\nmodel: m\nbudget: {monthly_tokens: 0}\n---\n").is_err(),
            "a zero budget would break the budget warning"
        );
        assert!(parse("---\nname: a\nmodel: m\npermissions: {may_fly: true}\n---\n").is_err());
        assert!(parse("---\nname: a\nmodel: m\n").is_err(), "unclosed frontmatter");
    }

    #[test]
    fn permission_rules_follow_rights() {
        let none = permission_rules(&BTreeMap::new(), PermissionMode::Auto);
        assert_eq!(none["permissions"]["allow"], serde_json::json!(["mcp__hyperhq__*"]));
        let deny = none["permissions"]["deny"].as_array().unwrap();
        assert!(deny.contains(&serde_json::json!("Bash(git push *)")));
        assert!(deny.contains(&serde_json::json!("Bash(gh pr merge *)")));
        assert!(
            none["permissions"]["ask"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("Bash(rm -rf *)"))
        );
        let pusher = permission_rules(
            &BTreeMap::from([("may_push".to_owned(), true), ("may_delete_data".to_owned(), true)]),
            PermissionMode::Auto,
        );
        assert!(
            !pusher["permissions"]["deny"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("Bash(git push *)"))
        );
        let ask = pusher["permissions"]["ask"].as_array().unwrap();
        assert!(
            ask.contains(&serde_json::json!("Bash(git push --force *)")),
            "force push still asks"
        );
        assert!(!ask.contains(&serde_json::json!("Bash(rm -rf *)")));
    }

    #[test]
    fn rules_per_mode() {
        let none = BTreeMap::new();
        let bypass = permission_rules(&none, PermissionMode::Bypass);
        assert_eq!(bypass["permissions"]["ask"], serde_json::json!([]));
        let deny = bypass["permissions"]["deny"].as_array().unwrap();
        for rule in [
            "Bash(git push *)",
            "Bash(git merge *)",
            "mcp__hyperhq__pre_tool_use",
            "mcp__hyperhq__permission_denied",
        ] {
            assert!(deny.iter().any(|d| d == rule), "{rule}");
        }
        let auto = permission_rules(&none, PermissionMode::Auto);
        assert_eq!(auto, permission_rules(&none, PermissionMode::Manual));
        assert!(!auto["permissions"]["ask"].as_array().unwrap().is_empty());
    }

    #[test]
    fn hosts_field_parses_and_validates() {
        let doc = parse("---\nname: ios\nmodel: m\nhosts: [xcode]\n---\n").unwrap();
        assert_eq!(doc.front.hosts, vec!["xcode".to_string()]);
        assert!(validate(&doc).is_ok());
        assert!(
            parse("---\nname: ios\nmodel: m\nhosts: [X]\n---\n")
                .unwrap_err()
                .contains("hosts")
        );
    }

    #[test]
    fn servers_field_parses_validates_and_is_guarded() {
        let doc = parse("---\nname: ops\nmodel: m\nservers: [web01]\n---\n").unwrap();
        assert_eq!(doc.front.servers, vec!["web01".to_string()]);
        assert!(
            parse("---\nname: ops\nmodel: m\nservers: [X]\n---\n")
                .unwrap_err()
                .contains("servers")
        );
        let f = |md: &str| parse(md).unwrap().front;
        let lead = f("---\nname: lead\nmodel: m\n---\n");
        let plain = f("---\nname: ops\nmodel: m\n---\n");
        let on_web = f("---\nname: ops\nmodel: m\nservers: [web01]\n---\n");
        assert!(
            grants_beyond(&lead, Some(&plain), &on_web),
            "an editor without web01 cannot give it"
        );
        assert!(grants_beyond(&lead, None, &on_web));
        assert!(!grants_beyond(&lead, Some(&on_web), &on_web), "keeping it is fine");
        let web_lead = f("---\nname: lead\nmodel: m\nservers: [web01]\n---\n");
        assert!(!grants_beyond(&web_lead, Some(&plain), &on_web));
    }

    #[test]
    fn run_on_parses_validates_and_is_guarded() {
        let doc = parse("---\nname: ios\nmodel: m\nrun_on: mac\n---\n").unwrap();
        assert_eq!(doc.front.run_on.as_deref(), Some("mac"));
        assert!(
            parse("---\nname: ios\nmodel: m\nrun_on: Mac\n---\n")
                .unwrap_err()
                .contains("run_on")
        );
        assert!(
            parse("---\nname: ios\nmodel: m\nrun_on: mac\nhosts: [x]\n---\n")
                .unwrap_err()
                .contains("run_on"),
            "a runner run cannot use the server's ssh hosts"
        );
        let f = |md: &str| parse(md).unwrap().front;
        let lead = f("---\nname: lead\nmodel: m\n---\n");
        let plain = f("---\nname: helper\nmodel: m\n---\n");
        let on_mac = f("---\nname: helper\nmodel: m\nrun_on: mac\n---\n");
        assert!(
            grants_beyond(&lead, Some(&plain), &on_mac),
            "a runner is a right like a host"
        );
        assert!(!grants_beyond(&lead, Some(&on_mac), &on_mac), "keeping it is fine");
        assert!(
            grants_beyond(&lead, Some(&on_mac), &plain),
            "moving the agent back to the server is a change like its model"
        );
        let mac_lead = f("---\nname: lead\nmodel: m\nrun_on: mac\n---\n");
        assert!(
            !grants_beyond(&mac_lead, None, &on_mac),
            "a lead on the runner may create a helper there"
        );
        assert!(grants_beyond(&lead, None, &on_mac), "one that is not may not");
    }

    #[test]
    fn grants_beyond_catches_every_widening() {
        let f = |md: &str| parse(md).unwrap().front;
        let lead = f("---\nname: lead\nmodel: m\nsecrets: [a]\npermissions: {may_edit_agents: true}\n---\n");
        let helper = f(
            "---\nname: helper\nmodel: m\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 10, max_run_min: 60}\n---\n",
        );
        assert!(!grants_beyond(
            &lead,
            Some(&helper),
            &f(
                "---\nname: helper\nmodel: m\nbudget: {monthly_tokens: 50}\nlimits: {silence_timeout_min: 10, max_run_min: 30}\n---\nnew job"
            )
        ));
        assert!(grants_beyond(
            &lead,
            Some(&helper),
            &f("---\nname: helper\nmodel: m\npermissions: {may_merge: true}\nbudget: {monthly_tokens: 100}\n---\n")
        ));
        assert!(grants_beyond(
            &lead,
            Some(&helper),
            &f("---\nname: helper\nmodel: m\nsecrets: [b]\nbudget: {monthly_tokens: 100}\n---\n")
        ));
        assert!(
            grants_beyond(
                &lead,
                Some(&helper),
                &f("---\nname: helper\nmodel: m\nhosts: [xcode]\nbudget: {monthly_tokens: 100}\n---\n")
            ),
            "a remote host is a right like a secret"
        );
        let on_mac = f("---\nname: helper\nmodel: m\nhosts: [xcode]\nbudget: {monthly_tokens: 100}\n---\n");
        assert!(
            !grants_beyond(&lead, Some(&on_mac), &on_mac),
            "keeping a host it had is fine"
        );
        assert!(
            !grants_beyond(
                &lead,
                Some(&helper),
                &f("---\nname: helper\nmodel: m\nsecrets: [a]\nbudget: {monthly_tokens: 100}\n---\n")
            ),
            "the editor may share what it has"
        );
        assert!(grants_beyond(
            &lead,
            Some(&helper),
            &f("---\nname: helper\nmodel: m\nbudget: {monthly_tokens: 1000}\n---\n")
        ));
        assert!(
            grants_beyond(
                &lead,
                Some(&helper),
                &f(
                    "---\nname: helper\nmodel: m\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 0, max_run_min: 60}\n---\n"
                )
            ),
            "turning a limit off widens it"
        );
        assert!(
            grants_beyond(
                &lead,
                Some(&helper),
                &f("---\nname: other\nmodel: m\nbudget: {monthly_tokens: 100}\n---\n")
            ),
            "renames go to a person"
        );
        // Reshaping the agent (model, role, questions, reporting line, skills) needs a person too.
        for md in [
            "---\nname: helper\nmodel: m2\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 10, max_run_min: 60}\n---\n",
            "---\nname: helper\nmodel: m\nrole: manager\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 10, max_run_min: 60}\n---\n",
            "---\nname: helper\nmodel: m\nask_human: assume\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 10, max_run_min: 60}\n---\n",
            "---\nname: helper\nmodel: m\nskills: [x]\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 10, max_run_min: 60}\n---\n",
            "---\nname: helper\nmodel: m\nbudget: {monthly_tokens: 100}\nlimits: {silence_timeout_min: 10, max_run_min: 60, chat_idle_min: 600}\n---\n",
        ] {
            assert!(grants_beyond(&lead, Some(&helper), &f(md)), "{md}");
        }
    }

    #[test]
    fn permission_mode_defaults_to_auto_and_round_trips() {
        let plain = parse("---\nname: a\nmodel: m\n---\n").unwrap();
        assert_eq!(plain.front.permission_mode, PermissionMode::Auto);
        assert!(!render(&plain).contains("permission_mode"));
        let m = parse("---\nname: a\nmodel: m\npermission_mode: bypass\n---\n").unwrap();
        assert_eq!(m.front.permission_mode, PermissionMode::Bypass);
        assert!(parse("---\nname: a\nmodel: m\npermission_mode: yolo\n---\n").is_err());
    }

    #[test]
    fn a_looser_permission_mode_is_a_widening() {
        let f = |mode: &str| {
            parse(&format!(
                "---\nname: a\nmodel: m\nbudget: {{monthly_tokens: 1}}\npermission_mode: {mode}\n---\n"
            ))
            .unwrap()
            .front
        };
        let (manual, auto, bypass) = (f("manual"), f("auto"), f("bypass"));
        assert!(grants_beyond(&auto, Some(&auto), &bypass));
        assert!(grants_beyond(&bypass, Some(&manual), &auto), "moving up, whoever edits");
        assert!(grants_beyond(&auto, Some(&bypass), &bypass), "editing a looser agent");
        assert!(grants_beyond(&manual, None, &auto), "creating a looser agent");
        assert!(!grants_beyond(&auto, Some(&bypass), &auto), "tightening");
        assert!(!grants_beyond(&auto, Some(&auto), &manual));
    }

    #[test]
    fn effort_defaults_by_role() {
        let doc = |role: &str| parse(&format!("---\nname: a\nmodel: m\nrole: {role}\n---\n")).unwrap();
        assert_eq!(doc("manager").effort(), "high");
        assert_eq!(doc("reviewer").effort(), "high");
        assert_eq!(doc("worker").effort(), "medium");
        assert_eq!(
            parse("---\nname: a\nmodel: m\nrole: manager\neffort: low\n---\n")
                .unwrap()
                .effort(),
            "low"
        );
    }

    #[test]
    fn avatar_seed_reaches_the_agent() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let mut doc = parse("---\nname: nova\nmodel: m\navatar: nova#3\n---\n").unwrap();
        let a = save(&c, None, &doc, Who::SYSTEM).unwrap();
        assert_eq!(a.avatar.as_deref(), Some("nova#3"));
        assert!(render(&doc).contains("avatar: nova#3"));
        doc.front.avatar = None;
        let a = save(&c, Some(&a.id), &doc, Who::SYSTEM).unwrap();
        assert_eq!(a.avatar, None);
        assert!(!render(&doc).contains("avatar"), "no field when unset");
        assert!(parse("---\nname: a\nmodel: m\navatar: ''\n---\n").is_err());
    }

    #[test]
    fn revisions_and_reports_to() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let who = Who::SYSTEM;
        let sapi = save(
            &c,
            None,
            &parse("---\nname: sapi\nmodel: m\nrole: manager\n---\nCEO").unwrap(),
            who,
        )
        .unwrap();
        let h = save(&c, None, &parse(SPEC_EXAMPLE).unwrap(), who).unwrap();
        assert_eq!(h.effort, "medium");
        // sapi reporting to heimdall would close a loop.
        let looped = parse("---\nname: sapi\nmodel: m\nreports_to: heimdall\n---\nCEO").unwrap();
        assert!(matches!(save(&c, Some(&sapi.id), &looped, who), Err(SaveError::Invalid(m)) if m.contains("loop")));
        let ghost = parse("---\nname: x\nmodel: m\nreports_to: nobody\n---\n").unwrap();
        assert!(matches!(save(&c, None, &ghost, who), Err(SaveError::Invalid(_))));
        let mut changed = doc_of(&c, &h.id).unwrap().unwrap();
        changed.prompt = "New job".into();
        save(&c, Some(&h.id), &changed, who).unwrap();
        assert_eq!(revisions(&c, &h.id).unwrap().len(), 2);
        // An agent stored before AGENT.md storage (front = '{}') still exports.
        c.execute("UPDATE agents SET front='{}' WHERE id=?1", [&sapi.id])
            .unwrap();
        assert_eq!(doc_of(&c, &sapi.id).unwrap().unwrap().front.name, "sapi");
        assert!(
            revision_body(&c, &h.id, 1)
                .unwrap()
                .unwrap()
                .contains("You are Heimdall")
        );
        let dup = parse("---\nname: heimdall\nmodel: m\n---\n").unwrap();
        assert!(matches!(save(&c, None, &dup, who), Err(SaveError::Invalid(_))));
        // Renaming the manager keeps its reports.
        let mut renamed = doc_of(&c, &sapi.id).unwrap().unwrap();
        renamed.front.name = "chief".into();
        save(&c, Some(&sapi.id), &renamed, who).unwrap();
        assert_eq!(
            doc_of(&c, &h.id).unwrap().unwrap().front.reports_to.as_deref(),
            Some("chief")
        );
        let revs = revisions(&c, &h.id).unwrap();
        assert_eq!(revs.len(), 3, "the report got a revision of its own");
        assert!(
            revision_body(&c, &h.id, revs[0].rev)
                .unwrap()
                .unwrap()
                .contains("reports_to: chief")
        );
    }
}
