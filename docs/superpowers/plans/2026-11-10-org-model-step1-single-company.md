# Org model step 1: single-company instance, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One HyperHQ instance runs exactly one company, and nothing outside the server's internals knows a company slug. That covers API, URLs, UI, LDAP config and CLI. The instance admin is shown as Owner, and the viewer role is gone.

**Architecture:** Front + one worker stay (spec §11). The slug remains the internal name of the worker unit, OS user, data directory and socket, and is set once by `company-add`. The front proxies `/api/company/{*rest}` to the one worker and `/hooks/{routine}` to its webhook route. The web UI drops `slug` from every view and route and regroups the nav into Work · Team · Company · Admin.

**Tech Stack:** Rust (axum, rusqlite, clap), React + TypeScript (vitest).

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` (§3, §5, §10, §12, order of work step 1). Departments, notes, grants, budgets and the sandbox are later plans.

## Global Constraints
- No compatibility with existing instances, data, URLs or APIs (owner, 2026-11-10). Existing migrations may be edited.
- Code, comments, commits and docs are in English. Commits follow `type(scope): what`.
- Done = `cargo test --workspace` and `(cd web && pnpm test && pnpm typecheck)` pass, plus `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- Colours, fonts and radii only through the CSS variables in `web/src/styles.css`.
- Do not edit `crates/fake-claude/fixtures/`, `target/`, `web/dist/` or `web/node_modules/`.
- The internal front↔worker protocol (`/internal/companies/{slug}/…` on `front.sock`, worker socket per slug) does not change.

## Review Focus
1. **API calls before any company exists** (fresh install, front up, `company-add` not yet run). `/api/company/…` must answer 503 `"no company yet: run hyperhq admin company-add"`, and the UI must show that message instead of a blank page. Covered in Tasks 1 and 4.
2. **A second `company-add`** must fail without writing anything. Covered in Task 1.
3. **Webhook calls with a wrong or missing token** keep answering 401, and do not reveal whether a routine exists. Covered in Task 1 (the existing hook test, moved to the new path).
4. **Members who are not admins** never see Admin-block links, and a direct `#/admin/secrets` shows the existing "not allowed" pane. Covered in Task 4.
5. **An LDAP config with the removed `company` field or role `viewer`** fails to load with a clear message, not a silent ignore. Covered in Task 2.

---

### Task 1: One company, slug-free public API

**Files:**
- Modify: `crates/hyperhq/src/front.rs` (`public_router` ~l.76, `routine_hook`, `proxy`, `list_companies` (delete), `health`, `add_company`, `system_request` callers, tests module)
- Modify: `crates/hyperhq/src/worker/api.rs` (~l.3354 webhook URL becomes `/hooks/{id}`, comment ~l.3372)
- Modify: `crates/hyperhq/src/notify.rs` (~l.291 `link`: `{base}/#/tasks/{t}` and `{base}/#/inbox`; test ~l.787)
- Modify: `crates/hyperhq/src/main.rs` (`CliPin`, `SkillsImport` lose `company`), `crates/hyperhq/src/cli.rs` / `ops.rs` callers
- Modify: `crates/hyperhq/src/system.rs` (callers that loop over companies)
- Modify: `crates/hyperhq/tests/support/mod.rs`, `crates/hyperhq/tests/e2e.rs`, `crates/hyperhq/tests/paperclip_regressions.rs`
- Modify: `scripts/dev-stack.sh`, `scripts/try-local.sh` (only if they use removed arguments), `ops/README.md`, `ops/CUTOVER.md`, `docs/architecture.md`

**Interfaces:**
- Produces:
  - `pub async fn the_company(db: &Db) -> anyhow::Result<Option<String>>` in `front.rs`. It reads the one slug (`SELECT slug FROM companies LIMIT 1`). Every front path that needs the worker uses it.
  - `add_company(cfg, slug, account)`: Err `"this instance already runs company {existing}; run another company as its own instance"` when a row exists. Nothing is written.
  - Public routes: `ANY /api/company/{*rest}` → worker `/{rest}`; `POST /hooks/{routine}`. Removed: `GET /api/companies`, `/api/companies/{slug}/…`, `/hooks/{slug}/{routine}`.
  - `/health` JSON: `{"status", "worker": {reachable, tick_age_ms, queued, running, paused_until_ms, sandbox, snapshot_age_ms} | null, "instance_snapshot_age_ms"}`. `worker` is `null` and `status` is `"degraded"` before `company-add`. The company name is never shown.
  - Before `company-add`, `/api/company/…` returns 503 `{"error":"no company yet: run hyperhq admin company-add"}`.
  - e2e `Stack::start(extra: &str)` always creates company `lab` on account `acc`. The helpers `api`, `agent`, `task`, `runs`, `wait_run_outcome`, `task_dir`, `worker`, `stop_worker` and `start_worker` lose their `company` argument.

- [ ] **Step 1: Write failing tests** in the `front.rs` tests module. Change `state()` to seed exactly one company `one` on account `a`.
  - `a_second_company_is_refused`: the second `add_company(&c, "two", "a")` is Err with `"already runs company one"`, and the `companies` count stays 1.
  - `company_api_reaches_the_one_worker`: with a `fake_worker` on `worker_socket("one")`, a logged-in `GET /api/company/me` returns 200.
  - `company_api_before_setup`: a state with no company. `GET /api/company/tasks` (logged in) returns 503 with `"no company yet"`.
  - `old_company_paths_are_gone`: `GET /api/companies` and `GET /api/companies/one/tasks` return 404.
  - Health: rewrite `health_degraded_when_worker_down` and `health_degraded_when_scheduler_stalls` for the single `worker` object. Add `health_without_company`, which expects 503 and `worker: null`.
  - Move the existing routine-hook tests to `/hooks/{routine}`, with 401 on a missing token as today.
- [ ] **Step 2: Run** `cargo test -p hyperhq --lib front::` and expect FAIL.
- [ ] **Step 3: Implement.**
  - Do the routes, `the_company`, the `add_company` guard and `health` as specified.
  - `proxy` keeps its authentication and identity headers. It takes the slug from `the_company`, not from the path.
  - Delete `list_companies` and fix its callers. Other front code that loops over companies (`system.rs`, `notify.rs`, `unpause_account`) uses `the_company`. Keep the internal router unchanged.
- [ ] **Step 4: Worker and notify.**
  - The webhook URL shown in the UI becomes `/hooks/{id}` (`api.rs` ~l.3354). Its test expects that.
  - Notify links become `#/tasks/{t}` and `#/inbox`. Keep the `[<slug>]` prefix in notification text, so messages from two instances stay distinguishable.
- [ ] **Step 5: CLI.**
  - `CliPin { version: Option<String> }` and `SkillsImport { from: PathBuf }` act on `the_company`; without a company they error with `"no company yet"`.
  - The `CompanyAdd` doc comment says the instance runs this one company.
- [ ] **Step 6: e2e.**
  - Change `support::Stack` as specified, and drop the company argument at every call site.
  - Delete `rate_limit_pauses_other_company_on_same_account` (`e2e.rs`) and `one_login_serves_every_company` (`paperclip_regressions.rs`): multi-company behaviour is a non-goal.
  - Add `company_add_refuses_a_second_company`: after `Stack::start("")`, `s.spawn(&["admin","company-add","two","--account","acc"])` exits non-zero, and its stderr contains `"already runs company"`.
- [ ] **Step 7: Docs.**
  - `ops/README.md`: one instance per host (VM/LXC) on its own subdomain; remove "A company added later"; health check now reads `worker.sandbox`.
  - `ops/CUTOVER.md`: drop the second company.
  - `docs/architecture.md`: §1 (one worker), the public routes table, §9.
- [ ] **Step 8: Run** `cargo test --workspace`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`. All must PASS.
- [ ] **Step 9: Commit** `feat(front): one company per instance with a slug-free public API`.

### Task 2: Remove the viewer role and the LDAP company field

**Files:**
- Modify: `crates/hyperhq/src/db/migrations/company/002_domain.sql` (l.4 CHECK becomes `('member', 'admin')`)
- Modify: `crates/hyperhq/src/worker/authz.rs` (enum, `role_allows`, tests ~l.141–154)
- Modify: `crates/hyperhq/src/ldap.rs` (`GroupRole` loses `company`, `RANK`, `roles()` returns `(Option<bool>, Option<String>)`, fixture ~l.160–175)
- Modify: the LDAP sync callers in `front.rs` / `auth.rs` that used the per-company map
- Modify: `crates/hyperhq/src/config.rs` (`Config::load` validation, config example test ~l.237), `ops/hyperhq.toml.example`
- Modify: `docs/manual.md` (§1 roles, §2 LDAP, §10 Members)

**Interfaces:**
- Produces:
  - `Role` is `Member | Admin`, with JSON `"member"` / `"admin"`.
  - `pub fn roles(cfg: &LdapConfig, groups: &[String]) -> (Option<bool>, Option<String>)`: whether the user is instance admin, and the company role or `None` (not a member).

- [ ] **Step 1: Write failing tests.**
  - `config.rs`:
    - `ldap_viewer_role_is_rejected`: `role = "viewer"` fails with `"member or admin"`.
    - `ldap_company_field_is_rejected`: a `company = "x"` key fails. This comes from `deny_unknown_fields` once the field is gone.
  - `ldap.rs`: rewrite `groups_map_to_the_highest_role_and_unlisted_means_not_a_member` for the single result.
  - `authz.rs`: drop the viewer cases. `project_right_overrides_role` uses `Role::Member` with `ProjectRight::Read` to show a downgrade.
- [ ] **Step 2: Run** `cargo test -p hyperhq --lib` and expect FAIL.
- [ ] **Step 3: Implement** as specified. `Config::load` rejects other roles with `"ldap.groups: role must be member or admin"`.
- [ ] **Step 4: Run** `cargo test --workspace`, fmt and clippy, and expect PASS.
- [ ] **Step 5: Docs.** Remove viewer and the LDAP `company` key from `docs/manual.md` and `ops/hyperhq.toml.example`.
- [ ] **Step 6: Commit** `feat(authz): drop the viewer role and the LDAP company mapping`.

### Task 3: Slug-free web client and routes

**Files:**
- Modify: `web/src/api.ts` (`co`, remove `Company`)
- Modify: `web/src/router.ts` (rewrite)
- Modify: every view and component that takes or passes `slug`: about 28 files, which `pnpm typecheck` lists
- Modify: `web/src/logic.test.ts` and the other `*.test.ts` files that pass `slug`

**Interfaces:**
- Produces (`api.ts`): `export const co = (method: string, path: string, body?: unknown) => api<any>(method, \`/api/company${path}\`, body);`
- Produces (`router.ts`):
  ```ts
  export const ADMIN_SECTIONS = [
    ["settings", "Settings"], ["secrets", "Secrets"], ["connectors", "Connectors"], ["templates", "Agent templates"],
    ["gates", "Approval gates"], ["deck", "Nextcloud mirror"], ["routines", "Routines"], ["audit", "Audit log"], ["system", "System"],
  ] as const;
  export type AdminSection = (typeof ADMIN_SECTIONS)[number][0];
  export type Route =
    | { view: "me" | "inbox" | "board" | "docs" | "projects" | "agents" | "people" | "mission" | "costs" }
    | { view: "task" | "agent" | "chat" | "doc"; id: string }
    | { view: "admin"; section: AdminSection };
  export function parse(hash: string): Route;
  export function href(route: Route): string;
  export function useRoute(): Route;
  ```
  `COMPANY_SECTIONS` and `OPEN_SECTIONS` are removed. Routines stay in Admin until departments exist (plan 3).
- URL table:

  | Route | URL |
  |---|---|
  | inbox | `#/inbox` (also `#/` and anything unknown) |
  | board / task | `#/board` / `#/tasks/<id>` |
  | docs / doc | `#/docs` / `#/docs/<id>` |
  | projects | `#/projects` |
  | agents / agent / chat | `#/team/agents` / `#/team/agents/<id>` / `#/team/chats/<id>` |
  | people | `#/team/people` |
  | mission | `#/company/mission` |
  | costs | `#/company/costs` |
  | admin | `#/admin/<section>` (unknown section → `settings`) |
  | me | `#/me` |

- [ ] **Step 1: Rewrite the router test** in `logic.test.ts`:
  - for every row of the table, `parse(href(r))` equals `r`;
  - `parse("#/tasks/t%2F1")` equals `{view:"task",id:"t/1"}`;
  - `parse("#/")` and `parse("#/c/lab")` equal `{view:"inbox"}`;
  - `parse("#/admin/nope")` equals `{view:"admin",section:"settings"}`.
- [ ] **Step 2: Run** `(cd web && pnpm test)` and expect the router suite to FAIL.
- [ ] **Step 3: Implement** `router.ts` and `co`.
- [ ] **Step 4: Remove `slug`** from every component prop and `href(...)` call. `pnpm typecheck` lists them all. Map:
  - `{view:"company",section:"members"}` → `{view:"people"}`
  - `section:"projects"` → `{view:"projects"}`
  - `section:"mission"|"goals"` → `{view:"mission"}`
  - other company sections, `secrets` and `connectors` → `{view:"admin",section}`
  - `system` → `{view:"admin",section:"system"}`
- [ ] **Step 5: Run** `(cd web && pnpm test && pnpm typecheck)`. Typecheck errors may remain only in `App.tsx`, which Task 4 rewrites.
- [ ] **Step 6: Commit** `refactor(web): slug-free API client and routes`.

### Task 4: Single-company shell and nav blocks

**Files:**
- Modify: `web/src/App.tsx` (`NAV`, `Shell`, `shellPath`, hotkeys)
- Modify: `web/src/views/Company.tsx` (`CompanyView` section type, mission + goals on one page)
- Modify: `web/src/views/Task.tsx`, `web/src/views/Inbox.tsx` (`viewer` branches), `web/src/views/company/Members.tsx` (role select, Owner badge)
- Test: `web/src/logic.test.ts`

**Interfaces:**
- Consumes: `Route`, `href`, `parse`, `ADMIN_SECTIONS`, `co` from Task 3.
- `CompanyView({ section })` with `section: "mission" | "projects" | "members" | "settings" | "routines" | "templates" | "gates" | "deck" | "audit"`. `"mission"` renders `<Mission>` and then `<Goals>`.
- Exported from `App.tsx`: `export function navBlocks(role: string, owner: boolean): { title: "work" | "team" | "company" | "admin"; items: { key: string; route: Route; text: string }[] }[]`.
- The shell loads the role from `co("GET", "/me")`. On a 503 it shows "No company yet. The Owner sets it up with `hyperhq admin company-add`."

- [ ] **Step 1: Write failing tests** in `logic.test.ts`, suite `nav`:
  - `navBlocks("member", false)` gives exactly `work, team, company`, with item texts:
    - work: `Inbox, Board, Projects, Docs`
    - team: `Agents, People`
    - company: `Mission & goals, Costs`
  - `navBlocks("admin", false)` adds `admin` with the `ADMIN_SECTIONS` texts **except** `System`.
  - `navBlocks("admin", true)` includes `System`.
  - Keys: Inbox `1`, Board `2`, Projects `3`, Docs `4`, Agents `5`, People `6`, Mission & goals `7`, Costs `8`, the first Admin item `9`. `0` stays notifications.
- [ ] **Step 2: Run** `(cd web && pnpm test)` and expect FAIL.
- [ ] **Step 3: Implement the shell.**
  - Remove the company `<select>`, the "home" view, the `last` slug state, the "company"/"instance" panes and the "no company" pane.
  - Render `navBlocks(role, user.instance_admin)` as one `Pane` per block. Keep the `.nav .links` markup, the inbox count badge and the notices badge on System.
  - `shellPath`: `~/<url path>`, with ids cut to 8 characters, e.g. `~/team/agents/1a2b3c4d`.
  - Admin routes for non-admins render the existing `NotAllowed` pane. `admin/system` renders `<System/>` for the Owner only.
  - Delete every `viewer` branch and the "Viewers can read only" toasts.
- [ ] **Step 4: Members.** The role select offers `member` / `admin`. A member whose login has `instance_admin: true` shows the badge `owner`.
- [ ] **Step 5: Run** `(cd web && pnpm test && pnpm typecheck && pnpm build)` and expect PASS.
- [ ] **Step 6: Check in the browser.** Run `cargo build --workspace && (cd web && pnpm build) && sh scripts/dev-stack.sh`, then open http://localhost:8470. As admin, check that:
  - there are four nav blocks, and no company name or switcher;
  - `#/company/mission` shows mission and goals;
  - `#/admin/secrets` works.

  Log in as a member: there is no Admin block. Take a screenshot.
- [ ] **Step 7: Docs.** In `docs/manual.md`, update navigation, URLs, keys 1–9 and "instance admin" → **Owner**. In `docs/architecture.md`, update the web routes.
- [ ] **Step 8: Run** `cargo test --workspace` and `(cd web && pnpm test && pnpm typecheck)`, then commit `feat(web): single-company shell with work, team, company and admin blocks`.
