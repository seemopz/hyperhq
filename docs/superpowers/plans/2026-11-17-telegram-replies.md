# Telegram Replies (slice 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Telegram reply to a task notification becomes a comment on that task, written as the
person who verifiably linked that Telegram account.

**Architecture:** The front owns the bot. A new module `src/telegram.rs` holds the link codes, the
`getUpdates` long-poll loop and the reply handler. It records sent messages in `telegram_sent`
(instance migration 011) and posts comments to the worker with the person's identity headers plus
`x-hyperhq-via: telegram`. The worker changes only how it answers a comment (`answered`) and the
audit detail (`via`).

**Tech Stack:** Rust (axum, reqwest, rusqlite, tokio), React 19 + TypeScript. No new dependencies.

**Spec:** `docs/telegram-chat.md`

## Global Constraints

- No new crates or npm packages.
- No network calls to Telegram in tests: mock the API with a local axum server
  (`notifier.telegram_api` pointed at it), as `webhook_is_signed_and_telegram_gets_the_text` does.
- Never log a URL that holds the token (`e.without_url()`); no real tokens in files.
- Instance migration `011_telegram_sent.sql`, appended to `INSTANCE_MIGRATIONS`.
- Code, comments and docs in English. Commits `type(scope): what`, without Co-Authored-By.
- Done = `cargo test --workspace`, `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`, and in `web/` `pnpm test` and
  `pnpm typecheck`.

## Review Focus

1. A reply from a Telegram account linked to nobody, or linked unverified (old row): no comment, help text.
2. A reply to a message that went to *another* person, in a chat shared by a later re-link: refused.
3. The same Telegram account linked by a second person: the first person's channel is gone (last link wins).
4. A link code used twice or after 10 minutes: refused, nothing written.
5. The client PUTs `{"kind":"telegram","chat_id":"999","verified":true}`: the stored config stays unchanged.

---

### Task 1: Worker reports `answered` and records `via`

**Files:**
- Modify: `crates/hyperhq/src/worker/api.rs` (`create_comment` ~2184, `comment_as` ~2196)
- Test: `crates/hyperhq/src/worker/api.rs` tests module

**Interfaces:**
- Produces: `POST /tasks/{id}/comments` answers `201` with the comment's fields plus `"answered": bool`.
  When the actor is human and the request has `x-hyperhq-via: telegram`, the `comment.create`
  audit detail is `{"comment": <id>, "via": "telegram"}`. Any other value of the header is ignored.
- `comment_as(st, actor, id, body)` keeps its signature for the MCP callers. A new
  `comment_via(st, actor, id, body, via: Option<&'static str>) -> ApiResult<(store::Comment, bool)>`
  does the work. `comment_as` calls it with `None` and drops the bool.

- [ ] **Step 1: Write the failing test `a_comment_says_it_answered_and_records_via`.** Ask a
  question on a task (as the existing ask_human tests set it up), then POST a comment as a human
  with `x-hyperhq-via: telegram`. Assert `v["answered"] == true` and that the latest audit row's
  detail has `via == "telegram"`. A second comment answers `answered == false`. A comment from a
  service key with the header has no `via`.
- [ ] **Step 2: Run** `cargo test -p hyperhq a_comment_says_it_answered` and expect FAIL.
- [ ] **Step 3: Implement.** `create_comment` takes `HeaderMap`. Set `via` only for
  `ActorKind::Human` (that actor already proved the front secret). Answer
  `#[derive(Serialize)] struct Posted { #[serde(flatten)] comment: store::Comment, answered: bool }`.
- [ ] **Step 4: Run** the test and the existing comment tests, and expect PASS.
- [ ] **Step 5: Commit** `feat(worker): say whether a comment answered a question, and record via`.

### Task 2: Verified Telegram channel, sent-message log

**Files:**
- Create: `crates/hyperhq/src/db/migrations/instance/011_telegram_sent.sql`
- Modify: `crates/hyperhq/src/db/mod.rs` (`INSTANCE_MIGRATIONS`), `crates/hyperhq/src/notify.rs`

**Interfaces:**
- `Channel::Telegram { chat_id: String, #[serde(default)] verified: bool }`.
- `Notifier::send(&self, ch, m) -> anyhow::Result<Option<i64>>`: the Telegram `result.message_id`.
  It returns `None` for other channels or when the answer has no id.
- `Notifier::telegram(&self) -> Option<(String, String)>`: the current `(api_base, token)`.
  `telegram_api` becomes `pub(crate)` so tests can point it at a mock.
- `pub(crate) fn bot_id(token: &str) -> &str`: the part before `:`.
- Table:
  ```sql
  CREATE TABLE telegram_sent (
      bot_id TEXT NOT NULL, chat_id TEXT NOT NULL, message_id INTEGER NOT NULL,
      company TEXT NOT NULL, task_id TEXT, kind TEXT NOT NULL, user_id TEXT NOT NULL,
      sent_ms INTEGER NOT NULL, PRIMARY KEY (bot_id, chat_id, message_id));
  ```
- `deliver` inserts a row after each Telegram send that returned an id. In the same call it
  deletes rows with `sent_ms < now - 30 days`.
- `put_channel` for `telegram`: 404 when there is no row. Otherwise it updates only `enabled`
  and keeps `config`. `delete_channel` for `telegram` writes `instance_audit`
  `telegram.unlink` (detail `{}`).

- [ ] **Step 1: Write failing tests.**
  - `telegram_sends_are_recorded` (in `front.rs` next to the notify-batch test): the mock
    Telegram answers `{"ok":true,"result":{"message_id":7}}`. After `/internal/companies/one/notify`,
    `telegram_sent` has `("TOKEN"-bot id, "42", 7, "one", "t1", "question", uid)`.
  - `telegram_channel_cannot_be_set_by_hand` (Review Focus 5): PUT with `chat_id 999` and
    `verified true` → 404 without a row; with a row → 204, `enabled` changed, config unchanged.
  - Update the existing tests that build `Channel::Telegram` and `send(...).unwrap()`.
- [ ] **Step 2: Run** `cargo test -p hyperhq telegram` and expect FAIL.
- [ ] **Step 3: Implement** the interfaces above.
- [ ] **Step 4: Run** `cargo test -p hyperhq` and expect PASS.
- [ ] **Step 5: Commit** `feat(notify): record Telegram messages sent and lock the chat id to verified links`.

### Task 3: Linking with a deep link

**Files:**
- Create: `crates/hyperhq/src/telegram.rs` (declared in `lib.rs`)
- Modify: `crates/hyperhq/src/front.rs` (`FrontState` gains `pub telegram: crate::telegram::Links`;
  `public_router` merges `telegram::routes()`)

**Interfaces:**
- `Links`: `Mutex<HashMap<String /*code*/, (String /*user_id*/, i64 /*expires_ms*/)>>` plus a
  cached `(token, bot username)`.
- `POST /api/me/channels/telegram/link` (`current_user`, `csrf_ok`) → `{"url": "https://t.me/<username>?start=<code>"}`.
  It gives 400 "Telegram is not set up on this instance" without a token, and 502 when `getMe`
  fails. The code is 32 random bytes as base64url (43 chars). One code per person: a new one
  replaces the old. It lives 10 minutes.
- `pub(crate) async fn link(st: &FrontState, code: &str, chat_id: i64) -> Result<String /*username*/, &'static str>`:
  it consumes the code and writes `{"kind":"telegram","chat_id":"<id>","verified":true}` (enabled)
  for the person. It deletes other people's `telegram` rows with the same `chat_id` and writes
  `instance_audit` `telegram.link` (detail `{}`).

- [ ] **Step 1: Write failing tests in `telegram.rs`.**
  - `a_link_code_links_once` (Review Focus 4): POST link, take the code from `url`, `link(code, 42)`
    succeeds; the row has `verified: true`. The same code fails again. An expired code fails
    (insert one with `expires_ms` in the past).
  - `the_last_link_wins` (Review Focus 3): ada and bob link to chat 42 in turn; only bob's row is left.
  - The mock `getMe` answers `{"ok":true,"result":{"username":"hq_bot"}}`, and the url starts with
    `https://t.me/hq_bot?start=`.
- [ ] **Step 2: Run** `cargo test -p hyperhq telegram::` and expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** and expect PASS.
- [ ] **Step 5: Commit** `feat(telegram): link a Telegram account with a one-time deep link`.

### Task 4: The poll loop and replies

**Files:**
- Modify: `crates/hyperhq/src/telegram.rs`, `crates/hyperhq/src/front.rs` (`serve` spawns
  `telegram::poll_loop(st.clone())`)

**Interfaces:**
- `pub(crate) async fn handle(st: &FrontState, update: &serde_json::Value) -> Option<String>`:
  the reply text for one update, or `None` to stay silent. It follows the order and texts of the
  spec, "Receiving", steps 1–8. The person comes from the verified row with this `chat_id`, whose
  `users` row has `disabled=0 AND directory_missing=0`. The `telegram_sent` row must have
  `user_id` = that person (Review Focus 2). The comment goes to `worker(st, company)` as
  `identity_headers(Caller::User(user))` + `x-hyperhq-via: telegram` + JSON content type. The
  decision kinds that get the "did not decide" line are
  `approval, plan, mail, delivery_review, agent_change`.
- `poll_loop`: `getUpdates` with `offset`, `timeout=25`, `allowed_updates=["message"]` and a
  per-request timeout of 35 s. Each handled update with `Some(text)` gets `sendMessage` with
  `reply_parameters: {message_id}`. The loop sleeps 30 s without a token. Errors back off
  5 s → 60 s; a 409 logs a warning once.

- [ ] **Step 1: Write failing tests** with a mock worker on the socket (as in the notify-batch
  test) that records the request headers and body of `POST /tasks/t1/comments` and answers 201
  `{"answered": true, …}`:
  - `a_reply_becomes_a_comment`: the text is posted with `x-hyperhq-user-id` = ada and
    `x-hyperhq-via: telegram`. The reply mentions the answered question.
  - `a_reply_to_an_approval_says_it_decided_nothing`: the kind is `approval`, so the reply
    contains "did not decide".
  - `strangers_and_old_links_get_help` (Review Focus 1): an unlinked chat and an unverified row
    each get the "not linked" text, and the worker sees nothing.
  - `a_reply_to_someone_elses_message_is_refused` (Review Focus 2).
  - `group_chats_are_ignored`: `chat.type = "group"` → `None`.
  - `no_reply_and_no_text_get_help`.
  - `the_loop_answers_through_the_mock`: one `getUpdates` answer with an update, then
    `sendMessage` is seen with `reply_parameters.message_id`.
- [ ] **Step 2: Run** `cargo test -p hyperhq telegram::` and expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test --workspace` and expect PASS.
- [ ] **Step 5: Commit** `feat(telegram): replies to notifications become task comments`.

### Task 5: UI

**Files:**
- Modify: `web/src/views/Notifications.tsx`, `web/src/views/Costs.test.ts` (holds the channel pane tests)

**Interfaces:**
- `Channel` gains `verified?: boolean`. `FIELDS.telegram` is removed. The Telegram pane:
  - No row: the text "Not connected yet." and a primary **Connect Telegram** button. The button
    POSTs `/api/me/channels/telegram/link`, opens `url` with `window.open(url, "_blank", "noopener")`,
    then reloads the channels every 3 s for up to 10 minutes until a telegram row appears.
  - A row: the toggle, Chat id on a leader line, **Send test** and **Remove** (no Edit). When
    `verified` is false: "Replies need a fresh link." and a **Connect again** button.
  - The toggle PUT sends `{ channel: { kind: "telegram", chat_id }, enabled }`, which the server
    ignores apart from `enabled`.

- [ ] **Step 1: Update the tests in `Costs.test.ts`:** no row → "Connect Telegram"; a verified
  row → no "Connect again"; an unverified row → "Connect again".
- [ ] **Step 2: Run** `(cd web && pnpm test)` and expect FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `(cd web && pnpm test && pnpm typecheck)` and expect PASS.
- [ ] **Step 5: Commit** `feat(web): connect Telegram with a deep link`.

### Task 6: Docs and full check

**Files:** `docs/manual.md` (Telegram rows ~945, Owner setup ~960), `docs/architecture.md`
(§1 background loops, §3 instance db, §7.7, §8.1, §11 notification channel), `TODO.md` (later
slices from the spec).

- [ ] **Step 1: Write the docs.** Manual: connecting, replying, what a reply does (also answers
  open questions, decides nothing), one poller per token and no webhook on the bot.
- [ ] **Step 2: Run** the full "Done" list from Global Constraints and expect all green.
- [ ] **Step 3: Commit** `docs: two-way Telegram in the manual and architecture`.
