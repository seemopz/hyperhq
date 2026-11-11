# Org model step 4: grants, department budgets, run limit, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A run receives only the secrets and connectors that an admin granted to the task's department or project. Departments get a monthly token budget and a limit on concurrent runs, and Costs shows usage by department.

**Architecture:** A new table `grants` and module `worker/grants.rs` hold what a department or project may use. Every run stores its department when it starts (`runs.department_id`); grants, the department budget and the run limit all read it from there, so no function signature in the run path changes. `secrets::materialize` and `connectors::for_run` take the granted set and skip the rest. The department budget is a new scope in `budgets`; the run limit is a column on `departments`.

**Tech Stack:** Rust (axum, rusqlite), React + TypeScript (vitest).

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` (§7, §8, calls 7, 8, 15, order of work step 4). The central `visible` check, MCP reads and notes are steps 5 and 6 and not part of this plan.

## Global Constraints
- No compatibility with existing data, URLs or APIs. Existing migrations are edited; no new migration file.
- Code, comments, commits and docs are in English. Commits follow `type(scope): what`.
- Done = `cargo test --workspace`, `(cd web && pnpm test && pnpm typecheck)`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Colours, fonts and radii only through the CSS variables in `web/src/styles.css`.
- Do not edit `run/sandbox.rs`, the setup wizard, the systemd units, `crates/fake-claude/fixtures/` or the spec.

## Decisions (the spec leaves these to the builder, or the code forces them)
1. **A run's department** is its task's department when it starts; a chat has no task and uses the agent's department. `store::mark_running` and the chat's run insert write `runs.department_id`. The column has no foreign key: a deleted department leaves its cost history behind, a merged one takes its runs along.
2. **Grants are one table** `grants(scope, scope_id, kind, name)` with scope `department | project` and kind `secret | connector`. Only existing secrets and connectors can be granted, never a worker-only secret. Deleting a secret or connector deletes its grants, so a later one of the same name starts ungranted.
3. **Secrets of a run:** the agent's `secrets:` list ∩ (department ∪ project secret grants). The CLI credential (`ENV_SECRETS`) and the fallback API key are HyperHQ's own and need no grant. A secret without a grant is skipped and logged like a missing one.
4. **Connectors of a run:** the agent's `connectors:` list ∩ (department ∪ project connector grants ∪ the project's own `connectors`), plus the project's `connectors` (additive as today). For personal agents the project's own list neither adds nor grants anything, as today. An agent connector without a grant is reported in the existing `connector_missing` inbox card.
5. **"A connector carries its secrets"** means: a granted connector resolves its `secret:NAME` values without a secret grant. It does not make those secrets available as files through the agent's `secrets:` list; that needs a secret grant. The grant UI names the secrets next to each connector.
6. **Who:** admins grant and revoke, set department budgets and the run limit. Everyone reads the grant list (names only), as everyone reads the department page.
7. **Department budget:** scope `department` in `budgets`, set through the existing `PUT|DELETE /budgets/{scope}/{id}`. Spent = tokens of runs with that `department_id` in the month, chats included. It joins agent, project and company in `usage::limits_for`; budgets are independent and need not add up.
8. **Run limit:** `departments.run_limit` (NULL = unlimited), set with `PATCH /departments/{id}` (`run_limit`, 0 clears, admins only). It counts running task runs of the department; chats have their own pool and are not limited by it. A run over the limit stays queued.
9. **Merge and delete:** merging moves the grants and the runs to the target and drops the source's budget; deleting drops the department's grants and budget.

## Review Focus
1. **No grant, no secret.** An agent that lists a secret gets it only with a grant on the task's department or project; a grant on another department does nothing; worker-only secrets cannot be granted. Task 1.
2. **Cross-department work** counts against the task's department, not the agent's (budget, limit, grants). Tasks 1 and 2.
3. **The run limit never deadlocks:** a full department leaves other departments' runs starting, and its own next run starts when one ends. Task 2.

---

### Task 1: Grants

**Files:**
- Modify: `db/migrations/company/001_init.sql` (`runs.department_id`, `departments.run_limit`), `008_usage.sql` (scope `department`), `018_connectors.sql` (table `grants`)
- Create: `worker/grants.rs`
- Modify: `worker/mod.rs`, `worker/store.rs` (`mark_running`), `worker/chat.rs` (run insert), `worker/secrets.rs` (`materialize`, `delete`), `worker/connectors.rs` (`for_run`, `delete`), `worker/scheduler.rs` (`process_setup`, `write_mcp_config`), `worker/departments.rs` (`merge`, `delete`), `worker/api.rs` (routes)

**Interfaces (produced):**
```sql
CREATE TABLE grants (
    scope TEXT NOT NULL CHECK (scope IN ('department', 'project')), scope_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('secret', 'connector')), name TEXT NOT NULL,
    PRIMARY KEY (scope, scope_id, kind, name));
```
```rust
// worker/grants.rs
pub struct Grant { pub scope: String, pub scope_id: String, pub kind: String, pub name: String }
pub fn list(c) -> Result<Vec<Grant>>;
pub fn add(c, g: &Grant) -> Result<()>;      // validates scope, kind and that the thing exists
pub fn remove(c, g: &Grant) -> Result<bool>;
pub struct Granted { pub secrets: HashSet<String>, pub connectors: HashSet<String> }
pub fn for_run(c, run_id) -> Result<Granted>; // department ∪ project grants ∪ the project's connectors
// secrets::materialize(vault, c, names, granted: &HashSet<String>, dir, who, may_merge)
// connectors::for_run(c, agent_id, agent, granted: &HashSet<String>, task_id) -> (names, not_granted)
```
- Routes: `GET /grants` → `[Grant]`; `PUT|DELETE /grants/{scope}/{scope_id}/{kind}/{name}` (admins), audit `grant.add` / `grant.remove`.

- [ ] **Step 1: Failing tests.** `grants.rs`: `a_run_gets_department_and_project_grants` (task in `ops` with a project: department grant, project grant and project connector are in; a grant on another department is not; a chat run uses the agent's department), `only_existing_things_are_granted` (unknown secret, worker-only secret, unknown scope → error), `merge_moves_grants_and_delete_drops_them`. `secrets.rs`: extend `materialize_writes_only_listed_secrets` (listed but not granted → missing, the CLI credential needs no grant). `connectors.rs`: extend the `for_run` test (agent connector without grant is dropped and named; project connectors stay). `api.rs`: `grants_are_admin_only`.
- [ ] **Step 2: Run** `cargo test -p hyperhq --lib` → FAIL. **Step 3: Implement.** **Step 4:** adapt tests that rely on ungranted secrets or connectors.
- [ ] **Step 5: Run** `cargo test --workspace`, fmt, clippy → PASS. Commit `feat(worker): grants for secrets and connectors`.

### Task 2: Department budget, run limit, costs by department

**Files:**
- Modify: `worker/usage.rs` (`limits_for`, `spent`, `describe`, `report`), `worker/api.rs` (`set_budget`, `update_department`), `worker/departments.rs` (`Department.run_limit`, `DepartmentFields.run_limit`), `worker/store.rs` (`department_full`), `worker/scheduler.rs` (`tick`)

**Interfaces:**
- `PUT /budgets/department/{id}`; `GET /usage` gains `departments: [Usage]` and department entries in `budgets`.
- `Department` JSON gains `run_limit: number | null`; `PATCH /departments/{id}` accepts `run_limit`.
- `pub fn department_full(c, run_id) -> Result<bool>`: the queued run's task department has `run_limit` task runs running.

- [ ] **Step 1: Failing tests.** `usage.rs`: `department_budget_counts_the_tasks_department` (agent of `dev` on a task of `ops`: the `ops` budget fills and stops it, `dev`'s does not; the report lists both departments). `scheduler.rs`: `a_full_department_waits_while_others_run` (limit 1, two queued runs in `ops`, one in `general` → the second `ops` run stays queued, the `general` run starts). `api.rs`: extend `budgets_and_usage_api` (department scope, unknown department → 404) and `departments_crud_and_members` (member/lead cannot set `run_limit`).
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** the Rust Done list → PASS. Commit `feat(worker): department budgets and a per-department run limit`.

### Task 3: Web

**Files:**
- Create: `web/src/views/company/Grants.tsx`
- Modify: `web/src/api.ts` (`Department.run_limit`), `views/company/model.ts` (`Grant`, `grantsOf`), `views/Departments.tsx` (grants pane, budget and run limit), `views/company/Basics.tsx` (grants in the project popup), `views/Costs.tsx` (by department, department budgets), `views/Company.test.ts`

**Interfaces:**
- `model.ts`: `export interface Grant { scope: string; scope_id: string; kind: string; name: string }` and `export const grantsOf: (grants: Grant[], scope: string, id: string, kind: string) => string[]` (the names granted to that scope).
- `<Grants scope="department" | "project" id={…} />`: granted secrets and connectors with Remove, and for admins two "grant…" selects; each connector names the secrets it brings (`connectorSecrets`).

- [ ] **Step 1: Failing test** for `grantsOf` in `Company.test.ts`. **Step 2: Implement.** **Step 3: Run** `(cd web && pnpm test && pnpm typecheck)` → PASS. Commit `feat(web): grants, department budgets and run limit`.

### Task 4: Docs

**Files:** `docs/manual.md` (grants on the department and project, department budget, run limit, costs by department), `docs/architecture.md` (table `grants`, `runs.department_id`, routes, how a run's secrets and connectors are picked, scheduler limit), `ops/README.md` (after install: grant secrets and connectors, or agents get none).

- [ ] **Step 1: Update** the three files. **Step 2: Run** the full Done list. **Step 3: Commit** `docs: grants, department budgets and run limit`.
