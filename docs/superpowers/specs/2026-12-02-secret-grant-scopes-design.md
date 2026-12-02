# Grant secrets to everyone, a department or one agent

Date: 2026-12-02

## Intent

Handing out a secret should be one decision in one place: "everyone", "this department" or "this
agent". Today grants exist only for departments and projects, are made on those pages, and several
mistakes fail silently.

## Approaches

1. **Grant is permission, the agent's list is the request** (chosen). Keeps today's second gate.
2. Every agent in the granted circle receives the secret without listing it. One step less, but
   every new agent gets it and nothing guards it a second time.

## Behaviour

Two new grant scopes beside `department` and `project`:

| Scope | Who may receive | Entry in the agent's list needed |
|---|---|---|
| `company` ("everyone") | every company agent | yes |
| `department` | runs in that department (unchanged) | yes |
| `project` | runs of that project's tasks (unchanged) | yes |
| `agent` | that one agent, in tasks and chats | **no**: the grant is enough |

Both kinds (`secret`, `connector`) get both scopes. The `may_merge` lock and the HyperHQ-only
secrets rule apply as today. Only company admins grant.

Calls made by the builder (veto on review):

- **Personal agents** do not receive `company` grants. A member who chats with their agent could
  read the value out. They still get department and project grants as today, and `agent` grants.
- `agent` grants are keyed by agent id, so renaming keeps them. Agents cannot be deleted.
- Agents cannot create grants, so `propose_agent_change` is unaffected.

## UI

Secrets page: each secret shows `granted to: everyone | Ops | @atlas`, each entry removable, plus
one "grant to…" select (everyone, departments, projects, agents). The grant panels on department
and project pages stay. The connector page gets the same line.

## Fixes shipped with it

1. A listed secret that does not exist, or a `GITHUB_TOKEN` whose `GITHUB_TOKEN_NO_MERGE` is
   missing, raises an inbox notice naming the missing secret.
2. The connector JSON template and the name placeholder use `GITHUB_TOKEN`, not `github:token`.
3. Secrets page, agent editor, guide and manual say that a grant is needed.
4. Removing a connector and undoing it restores its grants.

## Non-goals

No change to how values are stored, no per-person secrets, no approval flow for grants.

## Left to the builder

Migration 037 rebuilds `grants` to widen the `scope` check. API shape follows
`/grants/{scope}/{scope_id}/{kind}/{name}` with a fixed id for `company`.
