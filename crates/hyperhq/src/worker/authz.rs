//! Who may do what in a company (spec §14): roles per company plus per-project rights. Rights come
//! from roles, never from who created something (spec §18). Who may *see* what is `visible`, and
//! nothing else decides it (org model spec §6).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::audit::Who;
use super::notes::Note;
use super::store::Task;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Member,
    Admin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRight {
    Read,
    Write,
    Manage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    WriteTasks,
    ManageProject,
    ManageAgents,
    ManageCompany,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    Human,
    Agent,
    ServiceKey,
    System,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::Human => "human",
            ActorKind::Agent => "agent",
            ActorKind::ServiceKey => "service_key",
            ActorKind::System => "system",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: String,
    pub name: String,
    /// Company role of a person; `None` for non-members.
    pub role: Option<Role>,
    /// Scopes of a service key.
    pub scopes: Vec<String>,
}

fn role_allows(role: Role, p: Permission) -> bool {
    match role {
        Role::Admin => true,
        Role::Member => p == Permission::WriteTasks,
    }
}

fn right_allows(right: ProjectRight, p: Permission) -> bool {
    match right {
        ProjectRight::Manage => matches!(p, Permission::WriteTasks | Permission::ManageProject),
        ProjectRight::Write => p == Permission::WriteTasks,
        ProjectRight::Read => false,
    }
}

impl Actor {
    pub fn who(&self) -> Who<'_> {
        Who {
            kind: self.kind.as_str(),
            id: &self.id,
        }
    }

    /// `project_right`: the person's right on the project the action concerns, if any. Inside a
    /// project it replaces the company role (up or down); company admins keep full rights.
    pub fn can(&self, p: Permission, project_right: Option<ProjectRight>) -> bool {
        match self.kind {
            ActorKind::System => true,
            // Which routes and scopes a key reaches is decided per route (`api::KEY_ROUTES`).
            ActorKind::ServiceKey => p == Permission::WriteTasks,
            // Agents act through run tokens (M3), limited to their own task there.
            ActorKind::Agent => p == Permission::WriteTasks,
            ActorKind::Human => match (self.role, project_right) {
                (None, _) => false,
                (Some(Role::Admin), _) => true,
                (Some(_), Some(right)) => right_allows(right, p),
                (Some(role), None) => role_allows(role, p),
            },
        }
    }
}

/// What a read is about. Each kind carries what a rule needs to place it: "restricted"
/// departments and projects (spec §6, later) are one more rule in `visible`, not new call sites.
#[derive(Debug, Clone, Copy)]
pub enum Object<'a> {
    /// Company-wide: people, mission, goals, settings, skills, templates, connectors, costs.
    Company,
    Department(&'a str),
    Project(&'a str),
    Agent(&'a str),
    /// A task and what hangs on it: comments, runs, results, approvals, plans, mail drafts.
    Task {
        department: &'a str,
        project: Option<&'a str>,
    },
    /// A document; company-wide pages have no project.
    Document {
        project: Option<&'a str>,
    },
    /// An inbox item; a shared one is addressed to nobody.
    Inbox {
        to: Option<&'a str>,
    },
    /// A chat (and its run), by the person who started it.
    Chat {
        by: &'a str,
    },
    /// A person's note (spec §9). `shared`: its author shared it with the person asking.
    Note {
        by: &'a str,
        shared: bool,
    },
}

impl<'a> Object<'a> {
    pub fn task(t: &'a Task) -> Self {
        Object::Task {
            department: &t.department_id,
            project: t.project_id.as_deref(),
        }
    }

    pub fn note(n: &'a Note) -> Self {
        Object::Note {
            by: &n.author_id,
            shared: n.shared,
        }
    }
}

/// May `actor` see `object`? The one place that decides it, for the people API, the agents' MCP
/// tools and the Nextcloud mirror. v1 is open: everyone in the company sees everything except
/// what is addressed to one person, and notes, which are their author's until shared.
pub fn visible(actor: &Actor, object: &Object) -> bool {
    let person = actor.kind == ActorKind::Human;
    if person && actor.role.is_none() {
        return false;
    }
    match *object {
        Object::Inbox { to: Some(to) } => person && actor.id == to,
        Object::Chat { by } => person && (actor.id == by || actor.role == Some(Role::Admin)),
        // No arm for admins, and none for agents: a note reaches an agent only as a task.
        Object::Note { by, shared } => person && (actor.id == by || shared),
        _ => true,
    }
}

pub fn member_role(c: &Connection, user_id: &str) -> anyhow::Result<Option<Role>> {
    let role: Option<String> = c
        .query_row("SELECT role FROM members WHERE user_id=?1", [user_id], |r| r.get(0))
        .optional()?;
    Ok(role.and_then(|r| serde_json::from_value(serde_json::Value::String(r)).ok()))
}

pub fn project_right(c: &Connection, user_id: &str, project_id: &str) -> anyhow::Result<Option<ProjectRight>> {
    // The lead of the project's department manages it (org model spec §4).
    let leads: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects p JOIN departments d ON d.id=p.department_id
                       WHERE p.id=?2 AND d.lead_user_id=?1)",
        params![user_id, project_id],
        |r| r.get(0),
    )?;
    if leads {
        return Ok(Some(ProjectRight::Manage));
    }
    let right: Option<String> = c
        .query_row(
            "SELECT right FROM project_rights WHERE user_id=?1 AND project_id=?2",
            params![user_id, project_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(right.and_then(|r| serde_json::from_value(serde_json::Value::String(r)).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn human(role: Option<Role>) -> Actor {
        Actor {
            kind: ActorKind::Human,
            id: "u".into(),
            name: "U".into(),
            role,
            scopes: vec![],
        }
    }

    #[test]
    fn roles() {
        let member = human(Some(Role::Member));
        assert!(member.can(Permission::WriteTasks, None));
        assert!(!member.can(Permission::ManageAgents, None));
        assert!(human(Some(Role::Admin)).can(Permission::ManageCompany, None));
        assert!(!human(None).can(Permission::WriteTasks, None), "non-members do nothing");
    }

    #[test]
    fn project_right_overrides_company_role() {
        let member = human(Some(Role::Member));
        assert!(!member.can(Permission::WriteTasks, Some(ProjectRight::Read)));
        assert!(member.can(Permission::ManageProject, Some(ProjectRight::Manage)));
        assert!(!member.can(Permission::ManageAgents, Some(ProjectRight::Manage)));
        assert!(human(Some(Role::Admin)).can(Permission::WriteTasks, Some(ProjectRight::Read)));
        assert!(!human(None).can(Permission::WriteTasks, Some(ProjectRight::Manage)));
    }

    #[test]
    fn service_keys_never_administer() {
        let key = Actor {
            kind: ActorKind::ServiceKey,
            id: "k".into(),
            name: "deck-sync".into(),
            role: None,
            scopes: vec![],
        };
        assert!(key.can(Permission::WriteTasks, None));
        assert!(!key.can(Permission::ManageCompany, None));
        assert!(!key.can(Permission::ManageAgents, None));
    }

    /// The table the org model spec (§6) asks for: every kind of actor against every kind of
    /// object. A new rule in `visible` changes rows here, and only here.
    #[test]
    fn visible_table() {
        let actor = |kind, id: &str, role| Actor {
            kind,
            id: id.into(),
            name: id.into(),
            role,
            scopes: vec![],
        };
        let admin = actor(ActorKind::Human, "ada", Some(Role::Admin));
        // Lead or plain member, in the department or not: the same in v1.
        let member = actor(ActorKind::Human, "mo", Some(Role::Member));
        let stranger = actor(ActorKind::Human, "sam", None);
        let agent = actor(ActorKind::Agent, "a1", None);
        let key = actor(ActorKind::ServiceKey, "k1", None);
        let system = actor(ActorKind::System, "mirror", None);

        let task = Object::Task {
            department: "ops",
            project: Some("p1"),
        };
        let open = [
            ("company", Object::Company),
            ("department", Object::Department("ops")),
            ("project", Object::Project("p1")),
            ("agent", Object::Agent("a1")),
            ("task", task),
            (
                "task without project",
                Object::Task {
                    department: "ops",
                    project: None,
                },
            ),
            ("project document", Object::Document { project: Some("p1") }),
            ("company document", Object::Document { project: None }),
            ("shared inbox item", Object::Inbox { to: None }),
        ];
        let mut rows: Vec<(&Actor, &str, Object, bool)> = Vec::new();
        for (name, o) in open {
            for a in [&admin, &member, &agent, &key, &system] {
                rows.push((a, name, o, true));
            }
            rows.push((&stranger, name, o, false));
        }
        let (mos_item, mos_chat) = (Object::Inbox { to: Some("mo") }, Object::Chat { by: "mo" });
        let (sams_item, sams_chat) = (Object::Inbox { to: Some("sam") }, Object::Chat { by: "sam" });
        rows.extend([
            (&member, "own inbox item", mos_item, true),
            (&admin, "another person's inbox item", mos_item, false),
            (&agent, "a person's inbox item", mos_item, false),
            (&key, "a person's inbox item", mos_item, false),
            (&system, "a person's inbox item", mos_item, false),
            (&stranger, "own inbox item, not in the company", sams_item, false),
            (&member, "own chat", mos_chat, true),
            (&admin, "another person's chat", mos_chat, true),
            (&member, "another person's chat", Object::Chat { by: "ada" }, false),
            (&agent, "a person's chat", mos_chat, false),
            (&key, "a person's chat", mos_chat, false),
            (&system, "a person's chat", mos_chat, false),
            (&stranger, "own chat, not in the company", sams_chat, false),
        ]);
        let note = |by, shared| Object::Note { by, shared };
        rows.extend([
            (&member, "own note", note("mo", false), true),
            (&member, "a note shared with them", note("ada", true), true),
            (&member, "another person's note", note("ada", false), false),
            (&admin, "another person's note", note("mo", false), false),
            (&admin, "a note shared with them", note("mo", true), true),
            (&stranger, "own note, not in the company", note("sam", false), false),
            (
                &stranger,
                "a note shared with them, not in the company",
                note("mo", true),
                false,
            ),
        ]);
        for a in [&agent, &key, &system] {
            rows.push((a, "a person's note", note("mo", false), false));
            rows.push((a, "a shared note", note("mo", true), false));
            // Not even one that carries their own id as its author.
            rows.push((a, "a note under their id", note(&a.id, true), false));
        }
        for (a, name, o, want) in rows {
            assert_eq!(visible(a, &o), want, "{} ({:?}) sees {name}", a.id, a.kind);
        }
    }
}
