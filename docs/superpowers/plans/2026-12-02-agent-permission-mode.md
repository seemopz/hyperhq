# Agent Permission Mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each agent runs in `manual`, `auto` or `bypass`; a block by auto mode becomes an inbox card that, once allowed, lets exactly that action run.

**Architecture:** AGENT.md gets `permission_mode`, mapped to the CLI's `--permission-mode`. A new module `worker/approvals.rs` owns filing, matching and handing out approvals. Two `mcp_tool` hooks in the run's `settings.json` call HyperHQ: `PermissionDenied` files a card, `PreToolUse` hands an allowance back with the stored input.

**Tech Stack:** Rust (axum, rusqlite), React + TypeScript (vitest), `claude` CLI 2.1.312 hooks.

**Spec:** `docs/superpowers/specs/2026-12-02-agent-caution-level-design.md`

## Global Constraints

- Branch `feat/agent-permission-mode`, stacked on `84b9259` (`feat/comment-reopens-done-task`, PR #131, not yet merged; decided by the owner on 2026-12-02). After that PR is merged: `git rebase --onto origin/main 84b9259`. Never commit to that branch.
- `export PATH="$HOME/.cargo/bin:$PATH"` before any cargo command. Always `--workspace`.
- Before every commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`.
- Commits `type(scope): what`, no Co-Authored-By. Do not edit CHANGELOG.md or versions.
- Values: field `permission_mode: manual | auto | bypass`, default `auto`, ordered manual < auto < bypass. CLI values `manual`, `auto`, `bypassPermissions`. Wait `sudo::WAIT` (240 s). Allowance lifetime 24 h (`APPROVAL_TTL_MS`).
- Hook tool names: `pre_tool_use`, `permission_denied` on MCP server `hyperhq`. Both are in `permissions.deny` of every run (verified: hooks can still call a denied tool, the model cannot see it).
- Colours, fonts, radii only through CSS variables in `web/src/styles.css`.
- `crates/fake-claude/fixtures/` stays untouched.
- Approvals filed before the upgrade have old keys: such a call raises one new card. Accepted.

## Review Focus

1. A person decides in the same moment the 240 s wait ends: the action must reach the agent exactly once, either as the call's answer or as a wake, never both or neither. (Task 5)
2. Two prompts of one run wait in parallel and one times out: both are parked, the run stops once, no card is lost. (Task 5)
3. A pending Edit/Write card and the agent proposes other content for the same file: the old card is replaced, so a yes never covers unseen content. (Task 3)
4. A repository ships `.claude/settings.json` with an allowing hook: it must not load in a sandboxed run. (Task 2)
5. A denied Write must not block that file for this agent and task for good. (Task 3)

---

### Task 1: The setting and who may change it

**Files:**
- Modify: `crates/hyperhq/src/worker/store.rs` (`AskHuman` area, `AgentConfig`)
- Modify: `crates/hyperhq/src/worker/agents.rs` (`Front`, `front_from`, `save_in`, `grants_beyond`)
- Modify: `crates/hyperhq/src/worker/api.rs` (`agent_from_template`)

**Interfaces:**
- Produces: `store::PermissionMode { Manual, Auto, Bypass }`, derives `Debug, Clone, Copy, Default (Auto), PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize`, `rename_all = "snake_case"`; `Front::permission_mode: PermissionMode` (not rendered when `Auto`); `AgentConfig::permission_mode: PermissionMode`.

- [ ] **Step 1: Write the failing tests** (in `agents.rs` tests, using its `f(md)` helper style)

```rust
#[test]
fn permission_mode_defaults_to_auto_and_round_trips() {
    let plain = parse("---\nname: a\nmodel: m\n---\n").unwrap();
    assert_eq!(plain.front.permission_mode, PermissionMode::Auto);
    assert!(!render(&plain).contains("permission_mode"));
    let m = parse("---\nname: a\nmodel: m\npermission_mode: bypass\n---\n").unwrap();
    assert_eq!(m.front.permission_mode, PermissionMode::Bypass);
    assert!(parse("---\nname: a\nmodel: m\npermission_mode: yolo\n---\n").is_err());
}

#[test]
fn a_looser_permission_mode_is_a_widening() {
    let f = |mode: &str| parse(&format!("---\nname: a\nmodel: m\nbudget: {{monthly_tokens: 1}}\npermission_mode: {mode}\n---\n")).unwrap().front;
    let (manual, auto, bypass) = (f("manual"), f("auto"), f("bypass"));
    assert!(grants_beyond(&auto, Some(&auto), &bypass));
    assert!(grants_beyond(&bypass, Some(&manual), &auto), "moving up, whoever edits");
    assert!(grants_beyond(&auto, Some(&bypass), &bypass), "editing a looser agent");
    assert!(grants_beyond(&manual, None, &auto), "creating a looser agent");
    assert!(!grants_beyond(&auto, Some(&bypass), &auto), "tightening");
    assert!(!grants_beyond(&auto, Some(&auto), &manual));
}
```

And in `api.rs`, next to the template tests: a template with `permission_mode: bypass` created with `personal: true` answers `400` with body containing `a personal agent cannot run in bypass`.

- [ ] **Step 2: Run** `cargo test --workspace permission_mode` · Expected: FAIL (unknown field)
- [ ] **Step 3: Implement.** `grants_beyond` adds `current.is_some_and(|c| new.permission_mode > c.permission_mode) || new.permission_mode > editor.permission_mode`. `save_in` copies the field into `AgentConfig`; `front_from` takes it from `config`.
- [ ] **Step 4: Run** `cargo test --workspace` · Expected: PASS
- [ ] **Step 5: Commit** `feat(agents): add permission_mode to AGENT.md`

---

### Task 2: The mode reaches the CLI

**Files:**
- Modify: `crates/hyperhq/src/adapter/mod.rs`, `adapter/claude.rs`
- Modify: `crates/hyperhq/src/worker/agents.rs` (`permission_rules`)
- Modify: `crates/hyperhq/src/worker/scheduler.rs` (`ProcessSetup`, `process_setup`, `RunSpec` build), `worker/chat.rs` (`RunSpec` build)
- Modify: `crates/hyperhq/src/run/supervisor.rs` (test `spec()`)

**Interfaces:**
- Consumes: `PermissionMode` (Task 1).
- Produces: `RunSpec::permission_mode: PermissionMode`; `ProcessSetup::permission_mode` (the **effective** mode); `process_setup` gets a new parameter `task: Option<(&str /* task id */, bool /* mentioned */)>` (chat passes `None`); `permission_rules(perms: &BTreeMap<String, bool>, mode: PermissionMode) -> serde_json::Value`.

- [ ] **Step 1: Write the failing tests**
  - `claude.rs`: for each mode the args contain the window `["--permission-mode", "manual" | "auto" | "bypassPermissions"]`.
  - `agents.rs`:

```rust
#[test]
fn rules_per_mode() {
    let none = BTreeMap::new();
    let bypass = permission_rules(&none, PermissionMode::Bypass);
    assert_eq!(bypass["permissions"]["ask"], serde_json::json!([]));
    let deny = bypass["permissions"]["deny"].as_array().unwrap();
    for rule in ["Bash(git push *)", "Bash(git merge *)", "mcp__hyperhq__pre_tool_use", "mcp__hyperhq__permission_denied"] {
        assert!(deny.iter().any(|d| d == rule), "{rule}");
    }
    let auto = permission_rules(&none, PermissionMode::Auto);
    assert_eq!(auto, permission_rules(&none, PermissionMode::Manual));
    assert!(!auto["permissions"]["ask"].as_array().unwrap().is_empty());
}
```

  - `scheduler.rs`, `bypass_needs_a_sandbox`: a bypass agent with `cfg.sandbox = None` and a local place gets `setup.permission_mode == Auto` and an unresolved inbox item of kind `bypass_refused`; with a runner place it stays `Bypass`.
  - `scheduler.rs`, `bypass_is_capped_without_a_task_of_its_own`: a bypass agent gets `Auto` (with its `ask` rules) for `task = None` and for `Some((id, true))`, and `Bypass` for `Some((id, false))`.
  - `scheduler.rs`, `a_repository_cannot_ship_settings`: with a sandbox configured, `sandbox_plan(...).masks` contains `workdir.join(".claude")` even when the workdir already holds `.claude/settings.json`. (Passes already: it pins the protection.)
- [ ] **Step 2: Run** `cargo test --workspace rules_per_mode bypass_needs` · Expected: FAIL (arity, missing field)
- [ ] **Step 3: Implement.** Effective mode in `process_setup`: `Bypass` becomes `Auto` in chats and mention runs (silently: `approve` denies there, so nothing may run unasked) and when `self.cfg.sandbox.is_none() && !place.is_runner()`; message for the latter: `"<agent> asks for bypass, but runs here are not sandboxed: it ran in auto."`. Both `RunSpec` builders take `setup.permission_mode`.
- [ ] **Step 4: Run** `cargo test --workspace` and `cd web && pnpm test && pnpm typecheck` · Expected: PASS
- [ ] **Step 5: Commit** `feat(runs): start the CLI in the agent's permission mode`

`bypassPermissions` was seen to start (macOS, non-root, all tools off). Inside bubblewrap on Linux it is checked in Task 7.

---

### Task 3: Approvals match by target and hand back the stored input

**Files:**
- Create: `crates/hyperhq/src/worker/approvals.rs` (move `approve` and `APPROVAL_TTL_MS` out of `mcp.rs`)
- Create: `crates/hyperhq/src/db/migrations/company/037_approval_passes.sql`; register it in `db/mod.rs`
- Modify: `worker/mod.rs`, `worker/mcp.rs`, `worker/scheduler.rs` (briefing note), `run/briefing.rs` (`("approval", _)`)

**Interfaces:**
- Produces:

```rust
pub fn target_key(agent_id: &str, tool: &str, input: &Value) -> String;
pub fn single_use(tool: &str) -> bool; // Edit, Write, NotebookEdit
pub enum Filed { Allowed(Value /* stored input */), Denied(Option<String>), Pending(String /* approval id */) }
/// Finds the decision for this call or files a new card. Delivering a decision sets `used_ms`.
pub fn file(c: &mut Connection, caller: &RunCaller, tool: &str, input: &Value, blocked_by: Option<&str>) -> anyhow::Result<Filed>;
pub enum Pass { Allow(Value /* stored input */), Deny(Option<String> /* the person's reason */) }
/// The decision matching this call, marked used. Never files a card.
pub fn take(c: &mut Connection, caller: &RunCaller, tool: &str, input: &Value) -> anyhow::Result<Option<Pass>>;
/// The "- Bash `cmd`: allowed" / "…: denied (reason)" lines for the wake note; empty if nothing is decided and unused.
pub fn wake_list(c: &Connection, task_id: &str, agent_id: &str) -> anyhow::Result<String>;
pub async fn approve(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value>;
```

- Migration:

```sql
-- Permission modes (design 2026-12-02): why auto mode blocked a call, the run whose call is
-- waiting for the decision, and when the decision reached the agent.
ALTER TABLE approvals ADD COLUMN blocked_by TEXT;
ALTER TABLE approvals ADD COLUMN waiting_run TEXT;
ALTER TABLE approvals ADD COLUMN used_ms INTEGER;
```

Rules: key = sha256 of agent, tool and target. Target: Bash → `command`, `run_in_background`, `timeout`; Edit/Write → `file_path`; NotebookEdit → `notebook_path`; else the whole input. A single-use row with `used_ms` set counts as absent: **keep the row** (dashboard timeline and `GET /approvals` read it) and free its key with `UPDATE approvals SET key = key || ':' || id`. A pending single-use row whose stored input differs is deleted (it holds no decision) and filed anew. Rows of `sudo_commands` are never matched or listed. A card text with `blocked_by` reads `"<agent> was blocked by auto mode and wants to use <tool>: <summary>"`.

- [ ] **Step 1: Write the failing tests** (in `approvals.rs`, using `mcp::tests::{fx_with, call, human, text}`; `decide` = finish the run, `POST /approvals/{id}/decide`, start the woken run, as in `approval_flow_is_idempotent`)
  - `bash_matches_without_the_description`: ask `{"command":"rm -rf x","description":"one"}`, allow, ask again with `"description":"two"` → `behavior == "allow"`, `updatedInput.description == "one"`, one row in `/approvals`.
  - `a_write_gets_the_stored_content_once`: ask Write `{file_path:"/w/a", content:"seen"}`, allow, ask with `content:"other"` → `updatedInput.content == "seen"`; ask a third time → `deny`, a new pending row.
  - `a_pending_file_card_follows_the_newest_content`: two asks for the same path with different content → one pending row holding the second; deciding the first id answers `404`.
  - `a_denied_write_is_not_denied_forever`: ask, deny, ask → denial delivered; ask again → a new pending row, and the denied row is still listed by `GET /approvals`.
  - `the_wake_note_lists_decided_calls`: after allow, `wake_list` contains `` Bash `rm -rf x`: allowed ``; after the call was delivered it is empty.
  - `briefing.rs`: the approval note still contains `call it again` and also `exactly what the person saw`.
- [ ] **Step 2: Run** `cargo test --workspace approvals::` · Expected: FAIL (module missing)
- [ ] **Step 3: Implement.** `approve` keeps today's behaviour for `AskUserQuestion`, mentioned runs, and blocking and stopping the run on a pending row. The scheduler appends `wake_list` to the note when `run.trigger == "approval"`. New briefing bullet: `A tool you were waiting to use (also request_sudo): call it again for the same command or file. HyperHQ runs exactly what the person saw; if you had written something else, read the file again.`
- [ ] **Step 4: Run** `cargo test --workspace` · Expected: PASS (`approval_flow_is_idempotent` unchanged)
- [ ] **Step 5: Commit** `feat(approvals): match by target and run exactly what was approved`

---

### Task 4: The two hooks

**Files:**
- Modify: `worker/approvals.rs`, `worker/mcp.rs` (`tools()`, `dispatch`), `worker/scheduler.rs` (`process_setup`), `worker/chat.rs`
- Modify: `worker/api.rs` (`list_approvals` returns `blocked_by`)

**Interfaces:**
- Consumes: `file`, `Filed` (Task 3).
- Produces:

```rust
/// `PreToolUse`: {"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":…}},
/// or "deny" with "permissionDecisionReason" for a denied call, or {}.
pub async fn pre_tool_use(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value>;
/// `PermissionDenied`: files a card, blocks the task, stops the run. Answers {} (see Step 3).
pub async fn permission_denied(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value>;
pub fn add_hooks(settings: &mut Value, mode: PermissionMode, has_decisions: bool);
```

Hooks are added only when `task` is `Some` and not mentioned: `PermissionDenied` when the mode is `Auto`; `PreToolUse` when this agent and task have a decision that still applies: a single-use one with `used_ms` NULL, a denial, or an allowance younger than 24 h. `pre_tool_use` uses `take`, `permission_denied` uses `file`.

Settings shape (verified against the real CLI):

```json
{"hooks": {
  "PreToolUse":       [{"matcher": "*", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": "pre_tool_use",
                        "input": {"tool_name": "${tool_name}", "tool_input": "${tool_input}"}}]}],
  "PermissionDenied": [{"matcher": "*", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": "permission_denied",
                        "input": {"tool_name": "${tool_name}", "tool_input": "${tool_input}", "reason": "${reason}"}}]}]}}
```

`tool_input` arrives as a JSON **string**. A reason starting with `Auto mode could not evaluate this action` or `Classifier unavailable` is no verdict: no card.

- [ ] **Step 1: Write the failing tests**
  - `a_block_files_a_card_and_stops_the_run`: call `permission_denied` with `{"tool_name":"Bash","tool_input":"{\"command\":\"./deploy.sh\"}","reason":"[Production Deploy]"}` → answer `{}`; task `blocked`; `/approvals` has one row with `blocked_by == "[Production Deploy]"`.
  - `no_card_without_a_verdict`: both prefixes → no row, task not blocked.
  - `no_card_in_mention_runs`: a caller of a mention run → no row.
  - `an_allowance_passes_the_next_run`: block, allow, new run calls `pre_tool_use` with the same command and another `description` → `permissionDecision == "allow"`, `updatedInput` is the stored input; an unrelated command → `{}`.
  - `a_denial_binds`: block, deny with reason `not today` → `pre_tool_use` answers `permissionDecision == "deny"` with a reason containing `not today`; `permission_denied` for it files no new card and does not block.
  - `a_reason_without_brackets_is_a_verdict`: `The server-side auto mode classifier judged this action dangerous (it gave no explanation)` files a card.
  - `scheduler.rs`, `which_hooks_a_run_gets` (reads `setup.settings_file`): auto assignment run → only `PermissionDenied`; auto approval wake with a decision → both; mention run and chat → no `hooks` key.
  - `hooks_by_mode`: `add_hooks` for Auto without decisions has only `PermissionDenied`; Manual with decisions only `PreToolUse`; Bypass without decisions has no `hooks` key.
- [ ] **Step 2: Run** `cargo test --workspace approvals::` · Expected: FAIL (unknown tool)
- [ ] **Step 3: Implement.** Both tools are listed with a description ending `(internal; not for agents).` and stay out of `CHAT_TOOLS`. A chat caller gets `{}` instead of the chat error. The classifier's denial text invites the agent to try other tools, and `stop_run_soon` waits 300 ms: `permission_denied` therefore calls `stop_run(…, WaitingHuman)` at once from a spawned task and holds its answer for 5 s, so the CLI is interrupted while it still waits for the hook.
- [ ] **Step 4: Run** `cargo test --workspace` · Expected: PASS
- [ ] **Step 5: Real-CLI test.** `fake-claude` runs no hooks, so add `#[ignore]` test `permission_hooks` to `crates/hyperhq/tests/e2e.rs` (next to `smoke`; background: `docs/spikes/permission-hooks/`). An agent whose task is to run one script that an `autoMode.hard_deny` rule in the test's settings forbids: card appears, no further tool call is in the run's events after the denial, Allow → the woken run executes it exactly once; second task, Deny → refused with the reason. Needs a test-only way to add `autoMode` to the run's settings.
  Run: `cargo test -p hyperhq --test e2e -- --ignored permission_hooks` (uses the Claude subscription) · Expected: PASS
- [ ] **Step 6: Commit** `feat(approvals): turn an auto mode block into a card`

---

### Task 5: Manual mode waits for the answer

**Files:**
- Modify: `worker/approvals.rs`, `worker/api.rs` (`decide_approval`)
- Reference: `worker/sudo.rs` (`wait`, `step`, `park`, `waiting`) is the pattern to follow

**Interfaces:**
- Consumes: `approve`, `file` (Task 3), `st.sudo_wait`, `st.sched.sudo_wake`.
- Produces: `pub fn waiting(c: &Connection, id: &str) -> anyhow::Result<bool>` (true while `waiting_run` names a running run).

For an agent whose `config.permission_mode` is `Manual`, a pending `approve` sets `waiting_run`, leaves the task unblocked and waits (a spawned task, woken by `sudo_wake`, looking once a second). Decided → answer and set `used_ms`. The waiter reads the status **in the same transaction** that would park, so a decision that is already there is delivered, even at the deadline. Late and still pending, or the run ended → in one transaction clear `waiting_run`, block the task unless it is `done`/`cancelled`, then stop the run (`StopReason::WaitingHuman`). Other modes keep Task 3's behaviour.

- [ ] **Step 1: Write the failing tests** (manual agent: load with `agents::doc_of`, set the mode, `agents::save`)
  - `a_quick_yes_answers_the_call`: `fx_with(30 s)`; spawn the `approve` call, wait for the pending row, allow → the call returns `allow`; task never `blocked`; `queued_triggers` is empty.
  - `no_answer_parks_the_request`: `fx_with(50 ms)` → `deny`, task `blocked`, `waiting_run` NULL; a later allow queues `["approval"]`.
  - `a_yes_after_parking_wakes_once` (Review Focus 1): park, then allow → exactly one queued `approval` run; the parked row has `used_ms` NULL.
  - `a_decision_found_at_the_deadline_is_delivered` (Review Focus 1): row allowed, then one waiting step with `late = true` → `Allowed`, task not blocked, run not stopped.
  - `parallel_prompts_park_together` (Review Focus 2): two spawned calls, short wait → both `deny`, two pending rows, one run stop.
- [ ] **Step 2: Run** `cargo test --workspace approvals::` · Expected: FAIL (task blocked at once, wake queued)
- [ ] **Step 3: Implement.** `decide_approval` reads `waiting` in the same transaction as the update and queues no wake when true.
- [ ] **Step 4: Run** `cargo test --workspace` · Expected: PASS
- [ ] **Step 5: Commit** `feat(approvals): let a manual run wait for the answer`

---

### Task 6: Agent page and inbox card

**Files:**
- Modify: `web/src/views/AgentEditor.tsx`, `web/src/views/Agents.test.ts`
- Modify: `web/src/views/Inbox.tsx`, `web/src/views/Inbox.test.ts`

**Interfaces:**
- Consumes: `Front.permission_mode`, `blocked_by` in `GET /approvals`.
- Produces: `Front.permission_mode?: "manual" | "auto" | "bypass"`; `export function approvalCode(tool: string, input: Record<string, unknown>): string`.

- [ ] **Step 1: Write the failing tests**

```ts
it("shows what a file tool would change", () => {
  expect(approvalCode("Bash", { command: "ls -l", description: "x" })).toBe("ls -l");
  expect(approvalCode("Edit", { file_path: "/w/a", old_string: "one", new_string: "two" })).toBe("/w/a\n- one\n+ two");
  expect(approvalCode("Write", { file_path: "/w/a", content: "hi" })).toBe("/w/a\nhi");
  expect(approvalCode("mcp__x__y", { id: 1 })).toBe('{"id":1}');
});
```

In `Agents.test.ts`, the `summaries` expectation becomes `allowed: "auto mode · <n> of 7 allowed"`.

- [ ] **Step 2: Run** `cd web && pnpm test` · Expected: FAIL
- [ ] **Step 3: Implement.** In the pane "allowed without asking": `Segmented` labelled `Permission mode`, options `manual`, `auto`, `bypass`, value `f.permission_mode ?? "auto"`. Hint under `bypass`: `No questions and no checks: only the sandbox, refused rights and credentials limit this agent. Remote hosts are not sandboxed.` Inbox entry: `code: approvalCode(...)`, and `body: "Blocked by auto mode: <blocked_by>"` when set (sudo entries keep their body). Multi-line code must render with line breaks.
- [ ] **Step 4: Run** `cd web && pnpm test && pnpm typecheck && pnpm build` · Expected: PASS
- [ ] **Step 5: Check in the browser** (`sh scripts/dev-stack.sh`): the control saves a revision with `permission_mode: manual`.
- [ ] **Step 6: Commit** `feat(web): choose the permission mode and see what a card would run`

---

### Task 7: Docs and the live check

**Files:**
- Modify: `docs/manual.md` (agent fields table, Rights, inbox cards, Permission approvals), `docs/architecture.md` (§7 rules, CLI arguments, MCP tool list), `docs/HANDOFF.md`

- [ ] **Step 1: Write the docs.** Include: what each mode does; a block ends the run; bypass keeps `may_push`/`may_merge` refusals, drops the questions, needs a sandbox; existing agents are `auto`, so a block now blocks the task.
- [ ] **Step 2: Run** `cargo test --workspace`, `cd web && pnpm test`, `cargo test -p hyperhq --test e2e -- --ignored smoke` (uses the Claude subscription) · Expected: PASS
- [ ] **Step 3: Live check on the Linux test VM** (ask the owner before deploying). Record each result in `docs/HANDOFF.md`:
  1. `auto`: a blocked command raises a card; Allow runs it.
  2. `manual`: a yes within 4 minutes continues the same run; the silence timer does not stop it while waiting.
  3. `manual`: a late yes on an Edit applies the approved text.
  4. `bypass`: starts inside bubblewrap; `git push` without `may_push` is still refused.
  5. A web or connector tool allowed through the `PreToolUse` hook runs.
- [ ] **Step 4: Commit** `docs: describe the permission modes`
