# Archive and Delete Projects Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Company admins can archive a project, delete it and keep its contents, or delete everything.

**Architecture:** A nullable `projects.archived_ms` column drives archiving. A new module
`worker/project_removal.rs` does each delete in one SQLite transaction with every dependent table
listed explicitly, and removes files only after the commit. The UI adds one block to the project's
edit popup.

**Tech Stack:** Rust (axum, rusqlite), React + TypeScript, vitest. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-02-project-archive-delete-design.md`

## Global Constraints

- All new routes require `Permission::ManageCompany` and write an audit entry
  (`project.archive`, `project.unarchive`, `project.delete` with `{"name", "contents"}`).
- Service keys get no access: do not add the routes to the scope table in `api.rs`.
- Never touch the git remote, `projects.folder`, anything in Nextcloud, or `audit` rows.
- `runs` rows are never deleted: monthly budgets and company totals must not change.
- Done = `cargo test --workspace`, `pnpm test`, `pnpm typecheck`, `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`.
- Commits: `type(scope): what`, no Co-Authored-By. No push without asking.

## Review Focus

- A run is queued or running on a task of the project → delete answers 409, nothing changes (Task 2).
- A document title exists both in the project and company-wide → keep mode renames, no 500 (Task 2).
- A task in another project is a sub-task of, or depends on, a deleted task → it stays, link cut (Task 3).
- A gate request is pending or holds a credential → delete answers 409 (deleting the row would
  strand the secret) (Task 2).
- An archived project is mapped to a Deck board → the mirror skips it instead of failing every pass (Task 1).

## Decisions beyond the spec

- Sub-tasks of existing tasks may still be created in an archived project, so that running work can finish.
- Keep mode on a **repository** project: task folders stay on disk, and so does the bare clone in
  `repos/` (the clones borrow its objects), but later runs of those tasks no longer get it mounted:
  git in an old working copy stops working inside the sandbox. The confirm dialog says so.

---

### Task 0: Commit the popup fix

- [ ] **Step 1:** `git add web/src/styles.css && git commit -m "fix(web): lay out project setting rows horizontally"`
- [ ] **Step 2:** `git switch -c feat/project-removal`, then commit spec and plan:
  `docs(projects): design and plan for archiving and deleting`

### Task 1: Archive and unarchive (backend)

**Files:**
- Create: `crates/hyperhq/src/db/migrations/company/037_project_archive.sql`
  (`ALTER TABLE projects ADD COLUMN archived_ms INTEGER;`). Two unmerged branches also use 037:
  take the next free number at merge time.
- Modify: `db/mod.rs` (`COMPANY_MIGRATIONS`), `worker/domain.rs`, `worker/api.rs`, `worker/store.rs`,
  `worker/routines.rs`, `worker/mcp.rs` (project name lookup near line 662), `worker/nextcloud.rs`
  (`boards`, `folders`)

**Interfaces — Produces:**
- `Project.archived_ms: Option<i64>`; `GET /projects` returns archived ones too.
- `domain::set_archived(c: &Connection, id: &str, archived: bool) -> anyhow::Result<()>`
- `domain::is_archived(c: &Connection, id: &str) -> anyhow::Result<bool>`
- `POST /projects/{id}/archive` and `DELETE /projects/{id}/archive` → 204 (404 unknown).

- [ ] **Step 1: Failing test** in `api.rs` tests

```rust
#[tokio::test]
async fn an_archived_project_takes_nothing_new() {
    // project "infra" with one task `t` and one enabled routine
    assert_eq!(call(&app, "POST", &format!("/projects/{pid}/archive"), json!(null)).await.0, StatusCode::NO_CONTENT);
    // GET /projects: archived_ms is a number
    // POST /tasks {title, project_id}                      -> 400
    // PATCH /tasks/{other} {project_id: pid}               -> 400
    // POST /tasks {title, parent_task_id: t}               -> 201
    // POST /routines {.., project_id: pid}                 -> 400
    // GET /routines: the routine has enabled=false
    // PATCH /routines/{id} {enabled: true}                 -> 400
    // as a department lead (not admin): both archive routes -> 403
    // DELETE /projects/{pid}/archive -> 204; POST /tasks -> 201; routine still disabled
}
```

Plus in `nextcloud.rs` tests: `boards()` and `folders()` omit an archived project.

- [ ] **Step 2:** `cargo test -p hyperhq archived` → FAIL (404 on the route).
- [ ] **Step 3: Implement.** Refuse new work where it is written, so every caller is covered:
  `store::insert_task` (unless `parent_task_id` belongs to the same project), the project change in
  `update_task_as`, routine create/update. `set_archived(true)` also sets `enabled=0` on the
  project's routines. Error text: `the project is archived`. Check that routine fire, webhook and
  notes-to-task paths surface the error instead of panicking.
- [ ] **Step 4:** `cargo test --workspace` → PASS.
- [ ] **Step 5:** commit `feat(projects): archive and unarchive projects`

### Task 2: Delete, keeping the contents

**Files:**
- Create: `worker/project_removal.rs` (+ `mod` line in `worker/mod.rs`)
- Modify: `worker/api.rs` (route `delete` on `/projects/{id}`)

**Interfaces — Produces:**
- `pub enum Contents { Keep, Delete }` (serde lowercase)
- `pub fn remove(c: &mut Connection, id: &str, contents: Contents, who: Who) -> Result<Leftovers, Refused>`
- `pub struct Leftovers { pub task_ids: Vec<String> }` (files to clean after commit)
- `DELETE /projects/{id}?contents=keep|delete` → 204; 400 without `contents`; 404; 409 when refused.

**Rows removed in both modes:** `projects`, `project_rights`, `settings` (`project_id`), `budgets`
and `grants` (`scope='project'`), `note_shares` (`kind='project'`), Deck and folder mappings (via
`nextcloud::set_board(c, id, None)` and `set_folder(c, Some(id), None)`).

**Keep mode:** `tasks.project_id`, `documents.project_id`, `routines.project_id` → NULL; those
routines `enabled=0`; `doc_files` rows of the moved documents removed; a colliding title becomes
`<title> (<project name>)`, then `… 2`, `… 3`. After commit, move `projects/<id>/results/*` to
`projects/_none/results/` so `artifacts::results_dir` still finds them.

- [ ] **Step 1: Failing tests** in `project_removal.rs`, with a helper `seeded()` that creates one
  project with at least one row in **every** table named in this plan.

```rust
#[test]
fn keeping_contents_moves_them_to_the_company() {
    // tasks, comments, documents, routines survive with project_id NULL; routine disabled
    // "Runbook" (also company-wide) is now "Runbook (infra)"
    // no row in projects/project_rights/settings/budgets/grants/note_shares/deck_boards/nextcloud_folders has the id
    // PRAGMA foreign_key_check returns no rows
    // usage totals equal the totals before
}
#[test]
fn a_busy_project_is_not_removed() {
    // queued run -> Err; running run -> Err; pending gate request -> Err; counts unchanged
}
```

- [ ] **Step 2:** `cargo test -p hyperhq project_removal` → FAIL (module missing).
- [ ] **Step 3: Implement** `remove` for `Contents::Keep` plus the route; one transaction, audit
  entry inside it. `Contents::Delete` returns a refusal until Task 3.
- [ ] **Step 4:** `cargo test -p hyperhq project_removal` → PASS. Add an `api.rs` test: department
  lead → 403, missing `contents` → 400.
- [ ] **Step 5:** commit `feat(projects): delete a project and keep its contents`

### Task 3: Delete everything

**Files:** Modify `worker/project_removal.rs`, `worker/api.rs`

**Consumes:** `remove`, `Leftovers`, `seeded()` from Task 2.

**Tasks of the project** (set `T`):
- delete: `comments`, `run_events` (of their runs), `inbox` (by `task_id` or `run_id`),
  `notifications`, `approvals`, `plans`, `mails`, `gate_requests`, `deck_cards`, `task_documents`,
  `task_deps` (either side), then `tasks` (`task_hosts`, `task_runners` cascade)
- set NULL: `chats.task_id`, `notes.task_id`, `proposals.task_id`, `tasks.parent_task_id` pointing
  into `T`
- `runs`: keep; set NULL `task_id`, `report`, `agent_report`, `outcome_detail`, `token_hash`,
  `session_id`, `resumed_from`

**Documents of the project:** `document_comments`, `document_revisions`, `task_documents`,
`doc_files`, `documents`. **Routines of the project:** `tasks.routine_id` → NULL elsewhere, then delete.

**Files after commit** (failures are logged, never an error): `tasks/<task>`, `staging/<task>`,
`projects/<id>`, `repos/<id>.git`.

- [ ] **Step 1: Failing test**

```rust
#[test]
fn deleting_everything_leaves_only_bare_runs() {
    // no task, comment, document, routine of the project; run_events/inbox/notifications for them are empty
    // the runs rows remain with task_id NULL and unchanged tokens and cost_usd
    // company and department totals equal the totals before
    // a task of another project that was a sub-task and a dependency still exists, links gone
    // search finds none of the deleted titles
    // PRAGMA foreign_key_check returns no rows
}
```

Plus an `api.rs` test: after the call, `tasks/<id>` on disk is gone and a project `folder` with a
file in it is untouched.

- [ ] **Step 2:** `cargo test -p hyperhq deleting_everything` → FAIL.
- [ ] **Step 3: Implement.** Children before parents; `tasks.parent_task_id` is self-referencing, so
  null it for `T` too before deleting. Grep for readers that assume a `kind='task'` run has a task.
- [ ] **Step 4:** `cargo test --workspace` → PASS.
- [ ] **Step 5:** commit `feat(projects): delete a project with all its contents`

### Task 4: UI

**Files:**
- Modify: `web/src/api.ts` (`archived_ms: number | null`), `web/src/views/company/Basics.tsx`,
  `web/src/views/NewTask.tsx`, `Task.tsx`, `Notes.tsx`, `Departments.tsx` (add-picker),
  `Docs.tsx` (new-document picker), `company/Routines.tsx`, `company/Integrations.tsx`,
  `docs/manual.md` (§Projects)
- Test: `web/src/views/Company.test.ts`

**Interfaces — Produces:** `activeProjects(list: Project[], keep?: string | null): Project[]` in
`company/model.ts`: unarchived ones, plus `keep` so an existing value still shows its name.
Filters and name lookups (Board, Costs, Audit, Docs list) keep all projects.

- [ ] **Step 1: Failing tests**

```ts
it("offers archived projects in no picker, except the one already set", () => {
  const list = [project("a"), project("b", 1)];
  expect(activeProjects(list).map((p) => p.id)).toEqual(["a"]);
  expect(activeProjects(list, "b").map((p) => p.id)).toEqual(["a", "b"]);
});
it("hides archived projects until asked", () => { /* render Projects: "b" absent, "Show archived (1)" present */ });
```

- [ ] **Step 2:** `cd web && pnpm test` → FAIL.
- [ ] **Step 3: Implement.** Projects list: checkbox `Show archived (n)`; archived rows carry a chip
  `archived`. Edit popup, last block `Remove project` (admins only):
  - `Archive` / `Unarchive`: "Hides the project and pauses its routines. Can be undone."
  - `Delete, keep contents`: "Tasks and documents stay without a project and may become visible to
    more people. Routines are paused." For a repository project add: "Old working copies lose git."
  - `Delete everything` (`variant="danger"`): "Removes its tasks, documents, run protocols and task
    files. Cost figures stay. Cannot be undone."
  - Both deletes open an input "Type the project name to confirm"; the button stays disabled until it
    matches exactly. A 409 shows in `ErrorLine`.
- [ ] **Step 4:** `pnpm test && pnpm typecheck && pnpm build` → PASS.
- [ ] **Step 5:** commit `feat(web): archive and delete projects`

### Task 5: Verify in the running app

- [ ] **Step 1:** All commands from Global Constraints pass.
- [ ] **Step 2:** Start an isolated dev stack (own `HYPERHQ_DEV_DIR` and `HYPERHQ_DEV_PORT`; other
  sessions use the defaults). Archive, unarchive, delete-keep and delete-everything once each on a
  project with a task; check Board, Docs, Costs afterwards and the browser console for errors.
