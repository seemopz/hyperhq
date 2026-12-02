# Grant secrets to everyone, a department or an agent

Date: 2026-12-02

## Intent

An admin picks on the secret who gets it. That is the whole step. The agent's page shows every
secret the agent can reach and under which condition.

## Approaches

1. The agent must also list the secret (grant is only a permission). Rejected by the owner: two steps.
2. **The grant delivers** (chosen). Picking a recipient is enough.

## Behaviour

| Recipient (`scope`, `scope_id`) | Who gets it | When |
|---|---|---|
| everyone (`company`, `company`) | every company agent | tasks and chats |
| department (`department`, id) | agents of that department | only tasks of that department, not chats |
| agent (`agent`, agent id) | that agent | tasks and chats |

- Recipients combine. Project grants for **secrets** are removed; the migration deletes existing ones.
- Personal agents get only `agent` grants.
- An agent of another department working on a department's task does not get its secrets.
- `may_merge` swap and HyperHQ-only secrets: unchanged.
- **Connectors are unchanged**: department or project grant plus the agent's list.

## AGENT.md `secrets:`

The list no longer delivers anything by itself. When someone with `ManageCompany` saves an agent
(editor, AGENT.md, restore, approving a proposal), names added to the list become `agent` grants and
names removed from it lose theirs. Names that cannot be granted (missing, HyperHQ-only) are skipped
and the save still succeeds. Lists written by anyone else, by agents or from templates grant nothing:
they show as "listed, not granted". The migration creates no grants from lists.

Approving a proposal grants only the secrets the approver was shown (the Inbox names them, the
decision sends them back). A proposal whose target got a newer revision since it was filed can only be
rejected, so an old one cannot restore a removed secret or right.

Removing an `agent` grant (DELETE) also removes the name from that agent's list (new revision, same
transaction), so a removal does not keep raising notices.

## Notices

A run raises `secret_not_granted` when a listed secret has no grant that reaches this agent under
**any** condition (so a department secret raises nothing in a chat), when a listed secret does not
exist, or when `GITHUB_TOKEN` should be delivered but `GITHUB_TOKEN_NO_MERGE` is missing for an agent
without `may_merge`. The message names the case. Repeats do not pile up one notice per task.

## UI

- Secrets page: per secret its recipients (removable) and a "give to…" select.
- Agent editor (existing agent): access list with the condition per secret; add or remove direct ones.
- Department page: secrets granted to the department. Project dialog: connectors only.
- Connector template and name placeholder use `GITHUB_TOKEN`.

## Non-goals

No change to value storage, no per-person secrets, no approval flow, no connector rework.
