# Org model step 3: departments, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A company has departments. Every agent, project, routine and task belongs to one; people join one or more. Work is handed between departments through their inboxes, routines live on the department page, and approval cards ask the department lead first.

**Architecture:** Departments are rows in the one `company.db` (spec §11). A new module `worker/departments.rs` owns the two tables and the default-department rule; `agents`, `projects`, `routines` and `tasks` get a required `department_id`. A department's inbox is the set of its tasks with `triage = 1`. Approval routing changes only who is *notified* (`worker/notify.rs`), not who may decide. The web UI gets `#/team/departments[/<id>]`, and Routines move from Admin to the department page.

**Tech Stack:** Rust (axum, rusqlite), React + TypeScript (vitest).

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` (§4, §5, §10, §12, order of work step 3). Grants, department budgets, the run limit, costs by department, `runs.department_id`, the central `visible` check and notes are steps 4–6 and not part of this plan.

## Global Constraints
- No compatibility with existing data, URLs or APIs (owner, 2026-11-10). Existing migrations are edited; no new migration file.
- Code, comments, commits and docs are in English. Commits follow `type(scope): what`.
- Done = `cargo test --workspace`, `(cd web && pnpm test && pnpm typecheck)`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Colours, fonts and radii only through the CSS variables in `web/src/styles.css`.
- Do not edit `crates/fake-claude/fixtures/`, `target/`, `web/dist/`, `web/node_modules/` or the spec.
- Merging or moving is a plain `UPDATE` (spec anti-goal): no code path copies rows between departments.

## Decisions (the spec leaves these to the builder, or the code forces them)
1. **"General" comes from the schema, not from `company-add`.** `company-add` runs as the front's OS user and cannot write `company.db` (owned by `hq-<slug>`). `001_init.sql` seeds the department `general` / "General". The Owner becomes its lead when they are added: `member_add` (the CLI the setup wizard calls right after `company-add`) makes the first admin the lead of a lead-less oldest department.
2. **Default department** (`departments::default_for`): the project's department; else the creator's (an agent's own, a person's first joined); else the oldest department. Used for tasks, agents, projects and routines created without one.
3. **Every person is in at least one department.** Adding a member (`member_add`, `PUT /members/{id}`, LDAP sync) puts them into the oldest department if they have none. Removing a member removes their memberships and their lead role.
4. **Membership is its own table** (`department_members`); the lead is two nullable columns on `departments` (`lead_user_id`, `lead_agent_id`, at most one set). A lead need not be a member.
5. **The department inbox is `tasks.triage = 1`.** Handover sets it; so does creating an unassigned task that *names* a department (`department_id` in the request) the creator does not belong to. A task whose department is only derived (from its project or its creator) is never untriaged. Giving the task an assignee clears it. No separate inbox table.
6. **Who hears of a new untriaged card:** a human lead gets a personal inbox card (`handover`); an agent lead is woken on the task (run trigger `triage`); with no lead the card is shared (`handover`, admins are notified).
7. **Agent leads** get two MCP tools, `list_inbox` and `triage`. Both refuse callers that are not the lead agent of the task's department, and `triage` refuses tasks with `triage = 0`.
8. **Agent handover** is `create_subtask` / a `propose_plan` step with `department`. With `plan_approval` on for the task's project, `create_subtask` with a foreign `department` is refused for every agent (not only managers) and points to `propose_plan`.
9. **Approval routing** (kinds `approval`, `plan`, `mail`): notified are the human lead of the task's department and, as today, the task's human creator. Admins are notified at once only when the department has no human lead, otherwise after 24 h (`inbox.escalated`). The shared inbox card and who may decide are unchanged. All other kinds keep today's recipients.
10. **Review before delivery** asks the human lead of the task's department, else the admins (replaces `members.reports_to`). The 24 h rule applies to it too.
11. **Lead rights:** a human lead has `manage` on the department's projects (`authz::project_right`), may edit the department's routines, name, description and members. Creating, deleting and merging departments, setting the lead, moving agents and moving projects need an admin.
12. **Agents' department is a column, not AGENT.md front matter**, so moving is one update and templates stay untouched. A new agent starts in its creator's first department (for a personal agent that is its owner's, the spec's default); `PATCH /agents/{id}` with `department_id` moves it, which admins may do for any agent and an owner for their personal agent among their own departments. The create dialogs got no department field: picking it is one select on the agent's page. `reports_to` must name someone in the agent's department or its lead; a lead agent may report to anyone. Checked on save and on move.
13. **Merge** moves agents, projects, routines, members and *all* tasks (the department stops existing, so finished tasks follow) and deletes the source. **Delete** works only on an empty department and never on the last one.
14. **Project move** takes the project's open tasks along; `done` and `cancelled` tasks keep their department (spec §4).
15. **Views:** Inbox and Board show the person's departments (member or lead) by default, with an "all departments" toggle; a person in no department sees all. Keys: Inbox 1, Board 2, Projects 3, Docs 4, Departments 5, Agents 6, People 7, Mission & goals 8, Costs 9; Admin items lose their number.

16. **Found in review, built:** a routine's project and agent need the rights of whoever sets them (a lead is an ordinary member elsewhere); handover is one transaction inside `update_task_as` (`TaskUpdate.handover`, not settable over HTTP); `PATCH /tasks/{id}` refuses a project of another department; an agent leads at most one department; a finished task leaves the inbox; merging re-announces the moved inbox cards to the new lead; a `triage` run does not start once the task was taken; personal inbox items are never hidden by the department filter. `GET /departments/{id}` was dropped (the UI uses the list).
17. **Known limit:** changing a department's lead does not re-announce the cards already in its inbox; they stay visible on the department page and in the Inbox of its people.

## Review Focus
1. **Deleting or merging a department that still holds something.** Delete with agents, projects, routines or tasks → 400 naming what is left; delete of the last department → 400; merge into itself or into an unknown department → 400. No row may point at a missing department afterwards. Task 1.
2. **Handover edge cases.** To the task's own or an unknown department → 400; of a `done`/`cancelled` task → 400; a running run of the old assignee is stopped (reuses the reassign path). Task 2.
3. **A department without a human lead** (none, an agent, or a lead removed from the company): approval notifications reach the admins at once, so no card waits unasked. Task 3.
4. **A person in no department** (e.g. removed from their last one): Inbox and Board show everything, and their new tasks go to the oldest department. Tasks 1 and 4.
5. **An agent that is not the lead** calling `list_inbox` / `triage`, or a lead triaging another department's task or an already assigned one → `not allowed`. Task 2.

---

### Task 1: Schema, departments module, CRUD API

**Files:**
- Modify: `crates/hyperhq/src/db/migrations/company/001_init.sql` (tables `departments`, `department_members` first, seed row; `agents.department_id`, `tasks.department_id`, `tasks.triage`, `inbox.escalated`), `002_domain.sql` (`projects.department_id`), `009_routines.sql` (`routines.department_id`)
- Create: `crates/hyperhq/src/worker/departments.rs`
- Modify: `worker/mod.rs`, `worker/store.rs` (`Agent`, `Task`, `NewTask`, `insert_task`, `TASK_COLS`), `worker/agents.rs` (`save`, reports_to rule), `worker/domain.rs` (`Project`, `ProjectFields`), `worker/routines.rs` (`Routine`, `RoutineFields`, `fire`), `worker/authz.rs` (`project_right`), `worker/api.rs` (routes, `/me`, members, agents, projects, routines), `setup.rs` (`member_add`), `worker/notify.rs` (raw task insert in tests)

**Interfaces (produced):**
```sql
CREATE TABLE departments (
    id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, description TEXT NOT NULL DEFAULT '',
    lead_user_id TEXT, lead_agent_id TEXT, created_ms INTEGER NOT NULL,
    CHECK (lead_user_id IS NULL OR lead_agent_id IS NULL));
INSERT INTO departments(id, name, created_ms) VALUES('general', 'General', 0);
CREATE TABLE department_members (
    department_id TEXT NOT NULL REFERENCES departments(id), user_id TEXT NOT NULL,
    joined_ms INTEGER NOT NULL, PRIMARY KEY (department_id, user_id));
-- agents, projects, routines, tasks: department_id TEXT NOT NULL REFERENCES departments(id)
-- tasks: triage INTEGER NOT NULL DEFAULT 0;  inbox: escalated INTEGER NOT NULL DEFAULT 0
```
```rust
// worker/departments.rs
pub struct Department { pub id: String, pub name: String, pub description: String, pub lead_user_id: Option<String>,
                        pub lead_agent_id: Option<String>, pub members: Vec<String>, pub created_ms: i64 }
pub struct DepartmentFields { pub name: Option<String>, pub description: Option<String>,
                              pub lead_user_id: Option<String>, pub lead_agent_id: Option<String> } // "" clears a lead
pub fn list(c) -> Result<Vec<Department>>;            pub fn get(c, id) -> Result<Option<Department>>;
pub fn save(c, id: Option<&str>, f: &DepartmentFields) -> Result<Department>;
pub fn delete(c, id) -> Result<()>;                   pub fn merge(c, from, into) -> Result<()>;
pub fn first(c) -> Result<String>;                    // oldest department
pub fn of_user(c, user) -> Result<Vec<String>>;       // by joined_ms
pub fn default_for(c, project: Option<&str>, creator: &Who) -> Result<String>;
pub fn join_default(c, user) -> Result<()>;           // oldest department, only if in none
pub fn lead_user(c, department) -> Result<Option<String>>;  // a human lead who is still a member of the company
pub fn leads(c, user, department) -> Result<bool>;
pub fn forget_user(c, user) -> Result<()>;            // memberships and lead roles
```
- `Agent`, `Project`, `Routine`, `Task` JSON gain `department_id`; `Task` also `triage: bool`. `NewTask`, `ProjectFields`, `RoutineFields` gain `department_id: Option<String>`.
- Routes: `GET|POST /departments`, `GET|PATCH|DELETE /departments/{id}`, `PUT|DELETE /departments/{id}/members/{user_id}`, `POST /departments/{id}/merge` body `{"into": id}`. `GET /me` adds `departments: [id]` (member of) and `leads: [id]`.
- `PATCH /agents/{id}` accepts `department_id` (decision 12).

- [ ] **Step 1: Failing unit tests** in `departments.rs`:
  - `general_exists_and_is_the_default`: fresh DB → `first` is `"general"`; `default_for(None, system)` is `"general"`.
  - `default_follows_project_then_creator`: project in `ops` → `ops`; no project, person in `[dev, ops]` → `dev`; agent of `ops` → `ops`.
  - `one_lead_person_or_agent`: setting `lead_agent_id` clears `lead_user_id` and the other way round; an unknown member or agent is an error.
  - `delete_needs_an_empty_department_and_never_the_last`: errors contain `"agents"` / `"last department"`.
  - `merge_moves_everything`: after `merge(a, b)` agents, projects, routines, tasks (also done ones) and members of `a` are in `b`, `a` is gone; `merge(a, a)` and `merge(a, "nope")` are errors.
  - `lead_user_ignores_a_removed_member`.
- [ ] **Step 2: Run** `cargo test -p hyperhq --lib worker::departments` → FAIL (module missing).
- [ ] **Step 3: Implement** the schema edits and the module. `insert_task`, `agents::save` (new agents), `insert_project` and `routines::save` (new routines) store the given `department_id` or `default_for`. `routines::fire` passes the routine's department; a project on the routine still wins (decision 2).
- [ ] **Step 4: Rights and members.**
  - `authz::project_right`: the lead of the project's department gets `Manage`, whatever `project_rights` says.
  - `member_add`, `PUT /members/{id}`, member sync: `join_default`; removing a member: `forget_user`. `member_add` with role `admin` makes them lead of the oldest department if it has none.
  - `agents::save`: reports_to rule of decision 12. Test `reports_to_must_stay_in_the_department` (same department ok, the department's lead ok, a lead agent may report anywhere, otherwise an error naming the department).
  - Routines: create/update/delete allowed for admins and the human lead of the routine's department. Test `a_lead_edits_only_their_departments_routines`.
- [ ] **Step 5: API tests** (in `api.rs` tests): `departments_crud_and_members` (member gets 403 on create; admin creates; lead renames; member list round-trips), `me_lists_departments`, `moving_an_agent_checks_reports_to`, `first_admin_leads_general` (in `setup.rs`).
- [ ] **Step 6: Run** `cargo test --workspace`, fmt, clippy → PASS. Commit `feat(worker): departments with members, leads and a default for everything`.

### Task 2: Handover, department inbox, project move, agent leads

**Files:**
- Modify: `worker/api.rs` (`create_task_as`, `update_task_as`, new `handover_task`, `update_project`, `decide_plan`), `worker/mcp.rs` (`tools`, `dispatch`, `create_subtask`, `propose_plan`), `worker/scheduler.rs` (`not_runnable`, `requeue_trigger`), `run/briefing.rs` (`trigger_note`), `worker/store.rs`

**Interfaces:**
- Consumes: `departments::{default_for, of_user, leads, lead_user, get}`.
- Produces:
  - `POST /tasks/{id}/handover` body `{"department_id": id}` → the task: department = target, both assignees cleared, project cleared when it belongs to another department than the target, `triage = 1`, system comment `"Handed over from <A> to <B> by <who>."`, audit `task.handover`.
  - `pub(crate) async fn handover_as(st: &WorkerState, actor: Actor, id: String, department: String) -> ApiResult<store::Task>`.
  - `fn announce_triage(tx, st-free) -> Option<String>`: writes the card of decision 6 and returns the lead agent to wake (trigger `triage`), called by handover and by `create_task_as`.
  - `create_task_as`: explicit `department_id` is honoured; a project of another department is dropped; `triage = 1` when the task has no assignee and the creator does not belong to (or lead) the department.
  - `update_task_as`: a new assignee sets `triage = 0` and resolves open `handover` cards of the task.
  - `PATCH /projects/{id}` with `department_id` (admins): moves the project and its tasks whose status is not `done`/`cancelled`.
  - MCP: `create_subtask` and `propose_plan` steps accept `department` (name). New tools `list_inbox` (no args → `[{task_id, title, from}]` of the caller's department) and `triage` (`task_id`, `assignee` or `person`, optional `project` name).
  - Scheduler: trigger `triage` may run on a task the agent is not assigned to, and keeps its trigger on retry. `trigger_note("triage", _)` tells the lead to assign the task with `triage` and not to do the work itself.

- [ ] **Step 1: Failing tests.**
  - `api.rs`: `handover_moves_the_task_into_the_other_inbox` (fields above; human lead of the target has an open `handover` inbox item; with no lead the item is shared), `handover_refuses_same_unknown_and_finished` (400 ×3), `assigning_triages` (PATCH assignee → `triage` false, card resolved), `a_task_for_a_foreign_department_lands_untriaged` and `own_department_is_not_triaged`, `moving_a_project_takes_open_tasks_along` (done task stays).
  - `mcp.rs`: `only_the_lead_agent_triages` (non-lead → Forbidden; lead on another department's task → Forbidden; lead on an assigned task → Forbidden; lead assigns → assignee set, wake enqueued), `agent_handover_is_a_subtask` (child in the target department, untriaged, parent unchanged), `agent_handover_needs_a_plan_when_plan_approval_is_on` (BadRequest mentioning `propose_plan`; the approved plan step creates the child in the target department).
  - `scheduler.rs`: extend the `not_runnable` test: `triage` on an unassigned open task → runnable.
- [ ] **Step 2: Run** `cargo test -p hyperhq --lib` → FAIL.
- [ ] **Step 3: Implement.** `handover_as` validates, clears assignee and project through `update_task_as` (so a running run is stopped as on any reassignment), then moves and announces in one transaction. An agent lead is woken with `st.sched.enqueue(lead, task, "triage")`.
- [ ] **Step 4: Run** `cargo test --workspace`, fmt, clippy → PASS. Commit `feat(worker): hand tasks over to a department's inbox`.

### Task 3: Approvals ask the department lead first

**Files:**
- Modify: `worker/notify.rs` (`queue`, new `escalate`), `worker/domain.rs` (`delivery_approvers`), `worker/api.rs` (callers in `create_task_as`, `release_task`), `worker/scheduler.rs` (`run_loop` calls `escalate` next to `send_reminders`)

**Interfaces:**
- `pub fn delivery_approvers(c, task_id: &str) -> Result<Vec<String>>`: the human lead of the task's department, else the admins.
- `notify::queue(c, None, kind, task, msg)` recipients for `approval | plan | mail`: human lead of the task's department ∪ the task's human creator ∪ (admins, only if there is no human lead). Other kinds: unchanged.
- `pub fn escalate(c, now_ms) -> Result<usize>`: open inbox items of kind `approval | plan | mail | delivery_review`, older than 24 h, `escalated = 0` → one notification per admin (`"Open for a day: <message>"`), `escalated = 1`.

- [ ] **Step 1: Failing tests** in `worker/notify.rs`: `approvals_ask_the_lead_and_not_the_admins`, `approvals_without_a_human_lead_ask_the_admins` (no lead; agent lead; lead removed from members), `questions_keep_their_recipients`, `open_approvals_reach_the_admins_after_a_day` (nothing at 23 h, once at 25 h, not again). In `domain.rs`: `delivery_review_asks_the_tasks_department_lead`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4:** adapt the existing delivery-review tests in `api.rs`/`mcp.rs` (they set `reports_to`; they now set a department lead).
- [ ] **Step 5: Run** `cargo test --workspace`, fmt, clippy → PASS. Commit `feat(worker): approvals ask the department lead first, admins after a day`.

### Task 4: Web: departments pages, routines inside, own-department views

**Files:**
- Modify: `web/src/router.ts`, `web/src/App.tsx` (`navBlocks`, dispatch, `ShellContext` value), `web/src/api.ts` (`Department`, new fields), `web/src/views/common.tsx` (`ShellContext` gains `departments: string[]`, `leads: string[]`)
- Create: `web/src/views/Departments.tsx` (`Departments`, `DepartmentView`), `web/src/views/Departments.test.ts`; the pure helpers go into `web/src/board.ts` (a `departments.ts` next to `Departments.tsx` collides on case-insensitive file systems)
- Modify: `web/src/views/company/Routines.tsx` (prop `department`), `views/Company.tsx` (drop the routines section), `views/company/Basics.tsx` (project department select), `views/Agents.tsx` (department select on the agent page), `views/NewTask.tsx` (department select), `views/Task.tsx` (department line, "Hand over"), `views/Inbox.tsx`, `views/Board.tsx` (own/all toggle, untriaged cards), `web/src/logic.test.ts`

**Interfaces:**
- `router.ts`: `ADMIN_SECTIONS` without `routines`; `Route` gains `{ view: "departments" }` and `{ view: "department"; id }`; URLs `#/team/departments` and `#/team/departments/<id>`.
- `board.ts`:
  ```ts
  export const inMine: (department: string | null | undefined, own: string[], all: boolean) => boolean; // no own departments or all → true; no department → true
  export const untriaged: (tasks: Task[], department: string) => Task[]; // triage && not done/cancelled, oldest first
  ```
- Inbox: an entry's department is its task's (`tasks` are loaded already, so `GET /inbox` is unchanged). Untriaged tasks show as "Department inbox" entries built from the task list; the `handover` inbox items exist for the notification and are not listed twice.
- `DepartmentView({ id })` panes: head (name, description, lead; edit for admins and the lead), people (add/remove), agents, projects, inbox (untriaged cards with assignee and project pickers, `PATCH /tasks/{id}`), routines (`<Routines department={id} />`). `Departments` lists every department with lead, people and its agents in `orgOrder`, plus new / merge / delete for admins.

- [ ] **Step 1: Failing tests.** `logic.test.ts`: router round-trip for the two new routes; `parse("#/admin/routines")` → settings; `navBlocks("member", false)` team texts `Departments, Agents, People`, keys per decision 15. `Departments.test.ts`: `inMine` (own only; `all`; no own departments → everything; items without department stay) and `untriaged`.
- [ ] **Step 2: Run** `(cd web && pnpm test)` → FAIL.
- [ ] **Step 3: Implement** router, nav, helpers, then the views. The shell reads `departments` and `leads` from `GET /me`.
- [ ] **Step 4: Run** `(cd web && pnpm test && pnpm typecheck && pnpm build)` → PASS.
- [ ] **Step 5: Check in the browser** (`sh scripts/dev-stack.sh`, http://localhost:8470): create a department, add a person, move an agent, hand a task over, triage it from the department page, add a routine there. Stop the stack afterwards.
- [ ] **Step 6: Commit** `feat(web): department pages with routines, inbox and handover`.

### Task 5: Docs

**Files:** `docs/manual.md` (navigation and keys, a "Departments" chapter: lead, people, agents, inbox, handover, routines; approvals; review before delivery), `docs/architecture.md` (schema, routes, MCP tools, run trigger `triage`, notification routing), `ops/README.md` (the first admin added leads "General").

- [ ] **Step 1: Update** the three files. **Step 2: Run** the full Done list from Global Constraints. **Step 3: Commit** `docs: departments`.
