//! Departments (org model spec §4): the level between the company and its projects. Every agent,
//! project, routine and task belongs to exactly one; people join one or more. Moving and merging
//! are plain updates.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::audit::Who;
use crate::db::{new_id, now_ms};

#[derive(Debug, Clone, Serialize)]
pub struct Department {
    pub id: String,
    pub name: String,
    pub description: String,
    /// The lead is one person or one agent.
    pub lead_user_id: Option<String>,
    pub lead_agent_id: Option<String>,
    pub members: Vec<String>,
    pub created_ms: i64,
    /// Task runs of the department that may run at once; `None`: only the global limit.
    pub run_limit: Option<i64>,
}

/// An empty lead clears it; setting one kind of lead clears the other. A run limit of 0 clears it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepartmentFields {
    pub name: Option<String>,
    pub description: Option<String>,
    pub lead_user_id: Option<String>,
    pub lead_agent_id: Option<String>,
    pub run_limit: Option<i64>,
}

/// What belongs to a department besides its people.
const OWNED: &[&str] = &["agents", "projects", "routines", "tasks"];

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Department>> {
    let d = c
        .query_row(
            "SELECT id, name, description, lead_user_id, lead_agent_id, created_ms, run_limit FROM departments WHERE id=?1",
            [id],
            |r| {
                Ok(Department {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    lead_user_id: r.get(3)?,
                    lead_agent_id: r.get(4)?,
                    members: Vec::new(),
                    created_ms: r.get(5)?,
                    run_limit: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(mut d) = d else { return Ok(None) };
    d.members = c
        .prepare("SELECT user_id FROM department_members WHERE department_id=?1 ORDER BY joined_ms, user_id")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(Some(d))
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Department>> {
    let ids: Vec<String> = c
        .prepare("SELECT id FROM departments ORDER BY name")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    ids.iter().filter_map(|id| get(c, id).transpose()).collect()
}

/// Creates (`id = None`) or updates a department.
pub fn save(c: &Connection, id: Option<&str>, f: &DepartmentFields) -> anyhow::Result<Department> {
    let name = f.name.as_deref().map(str::trim);
    anyhow::ensure!(name != Some(""), "name must not be empty");
    if let Some(n) = name {
        let taken: Option<String> = c
            .query_row("SELECT id FROM departments WHERE name=?1", [n], |r| r.get(0))
            .optional()?;
        anyhow::ensure!(
            taken.is_none() || taken.as_deref() == id,
            "a department named {n:?} exists"
        );
    }
    let id = match id {
        Some(id) => {
            anyhow::ensure!(get(c, id)?.is_some(), "no department {id}");
            if let Some(n) = name {
                c.execute("UPDATE departments SET name=?2 WHERE id=?1", params![id, n])?;
            }
            id.to_owned()
        }
        None => {
            let id = new_id();
            c.execute(
                "INSERT INTO departments(id, name, created_ms) VALUES(?1, ?2, ?3)",
                params![id, name.ok_or_else(|| anyhow::anyhow!("name is required"))?, now_ms()],
            )?;
            id
        }
    };
    if let Some(d) = &f.description {
        c.execute("UPDATE departments SET description=?2 WHERE id=?1", params![id, d])?;
    }
    if let Some(n) = f.run_limit {
        anyhow::ensure!(n >= 0, "the run limit is a number of runs, or 0 for none");
        c.execute(
            "UPDATE departments SET run_limit=NULLIF(?2, 0) WHERE id=?1",
            params![id, n],
        )?;
    }
    if let Some(u) = f.lead_user_id.as_deref() {
        let known: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM members WHERE user_id=?1)", [u], |r| {
            r.get(0)
        })?;
        anyhow::ensure!(u.is_empty() || known, "the lead is not a member of this company");
        c.execute(
            "UPDATE departments SET lead_user_id=NULLIF(?2, ''), lead_agent_id=NULL WHERE id=?1",
            params![id, u],
        )?;
    }
    if let Some(a) = f
        .lead_agent_id
        .as_deref()
        .filter(|a| !a.is_empty() || f.lead_user_id.is_none())
    {
        let known: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1)", [a], |r| r.get(0))?;
        anyhow::ensure!(a.is_empty() || known, "unknown lead agent");
        // An agent's inbox tools work on the one department it leads.
        let other: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM departments WHERE lead_agent_id=?1 AND id!=?2)",
            params![a, id],
            |r| r.get(0),
        )?;
        anyhow::ensure!(!other, "that agent already leads another department");
        c.execute(
            "UPDATE departments SET lead_agent_id=NULLIF(?2, ''), lead_user_id=NULL WHERE id=?1",
            params![id, a],
        )?;
    }
    Ok(get(c, &id)?.expect("saved"))
}

/// Deletes an empty department. The last one stays: tasks need a department.
pub fn delete(c: &Connection, id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(get(c, id)?.is_some(), "no department {id}");
    let count: i64 = c.query_row("SELECT COUNT(*) FROM departments", [], |r| r.get(0))?;
    anyhow::ensure!(count > 1, "the last department cannot be deleted");
    for table in OWNED {
        let n: i64 = c.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE department_id=?1"),
            [id],
            |r| r.get(0),
        )?;
        anyhow::ensure!(
            n == 0,
            "the department still has {n} {table}: move them or merge the department"
        );
    }
    c.execute("DELETE FROM department_members WHERE department_id=?1", [id])?;
    c.execute("DELETE FROM grants WHERE scope='department' AND scope_id=?1", [id])?;
    c.execute("DELETE FROM budgets WHERE scope='department' AND scope_id=?1", [id])?;
    // Its Claude API key goes with it, also when merged (like its budget).
    super::secrets::delete(c, &super::credentials::department_key(id), super::audit::Who::SYSTEM)?;
    c.execute("DELETE FROM departments WHERE id=?1", [id])?;
    Ok(())
}

/// Moves everything of `from` into `into` and deletes `from`. Finished tasks and runs move too:
/// their department stops existing. Its budget goes with it; `into` keeps its own.
pub fn merge(c: &Connection, from: &str, into: &str) -> anyhow::Result<()> {
    anyhow::ensure!(from != into, "a department cannot be merged into itself");
    anyhow::ensure!(get(c, from)?.is_some(), "no department {from}");
    anyhow::ensure!(get(c, into)?.is_some(), "no department {into}");
    for table in OWNED {
        c.execute(
            &format!("UPDATE {table} SET department_id=?2 WHERE department_id=?1"),
            params![from, into],
        )?;
    }
    c.execute(
        "UPDATE runs SET department_id=?2 WHERE department_id=?1",
        params![from, into],
    )?;
    c.execute(
        "INSERT OR IGNORE INTO grants(scope, scope_id, kind, name)
         SELECT scope, ?2, kind, name FROM grants WHERE scope='department' AND scope_id=?1",
        params![from, into],
    )?;
    c.execute(
        "INSERT OR IGNORE INTO department_members(department_id, user_id, joined_ms)
         SELECT ?2, user_id, joined_ms FROM department_members WHERE department_id=?1",
        params![from, into],
    )?;
    c.execute(
        "UPDATE OR IGNORE note_shares SET target_id=?2 WHERE kind='department' AND target_id=?1",
        params![from, into],
    )?;
    delete(c, from)
}

/// The oldest department: where things go that name none.
pub fn first(c: &Connection) -> anyhow::Result<String> {
    Ok(
        c.query_row("SELECT id FROM departments ORDER BY created_ms, id LIMIT 1", [], |r| {
            r.get(0)
        })?,
    )
}

/// A person's departments, the one they joined first at the front.
pub fn of_user(c: &Connection, user: &str) -> anyhow::Result<Vec<String>> {
    Ok(
        c.prepare("SELECT department_id FROM department_members WHERE user_id=?1 ORDER BY joined_ms, department_id")?
            .query_map([user], |r| r.get(0))?
            .collect::<Result<_, _>>()?,
    )
}

/// Where something new belongs: its project's department, else its creator's (an agent's own, a
/// person's first), else the oldest department.
pub fn default_for(c: &Connection, project: Option<&str>, creator: Who) -> anyhow::Result<String> {
    let found: Option<String> = match (project, creator.kind) {
        (Some(p), _) => c
            .query_row("SELECT department_id FROM projects WHERE id=?1", [p], |r| r.get(0))
            .optional()?,
        (None, "agent") => c
            .query_row("SELECT department_id FROM agents WHERE id=?1", [creator.id], |r| {
                r.get(0)
            })
            .optional()?,
        (None, "human") => of_user(c, creator.id)?.into_iter().next(),
        _ => None,
    };
    match found {
        Some(d) => Ok(d),
        None => first(c),
    }
}

/// Where a new task belongs: like `default_for`, but without a project a person's (or the
/// system's) task follows its agent assignee. An agent's own task stays in its department: work
/// for another department is a handover (org model spec §4).
pub fn default_for_task(
    c: &Connection,
    project: Option<&str>,
    assignee_agent: Option<&str>,
    creator: Who,
) -> anyhow::Result<String> {
    if let (None, Some(a)) = (project, assignee_agent)
        && creator.kind != "agent"
        && let Some(d) = c
            .query_row("SELECT department_id FROM agents WHERE id=?1", [a], |r| r.get(0))
            .optional()?
    {
        return Ok(d);
    }
    default_for(c, project, creator)
}

pub fn add_member(c: &Connection, department: &str, user: &str) -> anyhow::Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO department_members(department_id, user_id, joined_ms) VALUES(?1, ?2, ?3)",
        params![department, user, now_ms()],
    )?;
    Ok(())
}

/// Nobody is without a department: a person in none joins the oldest one.
pub fn join_default(c: &Connection, user: &str) -> anyhow::Result<()> {
    if of_user(c, user)?.is_empty() {
        add_member(c, &first(c)?, user)?;
    }
    Ok(())
}

/// A person who left the company: out of every department, and no longer anyone's lead.
pub fn forget_user(c: &Connection, user: &str) -> anyhow::Result<()> {
    c.execute("DELETE FROM department_members WHERE user_id=?1", [user])?;
    c.execute("UPDATE departments SET lead_user_id=NULL WHERE lead_user_id=?1", [user])?;
    Ok(())
}

/// The department's lead if it is a person who is still in the company.
pub fn lead_user(c: &Connection, department: &str) -> anyhow::Result<Option<String>> {
    Ok(c.query_row(
        "SELECT d.lead_user_id FROM departments d JOIN members m ON m.user_id=d.lead_user_id WHERE d.id=?1",
        [department],
        |r| r.get(0),
    )
    .optional()?)
}

/// The person leading the department a task belongs to, if a person does.
pub fn lead_of_task(c: &Connection, task: &str) -> anyhow::Result<Option<String>> {
    let department: Option<String> = c
        .query_row("SELECT department_id FROM tasks WHERE id=?1", [task], |r| r.get(0))
        .optional()?;
    match department {
        Some(d) => lead_user(c, &d),
        None => Ok(None),
    }
}

pub fn leads(c: &Connection, user: &str, department: &str) -> anyhow::Result<bool> {
    Ok(lead_user(c, department)?.as_deref() == Some(user))
}

/// The departments `user` leads.
pub fn led_by(c: &Connection, user: &str) -> anyhow::Result<Vec<String>> {
    Ok(
        c.prepare("SELECT id FROM departments WHERE lead_user_id=?1 ORDER BY name")?
            .query_map([user], |r| r.get(0))?
            .collect::<Result<_, _>>()?,
    )
}

/// Spec §4: an agent reports to someone in its department or to that department's lead. The
/// department's own lead may report to anyone, which links the org chart.
pub fn check_reports_to(c: &Connection, department: &str, agent_id: Option<&str>, boss: &str) -> Result<(), String> {
    let db = |e: anyhow::Error| e.to_string();
    let d = get(c, department)
        .map_err(db)?
        .ok_or_else(|| format!("no department {department}"))?;
    if agent_id.is_some() && d.lead_agent_id.as_deref() == agent_id {
        return Ok(());
    }
    let ok: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE name=?1 AND (department_id=?2 OR id=?3))
                 OR EXISTS(SELECT 1 FROM members m WHERE (m.user_id=?1 OR m.name=?1) AND (m.user_id=?4
                      OR m.user_id IN (SELECT user_id FROM department_members WHERE department_id=?2)))",
            params![boss, department, d.lead_agent_id, d.lead_user_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if ok {
        Ok(())
    } else {
        Err(format!(
            "reports_to: {boss:?} is neither in department {:?} nor its lead",
            d.name
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::worker::store::{self, AgentConfig, NewTask};

    fn db() -> Connection {
        open_memory(COMPANY_MIGRATIONS).unwrap()
    }

    fn dept(c: &Connection, name: &str) -> String {
        let f = DepartmentFields {
            name: Some(name.into()),
            ..Default::default()
        };
        save(c, None, &f).unwrap().id
    }

    fn member(c: &Connection, id: &str) {
        c.execute(
            "INSERT INTO members(user_id, name, role, created_ms) VALUES(?1, ?1, 'member', 0)",
            [id],
        )
        .unwrap();
    }

    fn agent(c: &Connection, name: &str, department: &str) -> String {
        let a = store::insert_agent(c, name, "m", "low", "p", &AgentConfig::default()).unwrap();
        c.execute(
            "UPDATE agents SET department_id=?2 WHERE id=?1",
            params![a.id, department],
        )
        .unwrap();
        a.id
    }

    const SYSTEM: Who = Who::SYSTEM;

    #[test]
    fn general_exists_and_is_the_default() {
        let c = db();
        assert_eq!(first(&c).unwrap(), "general");
        assert_eq!(default_for(&c, None, SYSTEM).unwrap(), "general");
        assert_eq!(get(&c, "general").unwrap().unwrap().name, "General");
    }

    #[test]
    fn default_follows_project_then_creator() {
        let c = db();
        let (dev, ops) = (dept(&c, "Dev"), dept(&c, "Ops"));
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id) VALUES('p', 'p', 0, ?1)",
            [&ops],
        )
        .unwrap();
        member(&c, "u");
        add_member(&c, &dev, "u").unwrap();
        add_member(&c, &ops, "u").unwrap();
        let a = agent(&c, "a", &ops);
        let human = Who { kind: "human", id: "u" };
        assert_eq!(default_for(&c, Some("p"), human).unwrap(), ops);
        assert_eq!(default_for(&c, None, human).unwrap(), dev);
        assert_eq!(default_for(&c, None, Who { kind: "agent", id: &a }).unwrap(), ops);
        // A person in no department: the oldest one.
        assert_eq!(
            default_for(&c, None, Who { kind: "human", id: "x" }).unwrap(),
            "general"
        );
    }

    #[test]
    fn a_task_defaults_to_project_then_agent_assignee_then_creator() {
        let c = db();
        let (dev, ops) = (dept(&c, "Dev"), dept(&c, "Ops"));
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id) VALUES('p', 'p', 0, ?1)",
            [&dev],
        )
        .unwrap();
        member(&c, "u");
        add_member(&c, &dev, "u").unwrap();
        let (nova, devon) = (agent(&c, "nova", &ops), agent(&c, "devon", &dev));
        let human = Who { kind: "human", id: "u" };
        let task = |project, assignee, creator| default_for_task(&c, project, assignee, creator).unwrap();
        // The project wins over the assignee.
        assert_eq!(task(Some("p"), Some(&nova), human), dev);
        // No project: the agent assignee's department, for a person and for the system.
        assert_eq!(task(None, Some(&nova), human), ops);
        assert_eq!(task(None, Some(&nova), SYSTEM), ops);
        // No agent assignee: the creator's.
        assert_eq!(task(None, None, human), dev);
        // An agent's task stays in its own department, whoever it is for.
        let devon = Who {
            kind: "agent",
            id: &devon,
        };
        assert_eq!(task(None, Some(&nova), devon), dev);
        // Nothing to go by: the oldest department.
        assert_eq!(task(None, None, SYSTEM), "general");
    }

    #[test]
    fn one_lead_person_or_agent() {
        let c = db();
        member(&c, "u");
        let a = agent(&c, "a", "general");
        let lead = |user: Option<&str>, agent: Option<&str>| DepartmentFields {
            lead_user_id: user.map(str::to_owned),
            lead_agent_id: agent.map(str::to_owned),
            ..Default::default()
        };
        let d = save(&c, Some("general"), &lead(Some("u"), None)).unwrap();
        assert_eq!((d.lead_user_id.as_deref(), d.lead_agent_id), (Some("u"), None));
        let d = save(&c, Some("general"), &lead(None, Some(&a))).unwrap();
        assert_eq!((d.lead_user_id, d.lead_agent_id.as_deref()), (None, Some(a.as_str())));
        let d = save(&c, Some("general"), &lead(Some("u"), Some(""))).unwrap();
        assert_eq!((d.lead_user_id.as_deref(), d.lead_agent_id), (Some("u"), None));
        assert!(save(&c, Some("general"), &lead(Some("nobody"), None)).is_err());
        assert!(save(&c, Some("general"), &lead(None, Some("nobody"))).is_err());
        let d = save(&c, Some("general"), &lead(Some(""), None)).unwrap();
        assert_eq!((d.lead_user_id, d.lead_agent_id), (None, None));
    }

    #[test]
    fn names_are_unique_and_not_empty() {
        let c = db();
        dept(&c, "Ops");
        let named = |n: &str| DepartmentFields {
            name: Some(n.into()),
            ..Default::default()
        };
        assert!(save(&c, None, &named("Ops")).is_err());
        assert!(save(&c, None, &named("  ")).is_err());
        assert!(save(&c, None, &DepartmentFields::default()).is_err());
        assert_eq!(save(&c, Some("general"), &named("Core")).unwrap().name, "Core");
    }

    #[test]
    fn delete_needs_an_empty_department_and_never_the_last() {
        let c = db();
        let e = delete(&c, "general").unwrap_err().to_string();
        assert!(e.contains("last department"), "{e}");
        let ops = dept(&c, "Ops");
        agent(&c, "a", &ops);
        let e = delete(&c, &ops).unwrap_err().to_string();
        assert!(e.contains("1 agents"), "{e}");
        c.execute("UPDATE agents SET department_id='general'", []).unwrap();
        member(&c, "u");
        add_member(&c, &ops, "u").unwrap();
        delete(&c, &ops).unwrap();
        assert!(get(&c, &ops).unwrap().is_none());
        assert!(of_user(&c, "u").unwrap().is_empty());
    }

    #[test]
    fn merge_moves_everything() {
        let c = db();
        let (a, b) = (dept(&c, "A"), dept(&c, "B"));
        let ag = agent(&c, "a", &a);
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id) VALUES('p', 'p', 0, ?1)",
            [&a],
        )
        .unwrap();
        c.execute(
            "INSERT INTO routines(id, name, task_title, created_ms, department_id) VALUES('r', 'r', 't', 0, ?1)",
            [&a],
        )
        .unwrap();
        let task = |status: &str| {
            let n = NewTask {
                title: "t".into(),
                department_id: Some(a.clone()),
                ..Default::default()
            };
            let t = store::insert_task(&c, &n).unwrap();
            c.execute("UPDATE tasks SET status=?2 WHERE id=?1", params![t.id, status])
                .unwrap();
            t.id
        };
        let (open, done) = (task("open"), task("done"));
        for u in ["u1", "u2"] {
            member(&c, u);
            add_member(&c, &a, u).unwrap();
        }
        add_member(&c, &b, "u1").unwrap();
        assert!(merge(&c, &a, &a).is_err());
        assert!(merge(&c, &a, "nope").is_err());
        merge(&c, &a, &b).unwrap();
        assert!(get(&c, &a).unwrap().is_none());
        assert_eq!(store::get_agent(&c, &ag).unwrap().unwrap().department_id, b);
        for t in [open, done] {
            assert_eq!(store::get_task(&c, &t).unwrap().unwrap().department_id, b);
        }
        for table in ["projects", "routines"] {
            let d: String = c
                .query_row(&format!("SELECT department_id FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(d, b);
        }
        let mut members = get(&c, &b).unwrap().unwrap().members;
        members.sort();
        assert_eq!(members, ["u1", "u2"]);
    }

    #[test]
    fn lead_user_ignores_a_removed_member() {
        let c = db();
        member(&c, "u");
        let f = DepartmentFields {
            lead_user_id: Some("u".into()),
            ..Default::default()
        };
        save(&c, Some("general"), &f).unwrap();
        assert!(leads(&c, "u", "general").unwrap());
        assert_eq!(led_by(&c, "u").unwrap(), ["general"]);
        c.execute("DELETE FROM members WHERE user_id='u'", []).unwrap();
        assert_eq!(lead_user(&c, "general").unwrap(), None);
        forget_user(&c, "u").unwrap();
        assert!(get(&c, "general").unwrap().unwrap().lead_user_id.is_none());
    }

    #[test]
    fn join_default_only_for_people_without_a_department() {
        let c = db();
        let ops = dept(&c, "Ops");
        join_default(&c, "u").unwrap();
        assert_eq!(of_user(&c, "u").unwrap(), ["general"]);
        add_member(&c, &ops, "v").unwrap();
        join_default(&c, "v").unwrap();
        assert_eq!(of_user(&c, "v").unwrap(), [ops]);
    }

    #[test]
    fn reports_to_must_stay_in_the_department() {
        let c = db();
        let ops = dept(&c, "Ops");
        member(&c, "boss");
        member(&c, "outsider");
        add_member(&c, &ops, "boss").unwrap();
        let peer = agent(&c, "peer", &ops);
        agent(&c, "far", "general");
        assert!(check_reports_to(&c, &ops, None, "peer").is_ok());
        assert!(check_reports_to(&c, &ops, None, "boss").is_ok());
        let e = check_reports_to(&c, &ops, None, "far").unwrap_err();
        assert!(e.contains("Ops"), "{e}");
        assert!(check_reports_to(&c, &ops, None, "outsider").is_err());
        // The lead counts even from outside, and the lead agent itself may report anywhere.
        let lead = DepartmentFields {
            lead_user_id: Some("outsider".into()),
            ..Default::default()
        };
        save(&c, Some(&ops), &lead).unwrap();
        assert!(check_reports_to(&c, &ops, None, "outsider").is_ok());
        let lead = DepartmentFields {
            lead_agent_id: Some(peer.clone()),
            ..Default::default()
        };
        save(&c, Some(&ops), &lead).unwrap();
        assert!(check_reports_to(&c, &ops, Some(&peer), "far").is_ok());
    }
}
