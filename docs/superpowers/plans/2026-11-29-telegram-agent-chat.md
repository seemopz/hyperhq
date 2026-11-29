# Telegram Agent Chat Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A person starts, holds and ends a chat with an agent in Telegram.

**Architecture:** The front maps each person to one open HyperHQ chat and uses the worker's existing chat routes as that person. A second front loop reads followed chats and sends new answers to Telegram. The worker does not change.

**Tech Stack:** Rust, axum, rusqlite, reqwest, tokio (all already in use).

**Spec:** `docs/telegram-chat.md`, "Slice 5: chat with an agent"

## Global Constraints

- No worker change, no new dependency, instance migration `013_telegram_chats.sql` only.
- One open chat per person; no `/task`, group chats or formatted answers.
- Every worker call is made as the person; starting a chat and sending a message come after `recheck`.
- `callback_data` is at most 64 bytes and never trusted; a message part is at most 4096 characters.
- Errors are logged without the URL (it carries the bot token).

## Review Focus

- A message sent while the loop stops following: its answer still arrives (Task 2).
- `/stop` or an unlink during the worker read: nothing more is sent (Task 2).
- Telegram fails in the middle of a long answer: no part is lost or sent twice (Task 2).
- `/chat` fails while a chat is open: the open chat stays (Task 1).
- A long answer with multi-byte characters and no line break: it is split without a panic (Task 2).

### Task 1: Start, write to and stop a chat

**Files:**
- Create: `crates/hyperhq/src/db/migrations/instance/013_telegram_chats.sql`, `crates/hyperhq/src/telegram/agent_chat.rs` (with its tests)
- Modify: `crates/hyperhq/src/db/mod.rs` (register 013), `crates/hyperhq/src/telegram.rs` (`link`, `unlink`, `handle`, `free`, `press`)

**Interfaces:**
- Consumes: `recheck`, `post_as`, `get_as`, `Reply`, `WORKER_TIMEOUT` from `telegram.rs`
- Produces: `Open { user_id, chat_id, company, hq_chat, agent, follow_ms, last_id }`; `open_chat(st, bot, chat, user_id) -> anyhow::Result<Option<Open>>`; `command(text) -> Option<(String, &str)>` (lower-case name, rest); `menu(...)`, `start_named(...)`, `start_picked(...)`, `say(...)`, `stop(...)`

- [x] **Step 1:** Write failing tests in `telegram/agent_chat.rs`:
  - `/chat` lists only usable agents, with `c:<id>` data of at most 64 bytes
  - `/chat nova`, `/Chat @Nova` and a press start a chat; a second start closes the first; a failed start keeps it
  - an unknown, paused or someone else's agent starts nothing
  - with a chat open, a free message goes to the agent despite an open question, and the bot is silent; a refusal is passed on and `follow_ms` put back; a timeout keeps following
  - a reply to the open chat's answer goes to the agent, to an older chat's is refused, to a notification becomes a comment
  - `/stop` removes the row even when the worker is down, and the next message answers a question again
  - linking and unlinking remove the row; another bot does not see it
- [x] **Step 2:** Run `cargo test -p hyperhq --lib telegram`; expected: the new tests fail.
- [x] **Step 3:** Implement until it passes, then commit.

### Task 2: Pass on the agent's answers

**Files:**
- Modify: `crates/hyperhq/src/telegram/agent_chat.rs`, `crates/hyperhq/src/front.rs` (spawn the loop), `crates/hyperhq/src/notify.rs` (`record_sent` becomes `pub(crate)`)

**Interfaces:**
- Consumes: `Open`, `open_chat`, `linked_person`, `get_as`, `record_sent`
- Produces: `relay_loop(st: Arc<FrontState>)`; `relay_once(st, http, &mut HashMap<String, Follow>)`; `parts(text: &str) -> Vec<&str>`

- [x] **Step 1:** Write failing tests:
  - new answers arrive once, in order, with the agent's name, and are recorded so a reply finds them; user messages are not sent
  - `parts` rejoins to the same text, splits at line breaks, and handles multi-byte text without any
  - 429 on part 2 of 2 sends part 1 once and part 2 after the pause; a 400 skips the part
  - an ended process without an answer is reported once and no longer followed; with an answer it is silent
  - a newer `follow_ms` keeps the chat followed
  - a stopped chat, a lost link, a disabled person and a 403 from the worker send nothing
- [x] **Step 2:** Run `cargo test -p hyperhq --lib telegram`; expected: the new tests fail.
- [x] **Step 3:** Implement until it passes, then commit.

### Task 3: Docs and checks

**Files:** `docs/telegram-chat.md`, `docs/manual.md`, `docs/architecture.md`, `TODO.md`

- [x] **Step 1:** Update the docs and tick the TODO item.
- [x] **Step 2:** Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `pnpm test` in `web/`; expected: all exit 0.
- [x] **Step 3:** Commit and get a whole-branch review. Ask the user before pushing.
