# Secret grant scopes Implementation Plan

> **For agentic workers:** one subagent per task, both in the same worktree. Commit only your own paths.

**Goal:** Picking a recipient on a secret delivers it (everyone, department, agent).

**Architecture:** The `grants` table is the only source of delivery for secrets. The AGENT.md list is
synced into `agent` grants on admin saves. The UI uses the existing `/grants` routes.

**Spec:** `docs/superpowers/specs/2026-12-02-secret-grant-scopes-design.md`

## Global Constraints

- English everywhere. No new dependencies. Connector behaviour unchanged.
- Colours, fonts, radii only from CSS variables in `web/src/styles.css`.

## Contract (both tasks)

- `GET /grants` → `[{scope, scope_id, kind, name}]`, `scope` ∈ `company|department|project|agent`.
- `PUT|DELETE /grants/{scope}/{scope_id}/{kind}/{name}`; `company` uses `scope_id` = `company`.
- Secrets accept `company|department|agent`; connectors accept `department|project`.

## Task 1: backend (`crates/`, `docs/manual.md`, `docs/architecture.md`)

- [ ] Migration `037_secret_grant_scopes.sql`: rebuild `grants` with the wider CHECK, delete project secret grants.
- [ ] `grants.rs`: `add` validates scope per kind; `for_run` per the spec table; `sync_agent_list(c, agent_id, old, new)`.
- [ ] Call the sync from `save_agent` and from the admin's proposal approval, not from templates or agent-applied changes.
- [ ] `scheduler.rs`: deliver all granted secrets; one notice per run covering the three cases.
- [ ] Tests: each scope delivers/withholds (task vs chat, foreign department, personal agent); sync on admin save only; each notice case.
- [ ] Manual and architecture text.

## Task 2: web (`web/`)

- [ ] `company/Secrets.tsx`: recipients per secret, "give to…" select, placeholder `GITHUB_TOKEN`, texts.
- [ ] `AgentEditor.tsx`: access list for existing agents; the new-agent form keeps its chips.
- [ ] `company/Grants.tsx`: project shows connectors only; department text states the task-only rule.
- [ ] `company/Connectors.tsx` template: `secret:GITHUB_TOKEN`. `guide.ts` text.
- [ ] Tests for the recipient labels and the access list (pure functions in `company/model.ts`).

## Review Focus

- A personal agent must not receive `company` or `department` secrets.
- A chat must not receive department secrets.
- An agent's own list change must not create a grant.
- Deleting a secret removes all its grants; merging departments keeps them.
- A run with nothing listed and nothing missing raises no notice.
