//! Company structure: projects, the mission and goals (spec §4).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db::{new_id, now_ms};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub description: String,
    pub repo_url: Option<String>,
    /// The secret whose token opens a private `https://github.com/` repository for the worker's
    /// clone and fetches; `None`: `GITHUB_TOKEN_NO_MERGE`, else `GITHUB_TOKEN` (see `repo_token`).
    pub repo_secret: Option<String>,
    pub folder: Option<String>,
    /// Connectors every run on the project's tasks gets besides the agent's own (spec §4).
    pub connectors: Vec<String>,
    pub created_ms: i64,
    pub department_id: String,
    /// Set: hidden, and it takes no new tasks or routines.
    pub archived_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFields {
    pub name: Option<String>,
    pub description: Option<String>,
    pub repo_url: Option<String>,
    /// `""` goes back to the company's GitHub token.
    pub repo_secret: Option<String>,
    pub folder: Option<String>,
    pub connectors: Option<Vec<String>>,
    /// Moving a project takes its open tasks along (org model spec §4).
    pub department_id: Option<String>,
}

fn project_row(r: &rusqlite::Row) -> rusqlite::Result<Project> {
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        repo_url: r.get(3)?,
        folder: r.get(4)?,
        created_ms: r.get(5)?,
        connectors: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
        department_id: r.get(7)?,
        archived_ms: r.get(8)?,
        repo_secret: r.get(9)?,
    })
}

fn check_repo_url(f: &ProjectFields) -> anyhow::Result<()> {
    if let Some(u) = f.repo_url.as_deref().filter(|u| !u.is_empty()) {
        anyhow::ensure!(
            super::workspace::allowed_repo_url(u),
            "repo_url must be https://, ssh:// or user@host:path"
        );
    }
    Ok(())
}

pub fn insert_project(c: &Connection, f: &ProjectFields) -> anyhow::Result<Project> {
    check_repo_url(f)?;
    let name = f.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let name = name.ok_or_else(|| anyhow::anyhow!("name is required"))?;
    let id = new_id();
    let department = match &f.department_id {
        Some(d) => d.clone(),
        None => super::departments::first(c)?,
    };
    anyhow::ensure!(super::departments::get(c, &department)?.is_some(), "unknown department");
    c.execute(
        "INSERT INTO projects(id,name,description,repo_url,folder,created_ms,department_id) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            id,
            name,
            f.description.as_deref().unwrap_or(""),
            f.repo_url,
            f.folder,
            now_ms(),
            department
        ],
    )?;
    if f.connectors.is_some() || f.repo_secret.is_some() {
        let only = ProjectFields {
            connectors: f.connectors.clone(),
            repo_secret: f.repo_secret.clone(),
            ..Default::default()
        };
        update_project(c, &id, &only)?;
    }
    Ok(get_project(c, &id)?.expect("just inserted"))
}

pub fn update_project(c: &Connection, id: &str, f: &ProjectFields) -> anyhow::Result<Option<Project>> {
    check_repo_url(f)?;
    if get_project(c, id)?.is_none() {
        return Ok(None);
    }
    if let Some(n) = f.name.as_deref().map(str::trim) {
        anyhow::ensure!(!n.is_empty(), "name must not be empty");
        c.execute("UPDATE projects SET name=?2 WHERE id=?1", params![id, n])?;
    }
    if let Some(d) = &f.description {
        c.execute("UPDATE projects SET description=?2 WHERE id=?1", params![id, d])?;
    }
    if let Some(r) = &f.repo_url {
        c.execute("UPDATE projects SET repo_url=NULLIF(?2,'') WHERE id=?1", params![id, r])?;
    }
    if let Some(s) = &f.repo_secret {
        c.execute(
            "UPDATE projects SET repo_secret=NULLIF(?2,'') WHERE id=?1",
            params![id, s],
        )?;
    }
    if let Some(r) = &f.folder {
        c.execute("UPDATE projects SET folder=NULLIF(?2,'') WHERE id=?1", params![id, r])?;
    }
    if let Some(d) = &f.department_id {
        anyhow::ensure!(super::departments::get(c, d)?.is_some(), "unknown department");
        c.execute("UPDATE projects SET department_id=?2 WHERE id=?1", params![id, d])?;
        // Finished tasks keep their department, so cost history stays put.
        c.execute(
            "UPDATE tasks SET department_id=?2 WHERE project_id=?1 AND status NOT IN ('done', 'cancelled')",
            params![id, d],
        )?;
    }
    if let Some(list) = &f.connectors {
        for n in list {
            anyhow::ensure!(super::connectors::get(c, n)?.is_some(), "no connector named {n:?}");
        }
        c.execute(
            "UPDATE projects SET connectors=?2 WHERE id=?1",
            params![id, serde_json::to_string(list)?],
        )?;
    }
    let p = get_project(c, id)?.expect("checked above");
    // Checked when either changes: renaming a project whose secret is gone still works.
    if f.repo_secret.is_some() || f.repo_url.is_some() {
        check_repo_secret(c, &p)?;
    }
    Ok(Some(p))
}

/// A chosen repository secret must exist, be one a run could hold (never HyperHQ's own) and serve
/// an `https://github.com/` repository: other remotes never get it.
fn check_repo_secret(c: &Connection, p: &Project) -> anyhow::Result<()> {
    let Some(name) = p.repo_secret.as_deref() else {
        return Ok(());
    };
    anyhow::ensure!(
        super::secrets::exists(c, name)? && !super::secrets::worker_only(c, name)?,
        "no secret named {name:?} that a repository may use"
    );
    anyhow::ensure!(
        p.repo_url.as_deref().is_some_and(is_github_https),
        "a repository secret needs a https://github.com/ repository"
    );
    Ok(())
}

/// Remotes the worker may send a GitHub token to.
pub fn is_github_https(url: &str) -> bool {
    url.starts_with("https://github.com/")
}

pub fn get_project(c: &Connection, id: &str) -> anyhow::Result<Option<Project>> {
    Ok(c.query_row(
        "SELECT id,name,description,repo_url,folder,created_ms,connectors,department_id,archived_ms,repo_secret FROM projects WHERE id=?1",
        [id],
        project_row,
    )
    .optional()?)
}

pub fn list_projects(c: &Connection) -> anyhow::Result<Vec<Project>> {
    let mut st = c.prepare(
        "SELECT id,name,description,repo_url,folder,created_ms,connectors,department_id,archived_ms,repo_secret FROM projects ORDER BY name",
    )?;
    Ok(st.query_map([], project_row)?.collect::<Result<_, _>>()?)
}

pub fn is_archived(c: &Connection, id: &str) -> anyhow::Result<bool> {
    Ok(get_project(c, id)?.is_some_and(|p| p.archived_ms.is_some()))
}

/// Archiving also pauses the project's routines; unarchiving leaves them paused.
pub fn set_archived(c: &Connection, id: &str, archived: bool) -> anyhow::Result<()> {
    c.execute(
        "UPDATE projects SET archived_ms=CASE WHEN ?2 THEN COALESCE(archived_ms, ?3) END WHERE id=?1",
        params![id, archived, now_ms()],
    )?;
    if archived {
        c.execute("UPDATE routines SET enabled=0 WHERE project_id=?1", [id])?;
    }
    Ok(())
}

pub fn set_mission(c: &Connection, text: &str) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO mission(id,text,updated_ms) VALUES(1,?1,?2) ON CONFLICT(id) DO UPDATE SET text=?1, updated_ms=?2",
        params![text, now_ms()],
    )?;
    Ok(())
}

pub fn mission(c: &Connection) -> anyhow::Result<Option<String>> {
    Ok(c.query_row("SELECT text FROM mission WHERE id=1", [], |r| r.get(0))
        .optional()?)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub title: String,
    pub description: String,
    pub parent_goal_id: Option<String>,
    pub status: String,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalFields {
    pub title: Option<String>,
    pub description: Option<String>,
    /// `Some("")` removes the parent.
    pub parent_goal_id: Option<String>,
    pub status: Option<String>,
}

fn goal_row(r: &rusqlite::Row) -> rusqlite::Result<Goal> {
    Ok(Goal {
        id: r.get(0)?,
        title: r.get(1)?,
        description: r.get(2)?,
        parent_goal_id: r.get(3)?,
        status: r.get(4)?,
        created_ms: r.get(5)?,
    })
}

pub fn get_goal(c: &Connection, id: &str) -> anyhow::Result<Option<Goal>> {
    Ok(c.query_row(
        "SELECT id,title,description,parent_goal_id,status,created_ms FROM goals WHERE id=?1",
        [id],
        goal_row,
    )
    .optional()?)
}

pub fn list_goals(c: &Connection) -> anyhow::Result<Vec<Goal>> {
    let mut st =
        c.prepare("SELECT id,title,description,parent_goal_id,status,created_ms FROM goals ORDER BY created_ms")?;
    Ok(st.query_map([], goal_row)?.collect::<Result<_, _>>()?)
}

/// The goal and its ancestors, root first. Stops at a cycle instead of looping.
pub fn goal_chain(c: &Connection, id: &str) -> anyhow::Result<Vec<Goal>> {
    let mut chain = Vec::new();
    let mut next = Some(id.to_owned());
    while let Some(g) = next {
        if chain.iter().any(|x: &Goal| x.id == g) || chain.len() > 64 {
            break;
        }
        let Some(goal) = get_goal(c, &g)? else { break };
        next = goal.parent_goal_id.clone();
        chain.push(goal);
    }
    chain.reverse();
    Ok(chain)
}

/// Sets `goal`'s parent unless that would create a cycle.
fn set_goal_parent(c: &Connection, goal: &str, parent: Option<&str>) -> anyhow::Result<()> {
    if let Some(p) = parent {
        anyhow::ensure!(get_goal(c, p)?.is_some(), "unknown parent goal");
        anyhow::ensure!(
            !goal_chain(c, p)?.iter().any(|g| g.id == goal),
            "this parent would create a cycle"
        );
    }
    c.execute("UPDATE goals SET parent_goal_id=?2 WHERE id=?1", params![goal, parent])?;
    Ok(())
}

pub fn insert_goal(c: &Connection, f: &GoalFields) -> anyhow::Result<Goal> {
    let title = f.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let title = title.ok_or_else(|| anyhow::anyhow!("title is required"))?;
    let id = new_id();
    c.execute(
        "INSERT INTO goals(id,title,description,created_ms) VALUES(?1,?2,?3,?4)",
        params![id, title, f.description.as_deref().unwrap_or(""), now_ms()],
    )?;
    if let Some(p) = f.parent_goal_id.as_deref().filter(|p| !p.is_empty()) {
        set_goal_parent(c, &id, Some(p))?;
    }
    Ok(get_goal(c, &id)?.expect("just inserted"))
}

pub fn update_goal(c: &Connection, id: &str, f: &GoalFields) -> anyhow::Result<Option<Goal>> {
    if get_goal(c, id)?.is_none() {
        return Ok(None);
    }
    if let Some(t) = f.title.as_deref().map(str::trim) {
        anyhow::ensure!(!t.is_empty(), "title must not be empty");
        c.execute("UPDATE goals SET title=?2 WHERE id=?1", params![id, t])?;
    }
    if let Some(d) = &f.description {
        c.execute("UPDATE goals SET description=?2 WHERE id=?1", params![id, d])?;
    }
    if let Some(s) = &f.status {
        anyhow::ensure!(
            matches!(s.as_str(), "active" | "achieved" | "dropped"),
            "unknown goal status"
        );
        c.execute("UPDATE goals SET status=?2 WHERE id=?1", params![id, s])?;
    }
    if let Some(p) = &f.parent_goal_id {
        set_goal_parent(c, id, Some(p.as_str()).filter(|p| !p.is_empty()))?;
    }
    get_goal(c, id)
}

/// The "why" of a task for its briefing: mission, then its goal chain (spec §4).
pub fn why(c: &Connection, goal_id: Option<&str>) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    if let Some(m) = mission(c)?.filter(|m| !m.trim().is_empty()) {
        out.push(format!("Mission: {m}"));
    }
    if let Some(g) = goal_id {
        for goal in goal_chain(c, g)? {
            out.push(format!("Goal: {}", goal.title));
        }
    }
    Ok(out)
}

/// `@name` mentions in a comment, lower-cased and deduplicated, ignoring code spans and blocks.
pub fn mentions(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_block = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
            continue;
        }
        if in_block {
            continue;
        }
        // Drop inline code: text between pairs of backticks.
        let text: String = line.split('`').step_by(2).collect::<Vec<_>>().join(" ");
        let chars: Vec<char> = text.chars().collect();
        for (i, &ch) in chars.iter().enumerate() {
            let starts_word = i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '.');
            if ch != '@' || !starts_word {
                continue;
            }
            let name: String = chars[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '-')
                .collect::<String>()
                .to_ascii_lowercase();
            let name = name.trim_end_matches('-').to_owned();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Reminders for people's tasks (spec §4): one a day before the due time, one at it.
pub fn send_reminders(c: &Connection, now: i64) -> anyhow::Result<usize> {
    let mut q = c.prepare(
        "SELECT id, title, assignee_user_id, due_ms, reminded_before, reminded_due FROM tasks
         WHERE assignee_user_id IS NOT NULL AND due_ms IS NOT NULL AND held=0
           AND status NOT IN ('done','cancelled') AND (reminded_before=0 OR reminded_due=0) AND due_ms <= ?1 + 86400000",
    )?;
    let due: Vec<(String, String, String, i64, bool, bool)> = q
        .query_map([now], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut sent = 0;
    for (id, title, user, due_ms, before, at) in due {
        if now >= due_ms && !at {
            super::store::notify_user(c, &user, "reminder", Some(&id), &format!("Due now: {title}"))?;
            c.execute("UPDATE tasks SET reminded_due=1, reminded_before=1 WHERE id=?1", [&id])?;
            sent += 1;
        } else if now < due_ms && !before {
            super::store::notify_user(c, &user, "reminder", Some(&id), &format!("Due within a day: {title}"))?;
            c.execute("UPDATE tasks SET reminded_before=1 WHERE id=?1", [&id])?;
            sent += 1;
        }
    }
    Ok(sent)
}

// ---- settings ------------------------------------------------------------------------------------

/// Settings, their defaults and allowed values (spec §4, §12).
pub const SETTINGS: &[(&str, &str, &[&str])] = &[
    ("review_before_delivery", "on", &["on", "off"]),
    ("review_after_completion", "off", &["on", "off"]),
    ("plan_approval", "off", &["on", "off"]),
    ("review_gate", "none", &[]),
    ("subtask_notices", "all", &["all", "lead"]),
    ("documents", "on", &["on", "off"]),
    ("board", "on", &["on", "off"]),
    ("agent_language", "en", &[]),
    ("personal_agents", "off", &["on", "off"]),
    ("personal_agents_per_person", "2", &[]),
    ("personal_agent_monthly_tokens", "2000000", &[]),
    // Who an agent's git commits are by; `{agent}` is the agent's name. Projects can set their own.
    ("git_author_name", "{agent}", &[]),
    ("git_author_email", "{agent}@hyperhq.invalid", &[]),
];

pub fn check_setting(key: &str, value: &str) -> anyhow::Result<()> {
    let Some((_, _, allowed)) = SETTINGS.iter().find(|(k, _, _)| *k == key) else {
        anyhow::bail!("unknown setting {key:?}");
    };
    anyhow::ensure!(
        allowed.is_empty() || allowed.contains(&value),
        "{key} is one of {}",
        allowed.join(", ")
    );
    if key == "review_gate" {
        anyhow::ensure!(
            value == "none"
                || value == "human"
                || value
                    .strip_prefix("agent:")
                    .map(|n| n.strip_suffix("+human").unwrap_or(n))
                    .is_some_and(|n| !n.is_empty() && !n.contains('+')),
            "review_gate is none, human, agent:<name> or agent:<name>+human"
        );
    }
    if key.starts_with("personal_agent") && key != "personal_agents" {
        anyhow::ensure!(value.parse::<u64>().is_ok(), "{key} is a whole number");
    }
    if key == "agent_language" {
        anyhow::ensure!(
            (2..=16).contains(&value.len()) && value.chars().all(|c| c.is_ascii_alphabetic() || c == '-'),
            "agent_language is a language code like en or de"
        );
    }
    if key == "git_author_name" {
        anyhow::ensure!(
            !value.trim().is_empty()
                && value.chars().count() <= 100
                && !value.chars().any(|c| c.is_control() || matches!(c, '<' | '>')),
            "git_author_name is a name of up to 100 characters without < or >"
        );
    }
    if key == "git_author_email" {
        anyhow::ensure!(
            value.chars().count() <= 200
                && value
                    .split_once('@')
                    .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty())
                && !value
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>')),
            "git_author_email is an address like name@example.org, without spaces, < or >"
        );
    }
    Ok(())
}

/// Who the git commits of an agent's run are by (name, e-mail): the settings `git_author_name` and
/// `git_author_email` for the run's project (a chat: the company's), `{agent}` replaced by its name.
pub fn git_identity(c: &Connection, project: Option<&str>, agent: &str) -> anyhow::Result<(String, String)> {
    let fill = |key: &str| -> anyhow::Result<String> { Ok(setting(c, key, project)?.replace("{agent}", agent)) };
    Ok((fill("git_author_name")?, fill("git_author_email")?))
}

/// The value for `key`: the project's override, else the company's, else the default.
pub fn setting(c: &Connection, key: &str, project: Option<&str>) -> anyhow::Result<String> {
    let v: Option<String> = c
        .query_row(
            "SELECT value FROM settings WHERE key=?1 AND project_id IN (?2, '') ORDER BY project_id DESC LIMIT 1",
            params![key, project.unwrap_or("")],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.unwrap_or_else(|| {
        SETTINGS
            .iter()
            .find(|(k, _, _)| *k == key)
            .map(|(_, d, _)| (*d).to_owned())
            .unwrap_or_default()
    }))
}

pub fn is_on(c: &Connection, key: &str, project: Option<&str>) -> anyhow::Result<bool> {
    Ok(setting(c, key, project)? == "on")
}

/// Who approves an agent's task for a person (org model spec §5): the person leading the task's
/// department, else the company admins.
pub fn delivery_approvers(c: &Connection, task: &str) -> anyhow::Result<Vec<String>> {
    if let Some(l) = super::departments::lead_of_task(c, task)? {
        return Ok(vec![l]);
    }
    let mut q = c.prepare("SELECT user_id FROM members WHERE role='admin' ORDER BY user_id")?;
    Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

// ---- sub-tasks and dependencies (spec §4 "Delegation and dependencies") ----------------------

/// A wake to enqueue once the transaction that caused it has committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake {
    pub agent_id: String,
    pub task_id: String,
    pub trigger: &'static str,
}

const FINISHED: &str = "('done', 'cancelled')";

pub fn dependencies(c: &Connection, task: &str) -> anyhow::Result<Vec<String>> {
    let mut st = c.prepare("SELECT depends_on FROM task_deps WHERE task_id=?1 ORDER BY depends_on")?;
    Ok(st.query_map([task], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

pub fn children(c: &Connection, task: &str) -> anyhow::Result<Vec<String>> {
    let mut st = c.prepare("SELECT id FROM tasks WHERE parent_task_id=?1 ORDER BY created_ms")?;
    Ok(st.query_map([task], |r| r.get(0))?.collect::<Result<_, _>>()?)
}

/// True while any dependency of `task` is not done.
pub fn has_open_dependencies(c: &Connection, task: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_deps d JOIN tasks t ON t.id=d.depends_on
                       WHERE d.task_id=?1 AND t.status != 'done')",
        [task],
        |r| r.get(0),
    )?)
}

/// Adds "`task` starts when `depends_on` is done". Rejects cycles (spec §4).
pub fn add_dependency(c: &Connection, task: &str, depends_on: &str) -> anyhow::Result<()> {
    anyhow::ensure!(task != depends_on, "a task cannot depend on itself");
    // Walk everything `depends_on` waits for; finding `task` there means a cycle.
    let mut stack = vec![depends_on.to_owned()];
    let mut seen = std::collections::HashSet::new();
    while let Some(t) = stack.pop() {
        anyhow::ensure!(t != task, "this dependency would create a cycle");
        if seen.insert(t.clone()) {
            stack.extend(dependencies(c, &t)?);
        }
    }
    c.execute(
        "INSERT OR IGNORE INTO task_deps(task_id, depends_on) VALUES(?1, ?2)",
        params![task, depends_on],
    )?;
    Ok(())
}

pub fn remove_dependency(c: &Connection, task: &str, depends_on: &str) -> anyhow::Result<bool> {
    Ok(c.execute(
        "DELETE FROM task_deps WHERE task_id=?1 AND depends_on=?2",
        params![task, depends_on],
    )? == 1)
}

/// A cancelled dependency means its dependents can never start as planned: block them and tell a
/// person instead of letting them wait forever. Returns the blocked task ids.
pub fn block_dependents_of_cancelled(
    c: &Connection,
    who: super::audit::Who,
    task: &str,
) -> anyhow::Result<Vec<String>> {
    let mut st = c.prepare(&format!(
        "SELECT t.id FROM task_deps d JOIN tasks t ON t.id=d.task_id WHERE d.depends_on=?1 AND t.status NOT IN {FINISHED}"
    ))?;
    let ids: Vec<String> = st.query_map([task], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for id in &ids {
        super::store::set_task_status(c, who, id, "blocked")?;
        super::store::upsert_inbox(
            c,
            "dependency_cancelled",
            Some(id),
            None,
            "A task this one depends on was cancelled. Decide whether to drop the dependency or cancel this task.",
        )?;
    }
    Ok(ids)
}

/// Wakes caused by `task` reaching `status`: dependents whose dependencies are now all done, and a
/// parent whose children are now all finished (woken once, when the last one finishes).
pub fn wakes_after_status(c: &Connection, task: &str, status: &str) -> anyhow::Result<Vec<Wake>> {
    let mut wakes = Vec::new();
    if status == "done" {
        let mut st = c.prepare(&format!(
            "SELECT t.id, t.assignee_agent_id FROM task_deps d JOIN tasks t ON t.id=d.task_id
             WHERE d.depends_on=?1 AND t.status NOT IN {FINISHED} AND t.assignee_agent_id IS NOT NULL"
        ))?;
        let dependents: Vec<(String, String)> = st
            .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (id, agent) in dependents {
            if !has_open_dependencies(c, &id)? {
                wakes.push(Wake {
                    agent_id: agent,
                    task_id: id,
                    trigger: "dependency_done",
                });
            }
        }
    }
    if matches!(status, "done" | "cancelled") {
        let parent: Option<(String, Option<String>, String)> = c
            .query_row(
                "SELECT p.id, p.assignee_agent_id, p.status FROM tasks t JOIN tasks p ON p.id=t.parent_task_id
                 WHERE t.id=?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((pid, Some(agent), pstatus)) = parent {
            let unfinished: bool = c.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM tasks WHERE parent_task_id=?1 AND status NOT IN {FINISHED})"),
                [&pid],
                |r| r.get(0),
            )?;
            if !unfinished && !matches!(pstatus.as_str(), "done" | "cancelled") {
                wakes.push(Wake {
                    agent_id: agent,
                    task_id: pid,
                    trigger: "children_done",
                });
            }
        }
    }
    Ok(wakes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    fn goal(c: &Connection, title: &str, parent: Option<&str>) -> String {
        insert_goal(
            c,
            &GoalFields {
                title: Some(title.into()),
                parent_goal_id: parent.map(str::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    #[test]
    fn goal_parent_cycle_rejected() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let a = goal(&c, "a", None);
        let b = goal(&c, "b", Some(&a));
        let cc = goal(&c, "c", Some(&b));
        let f = GoalFields {
            parent_goal_id: Some(cc.clone()),
            ..Default::default()
        };
        assert!(update_goal(&c, &a, &f).is_err());
        let f = GoalFields {
            parent_goal_id: Some(a.clone()),
            ..Default::default()
        };
        assert!(update_goal(&c, &a, &f).is_err(), "a goal is not its own parent");
        assert_eq!(
            goal_chain(&c, &cc)
                .unwrap()
                .iter()
                .map(|g| g.title.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn why_lists_mission_then_goals() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        assert!(why(&c, None).unwrap().is_empty());
        set_mission(&c, "Run the homelab reliably").unwrap();
        let a = goal(&c, "Backups", None);
        let b = goal(&c, "Offsite copy", Some(&a));
        assert_eq!(
            why(&c, Some(&b)).unwrap(),
            [
                "Mission: Run the homelab reliably",
                "Goal: Backups",
                "Goal: Offsite copy"
            ]
        );
    }

    fn task(c: &Connection, parent: Option<&str>, assignee: Option<&str>) -> String {
        let n = crate::worker::store::NewTask {
            title: "t".into(),
            parent_task_id: parent.map(str::to_owned),
            assignee_agent_id: assignee.map(str::to_owned),
            ..Default::default()
        };
        crate::worker::store::insert_task(c, &n).unwrap().id
    }

    fn agent(c: &Connection) -> String {
        crate::worker::store::insert_agent(c, "a", "m", "medium", "p", &Default::default())
            .unwrap()
            .id
    }

    fn status(c: &Connection, t: &str, s: &str) -> Vec<Wake> {
        c.execute("UPDATE tasks SET status=?2 WHERE id=?1", params![t, s])
            .unwrap();
        wakes_after_status(c, t, s).unwrap()
    }

    #[test]
    fn dependency_cycle_rejected() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let (a, b, d) = (task(&c, None, None), task(&c, None, None), task(&c, None, None));
        add_dependency(&c, &b, &a).unwrap();
        add_dependency(&c, &d, &b).unwrap();
        assert!(add_dependency(&c, &a, &d).is_err(), "a -> d -> b -> a");
        assert!(add_dependency(&c, &a, &a).is_err());
        add_dependency(&c, &d, &a).unwrap();
        add_dependency(&c, &d, &a).unwrap();
        assert_eq!(dependencies(&c, &d).unwrap().len(), 2, "idempotent");
    }

    #[test]
    fn dependent_starts_when_all_deps_done() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let ag = agent(&c);
        let (a, b) = (task(&c, None, None), task(&c, None, None));
        let x = task(&c, None, Some(&ag));
        add_dependency(&c, &x, &a).unwrap();
        add_dependency(&c, &x, &b).unwrap();
        assert!(has_open_dependencies(&c, &x).unwrap());
        assert!(status(&c, &a, "done").is_empty(), "b still open");
        assert_eq!(
            status(&c, &b, "done"),
            [Wake {
                agent_id: ag,
                task_id: x.clone(),
                trigger: "dependency_done"
            }]
        );
        assert!(!has_open_dependencies(&c, &x).unwrap());
    }

    #[test]
    fn parent_woken_once_when_children_finish() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let ag = agent(&c);
        let p = task(&c, None, Some(&ag));
        let (k1, k2) = (task(&c, Some(&p), None), task(&c, Some(&p), None));
        assert!(status(&c, &k1, "done").is_empty());
        let w = status(&c, &k2, "cancelled");
        assert_eq!(
            w,
            [Wake {
                agent_id: ag,
                task_id: p.clone(),
                trigger: "children_done"
            }],
            "cancelled counts as finished"
        );
        assert_eq!(children(&c, &p).unwrap(), [k1, k2]);
    }

    #[test]
    fn cancelled_dependency_blocks_dependents_with_inbox_item() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let (a, b) = (task(&c, None, None), task(&c, None, None));
        add_dependency(&c, &b, &a).unwrap();
        c.execute("UPDATE tasks SET status='cancelled' WHERE id=?1", [&a])
            .unwrap();
        assert_eq!(
            block_dependents_of_cancelled(&c, super::super::audit::Who::SYSTEM, &a).unwrap(),
            std::slice::from_ref(&b)
        );
        assert_eq!(
            crate::worker::store::get_task(&c, &b).unwrap().unwrap().status,
            "blocked"
        );
        assert_eq!(
            crate::worker::store::open_inbox(&c).unwrap()[0].kind,
            "dependency_cancelled"
        );
    }

    #[test]
    fn mentions_skip_code_and_emails() {
        assert_eq!(
            mentions("@Heimdall please check, cc @mimir and @heimdall."),
            ["heimdall", "mimir"]
        );
        assert!(mentions("mail ops@example.org").is_empty());
        assert!(mentions("run `@heimdall` literally").is_empty());
        assert!(mentions("```\n@heimdall\n```").is_empty());
        assert_eq!(mentions("ask @deck-sync-bot-"), ["deck-sync-bot"]);
    }

    #[test]
    fn reminders_before_and_at_due_once_each() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let n = crate::worker::store::NewTask {
            title: "Sign the contract".into(),
            assignee_user_id: Some("u1".into()),
            due_ms: Some(10 * 86_400_000),
            ..Default::default()
        };
        crate::worker::store::insert_task(&c, &n).unwrap();
        assert_eq!(send_reminders(&c, 8 * 86_400_000).unwrap(), 0, "too early");
        assert_eq!(send_reminders(&c, 9 * 86_400_000 + 1).unwrap(), 1);
        assert_eq!(send_reminders(&c, 9 * 86_400_000 + 2).unwrap(), 0, "once");
        assert_eq!(send_reminders(&c, 10 * 86_400_000).unwrap(), 1);
        assert_eq!(send_reminders(&c, 11 * 86_400_000).unwrap(), 0);
        let items = crate::worker::store::open_inbox(&c).unwrap();
        assert_eq!(items.len(), 1, "one open reminder item, updated");
        assert_eq!(items[0].count, 2);
        assert_eq!(items[0].user_id.as_deref(), Some("u1"), "personal");
    }

    #[test]
    fn git_identity_follows_the_project_and_names_the_agent() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        assert_eq!(
            git_identity(&c, None, "forge").unwrap(),
            ("forge".into(), "forge@hyperhq.invalid".into())
        );
        c.execute_batch(
            "INSERT INTO settings(key, project_id, value) VALUES('git_author_email', '', 'bots+{agent}@acme.test');
             INSERT INTO settings(key, project_id, value) VALUES('git_author_name', 'p1', 'Acme Bot');
             INSERT INTO settings(key, project_id, value) VALUES('git_author_email', 'p1', 'bot@acme.test');",
        )
        .unwrap();
        assert_eq!(
            git_identity(&c, Some("p2"), "forge").unwrap(),
            ("forge".into(), "bots+forge@acme.test".into())
        );
        assert_eq!(
            git_identity(&c, Some("p1"), "forge").unwrap(),
            ("Acme Bot".into(), "bot@acme.test".into())
        );
        for (k, v) in [
            ("git_author_name", "Ada Lovelace"),
            ("git_author_name", "{agent} (HyperHQ)"),
            ("git_author_email", "{agent}@example.org"),
            ("git_author_email", "123+bot@users.noreply.github.com"),
        ] {
            assert!(check_setting(k, v).is_ok(), "{k}={v}");
        }
        for (k, v) in [
            ("git_author_name", " "),
            ("git_author_name", "Eve <eve@x>"),
            ("git_author_name", "line\nbreak"),
            ("git_author_email", "no-at-sign"),
            ("git_author_email", "a b@c"),
            ("git_author_email", "@example.org"),
            ("git_author_email", "a@"),
        ] {
            assert!(check_setting(k, v).is_err(), "{k}={v}");
        }
    }

    #[test]
    fn settings_default_company_and_project_override() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        assert!(is_on(&c, "review_before_delivery", None).unwrap());
        c.execute(
            "INSERT INTO settings(key, project_id, value) VALUES('review_before_delivery', '', 'off')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO settings(key, project_id, value) VALUES('review_before_delivery', 'p1', 'on')",
            [],
        )
        .unwrap();
        assert!(!is_on(&c, "review_before_delivery", None).unwrap());
        assert!(is_on(&c, "review_before_delivery", Some("p1")).unwrap());
        assert!(!is_on(&c, "review_before_delivery", Some("p2")).unwrap());
        assert!(check_setting("review_gate", "agent:mimir").is_ok());
        assert!(check_setting("review_gate", "agent:").is_err());
        assert!(check_setting("review_gate", "agent:mimir+human").is_ok());
        assert!(check_setting("review_gate", "agent:+human").is_err());
        assert!(check_setting("nope", "x").is_err());
        assert!(check_setting("plan_approval", "maybe").is_err());
    }

    #[test]
    fn project_requires_unique_name() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let f = ProjectFields {
            name: Some("infra".into()),
            ..Default::default()
        };
        insert_project(&c, &f).unwrap();
        assert!(insert_project(&c, &f).is_err());
        assert!(insert_project(&c, &ProjectFields::default()).is_err());
    }
}
