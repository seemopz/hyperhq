//! Who may do what in a company (spec §14): roles per company plus per-project rights. Rights come
//! from roles, never from who created something (spec §18).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::audit::Who;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Viewer,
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
    Read,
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
        Role::Member => matches!(p, Permission::Read | Permission::WriteTasks),
        Role::Viewer => p == Permission::Read,
    }
}

fn right_allows(right: ProjectRight, p: Permission) -> bool {
    match right {
        ProjectRight::Manage => matches!(p, Permission::Read | Permission::WriteTasks | Permission::ManageProject),
        ProjectRight::Write => matches!(p, Permission::Read | Permission::WriteTasks),
        ProjectRight::Read => p == Permission::Read,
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
            ActorKind::ServiceKey => match p {
                Permission::Read => self.scopes.iter().any(|s| s == "read"),
                Permission::WriteTasks => self.scopes.iter().any(|s| s == "tasks:write"),
                _ => false,
            },
            // Agents act through run tokens (M3), limited to their own task there.
            ActorKind::Agent => matches!(p, Permission::Read | Permission::WriteTasks),
            ActorKind::Human => match (self.role, project_right) {
                (None, _) => false,
                (Some(Role::Admin), _) => true,
                (Some(_), Some(right)) => right_allows(right, p),
                (Some(role), None) => role_allows(role, p),
            },
        }
    }
}

pub fn member_role(c: &Connection, user_id: &str) -> anyhow::Result<Option<Role>> {
    let role: Option<String> = c
        .query_row("SELECT role FROM members WHERE user_id=?1", [user_id], |r| r.get(0))
        .optional()?;
    Ok(role.and_then(|r| serde_json::from_value(serde_json::Value::String(r)).ok()))
}

pub fn project_right(c: &Connection, user_id: &str, project_id: &str) -> anyhow::Result<Option<ProjectRight>> {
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
        let viewer = human(Some(Role::Viewer));
        assert!(viewer.can(Permission::Read, None));
        assert!(!viewer.can(Permission::WriteTasks, None));
        let member = human(Some(Role::Member));
        assert!(member.can(Permission::WriteTasks, None));
        assert!(!member.can(Permission::ManageAgents, None));
        assert!(human(Some(Role::Admin)).can(Permission::ManageCompany, None));
        assert!(!human(None).can(Permission::Read, None), "non-members see nothing");
    }

    #[test]
    fn project_right_overrides_company_role() {
        let viewer = human(Some(Role::Viewer));
        assert!(viewer.can(Permission::WriteTasks, Some(ProjectRight::Write)));
        let member = human(Some(Role::Member));
        assert!(!member.can(Permission::WriteTasks, Some(ProjectRight::Read)));
        assert!(member.can(Permission::ManageProject, Some(ProjectRight::Manage)));
        assert!(!member.can(Permission::ManageAgents, Some(ProjectRight::Manage)));
        assert!(human(Some(Role::Admin)).can(Permission::WriteTasks, Some(ProjectRight::Read)));
        assert!(!human(None).can(Permission::Read, Some(ProjectRight::Manage)));
    }

    #[test]
    fn service_key_scopes() {
        let key = Actor {
            kind: ActorKind::ServiceKey,
            id: "k".into(),
            name: "deck-sync".into(),
            role: None,
            scopes: vec!["read".into()],
        };
        assert!(key.can(Permission::Read, None));
        assert!(!key.can(Permission::WriteTasks, None));
        assert!(!key.can(Permission::ManageCompany, None));
    }
}
