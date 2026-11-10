# Org model step 1: single-company instance, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One HyperHQ instance runs exactly one company. The UI and URLs no longer mention companies, the instance admin is shown as Owner, and the viewer role is gone.

**Architecture:** The backend stays as it is: front + one worker per company, and slug-based `/api/companies/{slug}/…`. Only the CLI refuses a second company, a new `admin company-remove` archives one, and `/health` degrades while more than one exists. The web UI drops the slug from routes, takes the one slug from `/api/companies`, and regroups the nav into Work · Team · Company · Admin.

**Tech Stack:** Rust (axum, rusqlite, clap), React + TypeScript (vitest).

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` (§3, §5, §10, §12 step 1). Departments, notes, grants, budgets and the sandbox are later plans.

## Global Constraints
- Code, comments, commits and docs are in English. Commits follow `type(scope): what`.
- Done = `cargo test --workspace` and `(cd web && pnpm test && pnpm typecheck)` pass. Also run `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- Colours, fonts and radii only through the CSS variables in `web/src/styles.css`.
- Do not edit `crates/fake-claude/fixtures/`, `target/`, `web/dist/` or `web/node_modules/`.
- The API path `/api/companies/{slug}/…` and the proxy in `front.rs` do not change.
- Removing a company archives it and never deletes its data.

## Review Focus
1. **Old bookmarks and notification links** (`#/c/lab/tasks/<id>`, `#/system`) must land on the same page under the new URL, not on the inbox. Covered by the legacy cases in the router test (Task 3).
2. **An instance that still has two companies after the upgrade.** The UI must show the first company by slug (`lab` before `vakium`), and `/health` must say why it is degraded. Covered in Tasks 1 and 4.
3. **A stored `viewer` row or LDAP mapping after the upgrade** must neither crash `member_role` nor quietly grant more than intended. Covered in Task 2: the migration test, plus the config error for LDAP.
4. **`company-remove` on a running worker or a missing directory** must stop the unit first and still succeed when the directory is already gone. Covered in Task 1.
5. **Members who are not admins** must never see Admin-block links, and a direct `#/admin/secrets` link shows the existing "not allowed" pane. Covered in Task 4.

---

### Task 1: One company per instance in the backend

**Files:**
- Modify: `crates/hyperhq/src/front.rs` (`add_company` ~l.1047, `health` ~l.706, tests module)
- Modify: `crates/hyperhq/src/ops.rs` (new `remove_company`)
- Modify: `crates/hyperhq/src/main.rs` (`AdminCmd::CompanyAdd` → guarded, new `AdminCmd::CompanyRemove`)
- Modify: `crates/hyperhq/tests/e2e.rs`, `crates/hyperhq/tests/paperclip_regressions.rs`
- Modify: `ops/README.md`, `docs/architecture.md` (§1 processes, §9 operations), `docs/manual.md` (instance admin → Owner wording)

**Interfaces:**
- Produces:
  - `pub fn add_only_company(cfg: &Config, slug: &str, account: &str) -> anyhow::Result<()>` in `front.rs`. It errors with `"this instance already runs company {existing}; run another company as its own instance"` when any company exists, else calls `add_company`.
  - `pub fn remove_company(cfg: &Config, slug: &str, systemctl: &str) -> anyhow::Result<PathBuf>` in `ops.rs`. It returns the archive path.
  - The `/health` JSON gains `"companies": <count>`. `status` is `"degraded"` (503) when count > 1, with `"error": "more than one company: run hyperhq admin company-remove <slug>"`.
- `add_company` stays unchanged for the unit-test fixtures that seed several companies.

- [ ] **Step 1: Write failing tests** in the `front.rs` tests module:
  - `only_one_company_per_instance`: `add_only_company(&c, "lab", "a")` is Ok, `add_only_company(&c, "vakium", "a")` is Err and its message contains `"already runs company lab"`.
  - `health_degraded_with_two_companies`: start `state()` (three companies), make all three workers healthy with `fake_worker(…, true)`, then `GET /health` returns 503, `h["companies"] == 3`, and `h["error"]` contains `"company-remove"`.
- [ ] **Step 2: Write a failing test** in `ops.rs` tests, `remove_company_archives_and_forgets`. Set up a config with companies `lab` and `vakium` (create `companies/vakium/company.db` via `db::open`), plus a recording `systemctl` script like the existing update tests (`ops.rs` ~l.416). After `remove_company(&cfg, "vakium", systemctl)`:
  - the log contains `disable --now hyperhq-worker@vakium`;
  - `companies/vakium` no longer exists;
  - the returned path is `data_dir/archive/vakium-<UTC>` and contains `company.db`;
  - the `companies` table has only `lab`;
  - `instance_audit` has action `company.remove`;
  - `admin-snapshots/` has a new label directory.

  A second case, `remove_company_without_directory`: the directory is already gone. It still succeeds and still deletes the row.
- [ ] **Step 3: Run** `cargo test -p hyperhq only_one_company remove_company health_degraded_with_two` and expect them to FAIL (functions missing).
- [ ] **Step 4: Implement.**
  - `add_only_company` as above.
  - `remove_company`, in this order: `snapshot_all(cfg, &format!("remove-{slug}-{utc}"))`, then `systemctl disable --now hyperhq-worker@{slug}` (a non-zero exit is an error), then `rename` `cfg.company_dir(slug)` to `cfg.data_dir.join("archive").join(format!("{slug}-{utc}"))` (create `archive/` with 0700; skip when the source is missing), then `DELETE FROM companies` and `instance_audit` `company.remove` in one transaction.
  - `health`: count the companies and degrade as described. Keep the per-worker loop as it is.
  - System notice (spec §12.3): `serve()` runs `INSERT OR IGNORE INTO system_notices(key, kind, title, body, created_ms) VALUES('companies:many', 'companies', 'More than one company on this instance', 'Run: hyperhq admin company-remove <slug> (it archives, nothing is deleted).', now)` when the count is > 1. `remove_company` resolves it (`resolved_by='system:company-remove'`) once one company is left. Test: extend `remove_company_archives_and_forgets` to seed that notice and assert it is resolved.
- [ ] **Step 5: CLI.**
  - `CompanyAdd` calls `add_only_company`.
  - New `CompanyRemove { slug: String }`, `/// Archive a company and stop its worker (one instance runs one company).` It calls `ops::remove_company(&cfg, &slug, &std::env::var("HYPERHQ_SYSTEMCTL").unwrap_or("systemctl".into()))` and prints `"{slug}: archived to {path}"`.
- [ ] **Step 6: e2e.** The CLI now refuses a second company, so two tests that only check multi-company behaviour (a non-goal now) are deleted:
  - `rate_limit_pauses_other_company_on_same_account` in `e2e.rs`;
  - `one_login_serves_every_company` in `paperclip_regressions.rs`.

  Add `company_add_refuses_a_second_company`: `Stack::start(ONE, "")`, then `s.spawn(&["admin","company-add","two","--account","acc"])` fails, and its stderr contains `"already runs company"`.
- [ ] **Step 7: Docs.**
  - `ops/README.md`: one instance per host (VM/LXC) on its own subdomain; drop "A company added later"; add the `company-remove` steps.
  - `docs/architecture.md`: same in §1/§9.
  - `docs/manual.md`: "instance admin" becomes **Owner** (the person who runs the server).
- [ ] **Step 8: Run** `cargo test --workspace`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`. All must pass.
- [ ] **Step 9: Commit** `feat(admin): one company per instance, company-remove archives a company`.

### Task 2: Remove the viewer role

**Files:**
- Create: `crates/hyperhq/src/db/migrations/company/027_no_viewer.sql`
- Modify: `crates/hyperhq/src/db/mod.rs` (append to `COMPANY_MIGRATIONS`)
- Modify: `crates/hyperhq/src/worker/authz.rs` (enum, `role_allows`, tests ~l.141–154)
- Modify: `crates/hyperhq/src/ldap.rs` (`RANK`, doc comment l.42, test fixture l.171)
- Modify: `crates/hyperhq/src/config.rs` (`Config::load`)
- Modify: `docs/manual.md` (§1 roles table, §10 Members)

**Interfaces:**
- Produces: `Role` is `Member | Admin`. Its JSON stays `"member"` / `"admin"`.

- [ ] **Step 1: Write failing tests.**
  - In `db/mod.rs` tests, `viewers_become_members`:
    1. Open a company DB with the migrations up to 026.
    2. Insert member `u1` with role `viewer`.
    3. Run the full `COMPANY_MIGRATIONS`.
    4. Assert `u1` now has role `member`, and one `audit` row has action `member.role`, `actor_kind` `system`, `target` `u1`, and `detail` `{"from":"viewer","to":"member","reason":"viewer role removed"}`.
  - In `config.rs` tests, `ldap_viewer_role_is_rejected`: a config with `[[ldap.groups]] role = "viewer"` fails to load, with a message containing `"member or admin"`.
- [ ] **Step 2: Run** them and expect them to FAIL.
- [ ] **Step 3: Implement.**
  - `027_no_viewer.sql`: first `INSERT INTO audit(ts_ms, actor_kind, actor_id, action, target, detail) SELECT CAST(strftime('%s','now') AS INTEGER)*1000, 'system', 'system:migration', 'member.role', user_id, '{"from":"viewer","to":"member","reason":"viewer role removed"}' FROM members WHERE role='viewer';`, then `UPDATE members SET role='member' WHERE role='viewer';`. The table's CHECK constraint stays; SQLite cannot alter it.
  - Remove `Role::Viewer` and adjust the authz tests: the viewer cases go, and the project-right override test uses `Role::Member` with `ProjectRight::Read` to show a downgrade.
  - `ldap.rs`: `RANK = ["member", "admin"]`; the fixture's `viewer` becomes `member`.
  - `Config::load`: reject any `ldap.groups[].role` that is not `member`/`admin` with `"ldap.groups: role must be member or admin (viewer was removed)"`.
- [ ] **Step 4: Run** `cargo test --workspace` and expect PASS. Fix every compile error from the removed variant.
- [ ] **Step 5: Docs.** Remove viewer from `docs/manual.md`; the project-rights text now says rights override "up or down" for members.
- [ ] **Step 6: Commit** `feat(authz): remove the viewer role`.

### Task 3: Slug-free routes

**Files:**
- Modify: `web/src/router.ts` (rewrite)
- Modify: `web/src/logic.test.ts` (router suite)
- Modify: `crates/hyperhq/src/notify.rs` (~l.294–295 link format, test ~l.787)

**Interfaces:**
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
  export function isLegacy(hash: string): boolean; // true for "#/c/…" and "#/system"
  export function useRoute(): Route;
  ```
  `COMPANY_SECTIONS` and `OPEN_SECTIONS` are removed. Routines stay in Admin until departments exist (plan 3).
- URL table, pinned here:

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

  Legacy forms map as follows:
  - `#/c/<slug>` → inbox; `#/c/<slug>/<x>[/<id>]` → the same view as before;
  - `company/mission|goals` → mission; `company/projects` → projects; `company/members` → people;
  - other company sections, plus `connectors` and `secrets` → `admin/<section>`;
  - `#/system` → `admin/system`.

- [ ] **Step 1: Rewrite the router test** in `logic.test.ts`:
  - **Round trip:** for every row of the table, `parse(href(r))` equals `r`.
  - **Legacy:**
    - `parse("#/c/lab/tasks/t%2F1")` equals `{view:"task",id:"t/1"}`;
    - `parse("#/c/lab/company/goals")` equals `{view:"mission"}`;
    - `parse("#/c/lab/company/members")` equals `{view:"people"}`;
    - `parse("#/c/lab/secrets")` equals `{view:"admin",section:"secrets"}`;
    - `parse("#/system")` equals `{view:"admin",section:"system"}`.
  - **`isLegacy`:** true for `"#/c/lab"` and `"#/system"`, false for `"#/inbox"`.
  - **Defaults:** `parse("#/")` and `parse("#/nope")` equal `{view:"inbox"}`.
- [ ] **Step 2: Run** `(cd web && pnpm test)` and expect the router suite to FAIL.
- [ ] **Step 3: Implement** `router.ts` to the table.
- [ ] **Step 4: Update `notify.rs` links** to `{base}/#/tasks/{t}` and `{base}/#/inbox`, and update its test expectation (~l.787) to `https://hq.example.org/#/tasks/t1`.
- [ ] **Step 5: Run** `(cd web && pnpm test)` and `cargo test -p hyperhq notify`. Expect the router suite and notify to PASS. Typecheck still fails until Task 4.
- [ ] **Step 6: Commit** `feat(web): slug-free routes with redirects from company URLs`. (Task 4 lands in the same PR, so the typecheck gap stays between two commits.)

### Task 4: Single-company shell and nav blocks

**Files:**
- Modify: `web/src/App.tsx` (`NAV`, `Shell`, `shellPath`, hotkeys)
- Modify: `web/src/views/Company.tsx` (`CompanyView` section type, mission + goals on one page)
- Modify: every view that calls `href({… slug …})` (48 call sites; `pnpm typecheck` lists them), plus the `role === "viewer"` branches in `Task.tsx` and `Inbox.tsx`
- Modify: `web/src/views/company/Members.tsx` (Owner badge)
- Modify: `web/src/views/company/model.ts` and `web/src/api.ts`, only if they type roles
- Test: `web/src/views/Company.test.ts`, `web/src/logic.test.ts`

**Interfaces:**
- Consumes: `Route`, `href`, `parse`, `isLegacy`, `ADMIN_SECTIONS` from Task 3.
- Views keep their `slug: string` prop for API calls; only route objects lose `slug`.
- `CompanyView` takes `section: "mission" | "projects" | "members" | "settings" | "routines" | "templates" | "gates" | "deck" | "audit"`. `"mission"` renders `<Mission>` followed by `<Goals>`.
- Exported for tests from `App.tsx`: `export function navBlocks(role: string, owner: boolean): { title: "work" | "team" | "company" | "admin"; items: { key: string; route: Route; text: string }[] }[]`.

- [ ] **Step 1: Write failing tests** in `logic.test.ts`, suite `nav`:
  - `navBlocks("member", false)` gives exactly the blocks `work, team, company`, with item texts:
    - work: `Inbox, Board, Projects, Docs`
    - team: `Agents, People`
    - company: `Mission & goals, Costs`
  - `navBlocks("admin", false)` adds an `admin` block of the `ADMIN_SECTIONS` texts **without** `System`.
  - `navBlocks("admin", true)` includes `System`.
  - Keys are pinned: Inbox `1`, Board `2`, Projects `3`, Docs `4`, Agents `5`, People `6`, Mission & goals `7`, Costs `8`, Admin first item `9`. `0` stays notifications.
- [ ] **Step 2: Run** `(cd web && pnpm test)` and expect FAIL.
- [ ] **Step 3: Implement the shell.**
  - Remove the company `<select>`, the "home" redirect, the `last` slug state and the "company"/"instance" panes.
  - `slug = companies?.[0]?.slug ?? null` (the front sorts by slug).
  - Render `navBlocks(role, user.instance_admin)` as one `Pane` per block, keeping the existing `.nav .links` markup and the inbox count badge on Inbox and the notices badge on System.
  - On mount and on hash change: if `isLegacy(location.hash)`, then `location.replace(href(route))`.
  - `shellPath` becomes `~/<view>[/<id8>]`, e.g. `~/team/agents/1a2b3c4d`, `~/admin/secrets`.
  - Admin routes for non-admins render the existing `NotAllowed` pane. `admin/system` renders `<System/>` for the Owner only.
  - Remove the `role === "viewer"` branches (the typecheck flags them once `viewer` is gone from the role type) and the "Viewers can read only" toasts.
- [ ] **Step 4: Fix every `href(...)` call site** flagged by `pnpm typecheck`: drop `slug`, and map `{view:"company",section:"members"}` to `{view:"people"}` and `{view:"secrets"}` to `{view:"admin",section:"secrets"}`.
- [ ] **Step 5: Owner badge.** In `Members.tsx`, a member whose login has `instance_admin: true` (from the `users` list already passed in) shows `owner` next to the role. In the Members admin UI, the role select offers `member`/`admin` only.
- [ ] **Step 6: Run** `(cd web && pnpm test && pnpm typecheck && pnpm build)` and expect PASS.
- [ ] **Step 7: Check in the browser.** Run `cargo build --workspace && (cd web && pnpm build) && sh scripts/dev-stack.sh`, then open http://localhost:8470. Check that:
  - there are four nav blocks as admin, and no company name or switcher;
  - `#/c/lab/company/goals` redirects to `#/company/mission`;
  - `#/admin/secrets` works.

  Take a screenshot.
- [ ] **Step 8: Docs.** In `docs/manual.md`, update the navigation and URL mentions and the keys 1–9; `docs/architecture.md` web section: routes.
- [ ] **Step 9: Run** `cargo test --workspace` (the Done rule) and commit `feat(web): single-company shell with work, team, company and admin blocks`.
