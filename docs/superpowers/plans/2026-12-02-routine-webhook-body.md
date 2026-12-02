# Routine webhook body Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A routine can opt in to receive its webhook's request body in the task it creates.

**Architecture:** The front reads at most 16 KB of the body and forwards it to the worker; the worker checks the token, then the body, and appends it to the task description (or the "skipped" comment).

**Tech Stack:** Rust (axum, rusqlite), React/TypeScript.

**Spec:** `docs/superpowers/specs/2026-12-02-routine-webhook-body-design.md`

## Global Constraints

- `pass_body` is off by default; off means the body is ignored whatever its size.
- Limit 16384 bytes of UTF-8. Larger: 413. Not UTF-8: 400. A rejected call fires nothing and does not use the minute's slot.
- Token first, body second. The body is never logged or audited.
- Colours and fonts only through CSS variables.

## Review Focus

- A body containing code fences must not close the section's fence.
- A wrong token with an oversized body answers 401, not 413.
- A body of only whitespace creates the task as before.

---

### Task 1: Worker stores the option and appends the body

**Files:** create `crates/hyperhq/src/db/migrations/company/037_routine_pass_body.sql`; modify `db/mod.rs`, `worker/routines.rs`, `worker/api.rs`.

**Interfaces (produces):** `Routine.pass_body: bool`, `RoutineFields.pass_body: Option<bool>`, `routines::WEBHOOK_BODY_MAX: usize = 16 * 1024`, `routines::fire(c, r, how, data: Option<&str>)`, header `x-hyperhq-body-too-large: 1`, `ApiError::TooLarge(String)` (413).

- [ ] Failing test in `routines.rs`: `webhook_data_reaches_the_task_or_the_skip_comment` — data with a ```` ``` ```` line lands inside a longer fence; whitespace-only data leaves the description unchanged; a skipped firing puts the data in the comment.
- [ ] Failing test in `api.rs`: `webhook_body_is_passed_only_when_asked` — off: 200 and no data; on: data in description; 413 (header and long body), 400 (non-UTF-8), neither sets `last_fired_ms`; wrong token + too large: 401.
- [ ] Implement; `cargo test -p hyperhq routine webhook`; commit `feat(routines): pass the webhook body to the task`.

### Task 2: Front forwards the body

**Files:** modify `crates/hyperhq/src/front.rs` (`routine_hook` and its test).

- [ ] Extend `routine_hooks_need_a_token_and_reach_the_worker`: the worker stub receives the body; 16385 bytes arrive as empty body plus the too-large header.
- [ ] Implement with `axum::body::to_bytes(body, WEBHOOK_BODY_MAX)`; run; commit `feat(front): forward the routine webhook body`.

### Task 3: Checkbox and docs

**Files:** modify `web/src/views/company/Routines.tsx`, `model.ts`, `docs/manual.md`, `docs/architecture.md`.

- [ ] `Routine.pass_body: boolean`; checkbox "Pass the webhook body to the task" in `RoutineForm`, sent with the other fields.
- [ ] Manual: routines section. Architecture: §5.2 paragraph and §8.5.
- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `pnpm test`, `pnpm typecheck`, `pnpm build`; commit `feat(web): routine option to pass the webhook body`.
