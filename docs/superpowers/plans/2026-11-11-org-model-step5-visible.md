# Org model step 5: one central `visible` check, Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Who may see what is decided in one function. Every read of the people API and every MCP read tool asks it, and a table-driven test pins its answers and the list of read routes.

**Architecture:** `authz::visible(actor, object) -> bool` is the only place that decides visibility. It replaces `Permission::Read` (removed, so a read cannot go through `check` any more), the inbox filter in `store::inbox_for` and the owner test in `own_chat`. `api::see` turns a "no" into 404. In v1 the rule is open (spec §6): everyone in the company sees everything, except what is addressed to one person.

**Tech Stack:** Rust (axum, rusqlite). No web change.

**Spec:** `docs/superpowers/specs/2026-11-10-org-model-design.md` (§6, §2 goals, order of work step 5). Grants, budgets and the run limit (step 4) and notes (step 6) are not part of this plan.

## Global Constraints
- No compatibility with existing data, URLs or APIs (owner, 2026-11-10).
- Code, comments, commits and docs are in English. Commits follow `type(scope): what`.
- Done = `cargo test --workspace`, `(cd web && pnpm test && pnpm typecheck)`, `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Do not edit `crates/fake-claude/fixtures/`, `target/`, `web/dist/`, `web/node_modules/`, the spec, `run/sandbox.rs`, `Vault`, `Budget` or the run queue limits.

## Decisions
1. **Signature:** `visible(actor: &Actor, object: &Object) -> bool`, pure, no database. `Object` names the kind and carries what a rule needs: `Company`, `Department(id)`, `Project(id)`, `Agent(id)`, `Task { department, project }`, `Document { project }`, `Inbox { to }`, `Chat { by }`. A run is read as its task or, for a chat run, as its chat (this closes a gap: any member who knew a chat run's id could read its events).
2. **The actor carries no department memberships yet.** No v1 rule reads them; loading them on every request would be dead weight. "Restricted" (later) adds them to `Actor` in the one extractor, plus a rule in `visible`.
3. **v1 rules** (today's behaviour, now in one place): a person without a company role sees nothing; a personal inbox item is seen by its addressee only; a chat by the person who started it and by admins; agents and service keys see no personal items; everything else is open.
4. **Hidden means 404**, also for a person who is not in the company (was 403). `GET /me` keeps its 403, which the UI uses to tell "not a member".
5. **Admin pages are rights, not visibility:** audit log, secrets, service keys, gates and the Nextcloud settings stay behind `Permission::ManageCompany`. The route table lists them as such.
6. **Lists are filtered row by row** through `visible` (tasks, projects, departments, agents, routines, documents, plans, approvals, gate requests, mail drafts, inbox, chats), so "restricted" needs no new call sites.
7. **Not routed, with reason:** the briefing holds only the run's own task, its comments and the goal text (no parent or dependency chain exists in it); notifications are pushed to recipients picked by role in `notify::queue`. Both get their rule when "restricted" lands. Ids of sub-tasks and dependencies and the titles of tasks linked to a document are returned unfiltered.
8. **Nextcloud mirror:** the tasks and documents it exports pass `visible` as the mirror's system actor.
9. **MCP read tools** (`get_task`, `get_comments`, `read_knowledge`, `list_inbox`, `get_approval`) fetch through the same helpers as the people API (`api::seen_task`, `api::see`), as the agent. No agent is denied anything in v1, so their rows live in the central table, not in a route test.

## Review Focus
1. A read handler that still decides on its own (grep `Permission::`, `created_by ==`, `user_id`) or returns an object before `see`.
2. The route table: every `get(` in `api::router` has a row; a new GET route without one fails the test.
3. 404 instead of 403 for strangers must not break the UI's "not a member" state (`GET /me`).

---

### Task 1: The check and its table

**Files:** `crates/hyperhq/src/worker/authz.rs`

- [ ] **Step 1: Failing test** `visible_table`: rows of (actor, object, expected) for the actors admin, member, stranger (no role), agent, service key, system and every `Object` kind, including someone else's personal inbox item and chat.
- [ ] **Step 2: Implement** `Object` and `visible`; remove `Permission::Read` and its arms in `can`, `role_allows`, `right_allows`.
- [ ] **Step 3: Run** `cargo test -p hyperhq --lib worker::authz` → PASS (the crate compiles only after Task 2).

### Task 2: Route every read

**Files:** `crates/hyperhq/src/worker/api.rs`, `worker/mcp.rs`, `worker/store.rs` (drop `inbox_for`), `worker/domain.rs` (its test), `worker/nextcloud.rs`

- [ ] **Step 1: Failing test** in `api.rs`: `every_read_route_asks_visible`. One table of every GET route with the status a stranger gets (404 = routed through `visible`, 403 = admin page or `/me`, 200 = `/health`). The test seeds one of each object as admin, checks that the admin gets no 404 where the object exists, calls every row as a stranger, and compares the table with the `get(` routes found in the router's source. Another member's chat → 404 for a member.
- [ ] **Step 2: Implement** `api::see`, `api::seen_task`; replace every `check(.., Permission::Read, ..)`; filter the lists; `own_chat` and `inbox` ask `visible`.
- [ ] **Step 3: MCP** read tools and the mirror as in decisions 8 and 9.
- [ ] **Step 4: Run** `cargo test --workspace`, fmt, clippy → PASS. Commit `feat(org): one central visible check for API and MCP reads`.

### Task 3: Docs

**Files:** `docs/architecture.md` (the check, the 404 rule, the security note on MCP reads), `docs/manual.md` (who sees what).

- [ ] **Step 1: Update**, run the full Done list, commit `docs: central visible check`.
