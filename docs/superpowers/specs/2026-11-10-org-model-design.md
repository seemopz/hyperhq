# HyperHQ org model: one instance, one company, departments inside

Status: draft for approval · Date: 2026-11-10 · Supersedes: Q29 and Q32 and the goal "several companies in one instance, cleanly separable" in `2026-10-27-hyperhq-design.md` (§2 Goals; §20 Q29, Q32).

Items marked **(call)** were settled by the spec author rather than the owner, so the owner can check them while reading. Everything else was decided by the owner.

## 1. Intent

Today one HyperHQ instance hosts several companies. An instance admin is automatically an admin in every company (`crates/hyperhq/src/worker/api.rs:159`, `docs/manual.md:56`). Two problems follow from that:

1. **The trust boundary sits in the wrong place.** The owner's homelab, Vakium, and a possible employer setup would share one login database and one admin. Whoever runs the instance sees everything, and a cookie or session bug would affect every company at once. Paperclip had exactly this failure: cookies of two instances collided.
2. **Inside one company there is no structure between "the company" and "a project".** People and agents have `reports_to` (migrations 004, 012) and projects have per-person rights (`002_domain.sql`), but no departments. Routines, budgets, secrets and approvals are company-wide or per agent.

The new model:

- **One instance = exactly one company = one trust zone.** Different companies run as separate instances on separate subdomains.
- **Inside a company: departments → projects → tasks.** Departments carry the things that today are scattered: lead, people, agents, budget, allowed secrets and connectors, routines.
- **Visibility is open.** Everyone in the company reads everything. Secrecy even from admins means a separate instance.

**Success:** the owner runs `lab` as its own instance with departments (for example Ops and Dev), every agent belongs to one department, work is handed between departments through their inboxes, and the UI no longer mentions "companies".

## 2. Goals, non-goals, anti-goals

### Goals (v1)
- Single-company UI and URLs: no company switcher, no `/c/<slug>` in URLs.
- Departments with a lead, members, agents, a budget share, secret and connector grants, and routines.
- Hand tasks or sub-tasks to another department's inbox.
- Approvals go to the department lead first, then to an admin.
- Private notes that can be shared and later turned into tasks (§9).
- New navigation in four blocks (§10).
- A mandatory agent sandbox in production (§11).
- One central visibility check that every read path goes through. In v1 it always allows, but it is in place (§6).

### Later (designed for, not built in v1)
- **Restricted** departments and projects (visible to their members and admins only).
- The **Guest** role (sees explicitly shared projects only).
- Per-department network isolation for agent runs.

### Non-goals
- Several companies in one instance, or showing several instances in one UI (rejected).
- Fine-grained ACLs ("department X may read docs of project Y").
- One process per department, or an OS user per department (§11).
- Collapsing front and worker into one process and one DB. This is not planned (§11). If it ever comes up again, it gets its own spec.
- Migrating Vakium data. Vakium starts empty in its own instance.

### Anti-goals (failure even if it works)
- An agent can read secrets its department and project were not granted, on a production host.
- Moving an agent between departments, or merging two departments, needs a data migration instead of a plain update.
- The UI still makes the owner think about "which company am I in".

## 3. Instances and hosting

- One instance runs exactly one company. `hyperhq admin add-company` refuses a second company.
- Different companies run as separate instances, each on its own subdomain (for example `hq.lab.<domain>`, `hq.vakium.<domain>`), never on different ports of one host. Cookies are scoped by host, so instances cannot share or overwrite sessions.
- **(call)** One instance per host (VM or LXC). Unit names (`hyperhq-front`, `hyperhq-worker@<slug>`), `/etc/hyperhq`, `/var/lib/hyperhq` and OS users stay as they are. Running two instances on one host is out of scope, because those paths and names would collide.
- The internal layout stays: `front` (logins, sessions, `instance.db`) plus one `worker` for the company (own OS user, own `company.db`, vault key). The company slug stays an internal name for the worker, its directory and its OS user. It disappears from the UI (§10).

## 4. Structure inside a company

```
Company (mission, goals, company budget, vault, connector library)
 └─ Department (lead, members, agents, budget share, granted secrets + connectors, routines, inbox)
     └─ Project (repo / folder, project rights, optional project budget, extra grants)
         └─ Task (sub-tasks, dependencies, comments, runs)
```

### Departments
- Fields: name, description, lead, budget share (§8), granted secrets and connectors (§7), inbox.
- **Lead**: one human member **or** one agent. An agent lead triages the inbox and assigns work, but never decides approvals (§5).
  - **(call)** A new untriaged card in the department inbox wakes an agent lead, as a new wake trigger.
  - **(call)** An agent lead gets MCP tools to list its department's inbox, assign a card to a member or agent of the department, and set the card's project. Its write right extends to untriaged tasks in its own department's inbox, and no further.
- **People**: a person can be in several departments. Default views (Inbox, Board) show the person's own departments, with a toggle for "all".
- **Agents**: every agent belongs to **exactly one** department. `reports_to` must point to someone in the same department, or to that department's lead. **(call)** A department lead may `report_to` anyone in the company. That is how the org chart links departments.
- **Personal agents** **(call)**: they belong to a department of their owner, chosen when the agent is created (default: the owner's first department).
- Rename, merge and delete are ordinary updates. To merge department A into B, every agent, project, routine, grant and open inbox item of A moves to B, and then A is deleted. A department with agents or projects cannot be deleted until they are moved.

### Projects
- Every project belongs to exactly one department. Moving a project to another department is an update.
- Project rights (`project_rights`: read/write/manage per person) stay as they are. **(call)** The department lead implicitly has `manage` on all of the department's projects.

### Tasks across departments
- **(call)** Every task stores its department (`tasks.department_id`, required). It is set on creation: the project's department, otherwise the creator's department (for agents, their own; for people, the department they pick, with their first department as default).
- A task's department changes only by **handover** or when its **project moves** to another department. When a project moves, its open tasks move along; done and cancelled tasks keep their department, so cost history stays put. Moving an agent does **not** move tasks.
- **Hand over**: a person or agent sends a task, or a new sub-task, to another department. Its `department_id` changes to the target, its assignee is cleared, and its project is cleared if the project belongs to another department. It lands in the target department's **inbox** as an untriaged card. The lead (or any department member with write right) assigns it to someone and picks a project.
- **(call)** An agent that hands work to another department does so as a sub-task, so the plan-approval setting applies (default on: a human approves first). This stops agent chains from spending another department's budget without a person in between.
- Working together means sub-tasks. One task has one owning department. The other department gets a sub-task, and the existing auto-wake wakes the parent when the sub-task is done (spec Q48). Example: "Put website live" stays in Dev, and the sub-task "Provision server" goes to the Ops inbox.

## 5. Roles

| Level | Role | Can do |
|---|---|---|
| Company | **Owner** | Everything an admin can, plus logins: create, reset password, disable. Runs the server. Replaces today's instance admin. |
| Company | **Admin** | Everything in the company: departments, agents, settings, secrets, connectors, gates, templates, audit log, budgets. |
| Company | **Member** | As today's `member`. |
| Company | **Guest** | *Later.* Sees only projects explicitly shared with them. |
| Department | **Lead** | Triage the inbox, assign work, `manage` on the department's projects, edit the department's routines, decide its approvals. |
| Department | **Member** | Appears in the department's default views and receives its inbox. No extra rights beyond the company role. |

### Approvals
The kinds are permission approvals, plan approvals, mail drafts and review before delivery.
- The inbox card goes to the **lead of the task's department**, if the lead is a human.
- If the lead is an agent, or the department has no lead, the card goes to **admins** directly.
- **(call)** If a card is still open after 24 hours, admins are notified as well. Admins may always decide any card.
- Who **may** decide stays as today (write right on the project; owner or admin for personal agents). What changes is who is **asked** first.
- **(call)** The lead is **added** as a recipient. Nobody is removed: the task's creator still gets the card as today, and the 24-hour notice to admins replaces nothing. Personal agents keep going to their owner.
- **(call)** Other cards and notices (`ask_human` questions, review notes, run failed, budget, missing connector) keep today's recipients.
- Today's per-member "team lead" (`members.reports_to`, review before delivery) is replaced by the department lead. **(call)** For review before delivery, this is the lead of the **task's** department. `members.reports_to` stays for the org chart only.

## 6. Visibility

- **v1: open.** Everyone with a company role reads everything in the company. This matches today's behaviour (`authz.rs`: rights cannot hide anything).
- **Central check, built in v1.** One function, for example `visible(actor, department, project) -> bool`, is called on **every** read path: people API, MCP tools (`get_task`, `get_comments`, `read_knowledge` and the rest), search, board, costs, inbox, briefings, the parent/dependency chain in briefings, notifications and the Nextcloud mirror. In v1 it returns `true`, except for private notes (§9).
- **A table-driven test** calls every read route and every MCP read tool as an actor who must not see a given item (in v1: someone else's private note) and expects "not found". A new read route that is not in the table fails the test. This keeps "restricted" cheap to add later: a column on departments and projects, a rule in `visible`, and a switch in the UI.
- **Known gap to close in v1:** MCP reads by id are today not limited to the agent's own task (`docs/architecture.md:689`). In v1 they must go through `visible` (still open, but routed).
- **Limit:** restricting something later does not take back what was already copied (agent memory, sent notifications or mails, Nextcloud mirror). Anything that must be secret from the start is created restricted (later), or lives in a separate instance.

## 7. Secrets and connectors

- **One company vault.** Values never leave it through the UI or API (as today, `worker/secrets.rs`).
- **Grants**: an admin grants a secret or connector to a **department** or a **project**.
- **What a run gets** **(call)**: the agent's `AGENT.md` list (`secrets:`, connectors), **limited to** what the task's department or project has granted. The set is (department grants ∪ project grants) ∩ (the agent's list). Personal agents follow the same rule. Worker-only secrets stay worker-only. `secrets::materialize` applies the filter. A missing grant is skipped and logged in the run protocol, like a missing secret today.
- **Project connectors** (`projects.connectors`, migration 025) stay additive, as today: every run in the project gets them besides the agent's own. Listing a connector there also grants it to the project. **(call)**
- **A connector carries its secrets.** **(call)** A connector's `secret:NAME` values end up in the run's MCP config, inside the sandbox. Granting a connector therefore grants the secrets it references. The grant dialog lists those secrets, so the admin sees what goes with it.
- Secrets that HyperHQ itself needs for the run (the CLI's credentials, worker-only secrets) are not subject to grants.
- **Migration**: the existing company gets one department (§12) that is granted every existing secret and connector, so nothing breaks on upgrade.

## 8. Budget

- The company budget is split into **department budgets** (monthly tokens). A new `department` scope in `budgets` (scopes today: `project`, `company`).
- **(call)** The department budgets need not add up to the company budget. A run counts against its agent, project, department and company budget, as it does today for agent, project and company. Each one stops runs at 100 %.
- Agents draw from their department's budget. A run on a task of another department **(call)** counts against the **task's** department, because that department asked for the work.
- **(call)** Each run stores the task's department when it starts (`runs.department_id`), so costs stay with the department that paid, even after later moves.
- **Costs** gets a "by department" table next to by agent, project and model.
- **(call)** The scheduler gets a per-department limit on concurrent runs (default: unlimited, i.e. only the global limit), so one busy department cannot hold every run slot.

## 9. Notes (the "Todo" item)

Purpose: the owner has an idea, wants to think about how to do it, and does not want a task yet.

- **Private by default.** A note is visible to its author only. **(call)** Admins and the Owner do not see others' private notes in the UI or API either (the DB is still readable by whoever runs the server).
- **Share** with a department, a project or one person: they can read it. **(call)** Only the author edits it.
- **Turn into a task**: creates a task with the note's text as its description, in a department or project the author picks. The note stays and links to the task, marked "turned into task".
- **(call)** Agents never see notes in v1. A note reaches an agent only by becoming a task. This keeps the private default safe without extra checks in the MCP tools.
- **(call)** Plain Markdown, no due dates and no checkboxes. Nav label: **Notes**.

## 10. Navigation and URLs

Four blocks in the sidebar:

| Block | Items |
|---|---|
| **Work** | Inbox · Board · Projects · Docs · Notes |
| **Team** | Departments (with org chart) · Agents · People |
| **Company** | Mission & goals · Costs |
| **Admin** (admins only) | Settings · Secrets · Connectors · Templates · Gates · Nextcloud mirror · Audit log · System |

- **Routines** move into each department's page.
- **System** (instance notices, Claude CLI updates) moves into Admin. **(call)** Only the Owner sees it, as only the instance admin does today.
- **URLs** drop the company: `#/inbox`, `#/board`, `#/tasks/<id>`, `#/team/departments/<id>`, `#/company/costs`, `#/admin/secrets`. Old `#/c/<slug>/…` links redirect to the new form **(call)**.
- **(call)** The front API stays slug-based (`/api/companies/{slug}/…`, `front.rs:87`). The UI reads the one slug from `/api/companies` on start. Nothing changes in the proxy.
- Keyboard shortcuts 1–8 are reassigned to the Work and Team items; the exact mapping is the builder's choice.

## 11. Process layout and security

Decision: **keep front + one worker. Departments are data in the one `company.db`. Isolation between agents comes from the sandbox.** An independent review compared four layouts (one process; today's split; a worker per department; an OS user per department for runs) and ranked this one first.

- **Why not one process:** the front/worker split keeps logins and sessions away from agent runs, enforced by OS users. With one process, an agent without a sandbox could read every session and act as an admin.
- **Why not a process or OS user per department:** cross-department work (handover, the one vault, the company-wide board and costs) would turn into calls between processes, and moving an agent would become a data migration. It would only add protection when the sandbox is off. The sandbox already isolates each run from all others, even within a department.
- **Mandatory sandbox:**
  - The worker refuses to start agent runs with `sandbox = "off"` unless `dev = true` is set in the config (new key).
  - `/health` reports the sandbox off as degraded (red).
  - `install.sh` fails when the sandbox check (`ops/spikes/sandbox-check.sh`) fails.
  - Keep the test that `company.db` and `secret.key` are never mounted into a run.
  - Reason: with the sandbox off, any agent runs as `hq-<slug>` and can read `secret.key` and `company.db`, which means every department's secrets.
- **Single point of failure:** the one worker serves every department. Mitigation: systemd `WatchdogSec=`, notified by the scheduler tick; `/health` shows the scheduler is ticking; the per-department run limit (§8).
- **Known limit:** a run can still send a secret it was legitimately given anywhere on the network (`--share-net`). Grants control what a run receives, not where it sends it. Per-department network isolation is "later".

## 12. Migration

### `lab` instance (the current one)
1. `lab` stays in the current instance.
2. The `vakium` company there is removed with a new `hyperhq admin remove-company <slug>`. It takes a snapshot, stops and disables the worker unit, moves `companies/<slug>` to `archive/<slug>-<UTC>`, and deletes the `companies` row. **(call)** It archives instead of deleting. The owner deletes the archive by hand.
3. Until only one company is left, the front starts but `/health` is degraded and the System view says which command to run. **(call)** It does not refuse to start, so an upgrade never locks the owner out.
4. Users with `instance_admin = 1` become **Owner**. The flag stays in `instance.db` and is shown as Owner. Their implicit "admin in every company" becomes Owner in the one company.
5. Company DB migration:
   - one department **"General"**, with the Owner as lead;
   - every agent, project and routine goes into it, and every member becomes a department member;
   - every existing secret and connector is granted to it;
   - `members.role` becomes member/admin. The `viewer` role is removed (`Role::Viewer` in `authz.rs`, the UI list, the manual). No viewers exist today (owner, 2026-11-10). **(call)** Should one exist anyway, the migration makes it a member and writes an audit entry.
6. The owner then creates real departments and moves things in the UI.
7. `lab` already runs with `sandbox = "bwrap"` (owner, 2026-11-10), so the mandatory sandbox needs no ops step before the upgrade.

### `vakium` instance
A fresh install on its own VM/LXC and subdomain (`ops/README.md`), starting empty. Nothing is migrated.

### Order of work (builder may refine)
1. Single-company front and UI: `add-company` limit, `remove-company`, Owner, new URLs and nav, no switcher.
2. Mandatory sandbox, watchdog.
3. Departments: tables, migration to "General", department pages, routines inside, inbox per department, handover, approvals routing.
4. Grants for secrets and connectors, department budgets, per-department run limit.
5. Central `visible` check, MCP reads routed through it, the table-driven test.
6. Notes.

Each step is shippable on its own. Docs: `docs/manual.md`, `docs/architecture.md`, `ops/README.md` (one instance per host, subdomains) are updated with each step.

## 13. Left to the builder
- Table and column names; whether department membership of people is its own table or a column.
- Exact UI layout of the department page and the org chart (it may reuse `orgOrder` in `web/src/views/`).
- Keyboard shortcut mapping.
- How untriaged handover cards look in the inbox, as long as the lead sees them first and a member with write right can triage too.
- The wording of notices.

## 14. Calls made by the author (check these)
1. One instance per host; two instances on one host is out of scope (§3).
2. A leftover viewer (none exist) becomes a member, with an audit entry (§12).
3. Lead `reports_to` may cross departments; that links the org chart (§4).
4. Personal agents belong to a department of their owner (§4).
5. Department lead implicitly has `manage` on the department's projects (§4).
6. Approvals: lead first; admins directly if the lead is an agent or missing; admins also notified after 24 h (§5).
7. A run's secrets = the agent's list ∩ (department ∪ project grants) (§7).
8. Department budgets need not add up; cross-department work counts against the task's department; per-department run limit (§8).
9. Notes: private even from admins in the UI; only the author edits; agents never see notes; plain Markdown (§9).
10. API stays slug-based; old `#/c/<slug>` links redirect; System view is Owner-only (§10).
11. `remove-company` archives instead of deleting; front starts degraded instead of refusing with two companies (§12).
12. Tasks and runs store their department. Handover clears the assignee and a foreign project; open tasks move with their project; moving an agent moves no tasks (§4, §8).
13. Agent leads are woken by new inbox cards and get inbox and triage tools for their own department only. Agent handovers go through plan approval (§4).
14. The lead is added as a recipient of approval cards. The creator keeps getting them, other notices keep today's recipients, and review before delivery uses the task's department lead (§5).
15. Project connectors stay additive. Granting a connector grants the secrets it references (§7).
