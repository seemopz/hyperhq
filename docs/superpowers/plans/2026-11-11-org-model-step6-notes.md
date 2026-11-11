# Org model step 6: private notes, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A person writes a note that only they see, shares it with a department, a project or one person, and turns it into a task when it is ready. Agents never see notes.

**Architecture:** Two tables (`notes`, `note_shares`) and one module `worker/notes.rs`. `authz::Object::Note { by, shared }` is the first object `visible` hides from agents, service keys, the system actor and admins. Every note read of the people API goes through `api::seen_note`; no MCP tool touches the tables. The UI adds `#/notes` and `#/notes/<id>`.

**Tech Stack:** Rust (axum, rusqlite), React. No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` (§9, §6, §10 nav, order of work step 6, author's call 9). The nav rebuild and URLs of §10 beyond the Notes item are not part of this plan.

## Global Constraints
- No compatibility with existing data, URLs or APIs (owner, 2026-11-10).
- Code, comments, commits and docs are in English. Commits follow `type(scope): what`.
- Done = `cargo test --workspace`, `(cd web && pnpm test && pnpm typecheck)`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Do not edit `crates/fake-claude/fixtures/`, `target/`, `web/dist/`, `web/node_modules/`, the spec, the users/members API or `web/src/views/company/Members.tsx`.

## Decisions
1. **A note is one Markdown text.** No title field: lists show its first line. No due date, no checkboxes, no revisions.
2. **`Object::Note { by, shared }`.** `visible` stays pure: `shared` says whether the note is shared with the asking person and is computed by the one query that loads a note (`notes::get`, `notes::list`). Rule: a person in the company who is the author or is shared with. Admins get no extra arm; agents, service keys and the system actor never see a note.
3. **Who a share reaches.** `user`: that person. `department`: its members and its lead. `project`: the members and lead of the project's department, plus people with a right on the project (the project has no member list of its own).
4. **Hidden means 404, with the same message as a note that does not exist.** A reader who is not the author gets 403 on edit, share, delete and "turn into task".
5. **Only the author sees with whom a note is shared.** Readers get an empty `shares` list.
6. **Turn into a task** reuses `create_task_as` (as chats do): title = the note's first line (80 characters), description = the whole text, department or project from the request. The note keeps `task_id`; a second turn is 409. From then on the text is public as the task, which is the point.
7. **Audit entries carry no text and no share targets** (`note.create`, `note.update`, `note.delete`): admins read the audit log.
8. **No notification on share, no events, no Nextcloud export.** The reader finds a shared note in their Notes list, marked with its author.
9. **Service keys:** no `/notes` route is in `KEY_ROUTES`, so a key gets 403 before any handler runs. Agents have no identity on the people API (401) and no MCP tool for notes.
10. **Nav:** Notes is the fifth item of Work (spec §10), so the number keys of the later items move by one and Costs (tenth) has none.
11. **A merged department takes the shares of the old one** along; shares of a deleted department or project stay as dead rows that reach nobody. A removed member's notes and the shares naming them stay too (hidden while they are out, back if the same login is added again): the members API is being changed elsewhere tonight.

## Review Focus
1. Any path that returns a note's text without `seen_note` / `visible`: list, get, the task route, error messages, audit details.
2. `mcp.rs` must not name the tables; the MCP test proves no read tool returns a note's text.
3. The route table: `/notes` and `/notes/{id}` have rows in `READS`, in router order.

---

### Task 1: The rule and its table

**Files:** `crates/hyperhq/src/worker/authz.rs`

- [ ] **Step 1: Failing rows** in `visible_table`: own note, a note shared with me, someone else's note for member, admin, agent, service key, system and stranger (own and shared).
- [ ] **Step 2: Implement** `Object::Note` and its arm in `visible`.

### Task 2: Storage and routes

**Files:** `crates/hyperhq/src/db/migrations/company/027_notes.sql`, `db/mod.rs`, `worker/notes.rs` (new), `worker/mod.rs`, `worker/api.rs`, `worker/departments.rs` (merge)

- [ ] **Step 1: Failing tests** in `api.rs`: rows in `READS` (seeded by the admin); `a_note_is_private` (another member, an admin, a stranger, a service key and a run token cannot read or list it; only the author edits and deletes); `a_shared_note_is_read_only` (user, department and project shares; unshare hides it again); `a_note_becomes_a_task`. The run-token part (people API and every MCP read tool) lives in `a_note_is_private`, so one test covers every actor.
- [ ] **Step 2: Implement** `notes.rs` (`get`, `list`, `create`, `update`, `delete`) and the routes `GET/POST /notes`, `GET/PATCH/DELETE /notes/{id}`, `POST /notes/{id}/task`.
- [ ] **Step 3: Run** `cargo test --workspace`, fmt, clippy → PASS. Commit `feat(org): private notes`.

### Task 3: UI

**Files:** `web/src/views/Notes.tsx` (new, styled by the doc page's classes in `Docs.css`), `Notes.test.ts` (new), `router.ts`, `App.tsx`, `api.ts`, `logic.test.ts`

- [ ] **Step 1: Failing tests:** routes round-trip, nav order, the list row (first line as title, author of a shared note, "turned into task").
- [ ] **Step 2: Implement** the list (j/k, enter, n) and the note page (e edit, esc back; sharing and "turn into a task" in side panes) with the `Markdown` component and CSS variables only.
- [ ] **Step 3: Run** `pnpm test`, `pnpm typecheck` → PASS.

### Task 4: Docs

**Files:** `docs/manual.md` (Notes section, nav keys), `docs/architecture.md` (tables, module map, rights checks, tests).

- [ ] **Step 1: Update**, run the full Done list, commit.
