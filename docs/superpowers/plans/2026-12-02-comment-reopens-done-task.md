# A Comment Reopens a Done Task: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan
> task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A person's comment reopens a done task; a mentioned agent may take a done task over.

**Architecture:** `comment_via` sets `done` to `open` before the existing wake rules. Mention runs may
start on done tasks, and a new MCP tool `take_over` reuses `update_task_as`.

**Tech Stack:** Rust (axum, rusqlite), React/TypeScript.

**Spec:** `docs/superpowers/specs/2026-12-02-comment-reopens-done-task-design.md`

## Global Constraints

- `cargo test --workspace`, `pnpm test`, `cargo fmt --all --check`, clippy with `-D warnings` pass.
- No commit or push until the person asks.

## Review Focus

- Agent, service-key or system comment on a done task: nothing changes (Task 1).
- `cancelled` task: never reopens, `@name` wakes nobody (Tasks 1, 2).
- Two mentioned agents call `take_over`: the check sits in the update transaction (Task 2).
- A mention left over from an agent (`agent_mention`) must not get `take_over` (Task 2).
- Accepted gap: its `mention_retry` is indistinguishable from a person's. Closing a task stops only
  running runs, so such a retry waiting out its backoff survives and gets `take_over`.

---

### Task 1: A person's comment reopens

**Files:** Modify and test `crates/hyperhq/src/worker/api.rs`

- [ ] Test `a_persons_comment_reopens_a_done_task`: plain comment gives `open` + `["comment"]`;
  `@b` only gives `done` + `["mention"]`; no agent gives `done` + `[]`; `cancelled` gives `[]`.
- [ ] Run it, expect failure.
- [ ] In `comment_via`: resolve mentions inside the transaction, reopen with
  `store::set_task_status` when person, `done`, agent assignee, no `asker`, not addressed to others
  only. A done task that stays done queues only a person's mentions.
- [ ] Run it, expect pass.

### Task 2: Mention runs on done tasks and `take_over`

**Files:** Modify `worker/scheduler.rs`, `worker/mcp.rs`, `worker/api.rs`, `run/briefing.rs`

**Interfaces:** `RunCaller.takes_over: bool` (trigger `mention` or `mention_retry` and task `done`);
`TaskUpdate.take_over: bool` (fails unless the task is still `done`).

- [ ] Tests: `not_runnable` (done + `mention` starts, `agent_mention` and cancelled do not);
  `take_over` in `mcp.rs` (offered, reassigns, opens, queues `["assignment"]`; refused twice, on the
  assignee's run and on an open task); `trigger_note("mention", "done")` names `take_over`.
- [ ] Run, expect failure.
- [ ] Implement gate, tool definition, filter, handler and briefing note (wording from the spec).
- [ ] Run, expect pass.

### Task 3: Composer hints and docs

**Files:** `web/src/views/Task.tsx`, `docs/manual.md`, `docs/telegram-chat.md`,
`crates/hyperhq/src/telegram.rs` (comment only)

- [ ] Hints for done with agent, done without agent, cancelled.
- [ ] Update the manual and the two "wakes nobody" explanations.
- [ ] `pnpm test`, `pnpm typecheck`.
