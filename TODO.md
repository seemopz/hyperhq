# TODO

## Open from the v1 shift (SLEEPLESS-REPORT.md → Next)

- [x] Linux check (vm-hyperhq, Debian 13, 2026-11-11 at `145cd92`): `cargo test --workspace`, clippy, fmt, `pnpm test`/`build` and a release build pass
- [ ] Choose a license
- [x] Sandbox check on the Debian host (`ops/spikes/sandbox-check.sh`): feasible on vm-hyperhq (bwrap 0.12.0)
- [x] Setup wizard and systemd units on vm-hyperhq: `hyperhq setup` end to end with the real CLI; worker `Type=notify` with `WatchdogUSec=1min`, a stopped worker is killed by the watchdog and restarted; exit 78 without restart for sandbox off, `tick_ms` too long and a broken `hyperhq.toml` (worker and front)
- [x] Exit 78 for the remaining start-time config errors: a missing `front_socket_group`, a too-long `run_dir` and unreadable notify secrets (checked on vm-hyperhq)
- [ ] Cutover from Paperclip (`ops/CUTOVER.md`, acceptance checklist in `ops/README.md`): HyperHQ goes fresh onto vm-hyperhq with the company `home`; the try-out instance (company `test`) is removed first
  - [x] Acceptance checklist on vm-hyperhq (2026-11-11, company `test`): health, watchdog/exit 78, login throttle (429 on the sixth), haiku "Reply with: ok" with its report in the thread (after this fix; before it the run was stopped by its own `set_status done`), file permissions, the view inside a run, restart during a run (`interrupted`, requeued as `resume_after_shutdown`), worker keeps its queue with the front stopped, `admin update`/`rollback`, routine disabled/run now/webhook, password change logs out other sessions
  - [ ] Recheck `/health` snapshot ages after a day of running on the fresh instance
  - [x] Notification channel "Send test" with a real target (2026-11-16): Telegram test and a real ask_human notification arrived; e-mail test sent over SMTP port 465 (delivery to be confirmed by the user)
  - [x] Merge-less `GITHUB_TOKEN` check with real secrets (2026-11-16): without `may_merge` the merge answers 403, with it 200; same through the `github` connector
  - [ ] An external `/health` monitor: check that it alarms on `systemctl stop hyperhq-front` (front stop itself checked: /health unreachable, worker keeps running)
  - [x] The view inside a run with a project (2026-11-16): the repository is a writable clone per task on branch `task/<id>` (by design; agents push their branch), not read-only
  - [ ] Re-run `cargo test -p hyperhq --test e2e -- --ignored smoke` with a logged-in CLI: confirms the `mcp__hyperhq__*` allow rule (#71) keeps auto mode from refusing HyperHQ tools
- [ ] Release 1.0 (`Release-As: 1.0.0` after the test company's week)

## New

1. [x] **Decide: subscription or API key for agent runs.** Decided 2026-11-12: company and department level only, no per-person credentials. A company keeps an ordered list of API keys and subscription tokens (drag to reorder); runs move to the next one when a credential's credit is used up or it is rate-limited; a department may have its own list (Admin → Claude access, `worker/credentials.rs`). Source: https://code.claude.com/docs/en/legal-and-compliance
2. [ ] **Terminal look for the web UI** (branch `feat/tty-design`). Shared parts and app frame done (panes, hotkey registry, status line, ? help, popups, New task, one route per company section). Inbox ported (list + detail, `toEntries` model, a/x with undo). Board ported (card cursor h/j/k/l, H/L or drag to move with undo, filter on /, phone column strip). Task, Chat, Agents, Docs, Costs, Notifications, Company (split into `web/src/views/company/`) and the terminal login ported too; each view keeps its styles in `web/src/views/<View>.css`. Walked on 2026-11-12 (every route and popup at 1280 and 375px: scripted overflow check plus screenshots); live status, tokens and cost per run, inbox sender and `set_title` are in.
   Still open (also listed in the ? help under "Not yet available"):
   - Avatars for people (agents have pixel bots, `web/src/bot.ts`); agent avatars show blocked once a live source has it (`status` prop of `Avatar`).
3. [x] ~~**Claude login via web terminal.**~~ Dropped 2026-11-18, superseded by 1: a `claude setup-token` token pasted into Admin → Claude access does the job. A Paperclip-style CLI login on the server would not reach sandboxed runs (each gets a fresh `CLAUDE_CONFIG_DIR`), and copying its OAuth login into parallel runs breaks when one refreshes the token.
4. [x] **Remote hosts** (replaces "remote worker, variant A", decided 2026-11-19): agents tied to SSH hosts by label (first a Mac with Xcode), probed every 30 s, runs wait for a usable host and pause when it goes away, Mac set up with `ops/mac-host-setup.sh` (design `docs/superpowers/specs/2026-11-19-remote-hosts-design.md`). Tailscale SSH was ruled out: it forwards Unix sockets only under the login user's home, `/tmp` or `/run/user/<uid>`. Still open:
   - Try it on a real Mac: the setup script, whether the Simulator boots over SSH for a user without a graphical session, and watching the agent live (Screen Sharing into its own session through an SSH tunnel).
   - The dashboard's queue reason does not show "waiting for host" yet (`waiting_for_hosts` in `GET /queue`).
   - A task is not bound to one host: with two hosts sharing a label, a retry may land on the other one.
   - Never run on the server: `ssh -F …` inside bubblewrap on Debian, and the probe under the worker unit's hardening (needs the test VM).
   - Review minors (2026-11-19): a host save starts a probe round at once, so the two failures that count as "lost" can be milliseconds apart; members see the probe error, which usually names the address; a chat that loses the host race between `chat_send` and `start_chat` answers 500 instead of a refusal; a gate's `token_secret` may name `HOST_KEY_*` and the secrets page lets an admin overwrite one without a warning; a `data_dir` with spaces breaks the run's ssh config (paths unquoted); port 0 is accepted; `POST /hosts/{name}/key` reads and writes in two transactions.
5. [x] **Pick a design.** 2026-11-17: the tty rework (#54) is merged, with key symbols and the nav search taken over from the fresh design; #59 is closed.
6. [ ] **Open points from the 2026-11-16 live test** (fixed items are in PRs #52–#83; state in `docs/HANDOFF.md`):
   - The `github` connector exposes every default toolset (incl. `delete_repository`); consider `--toolsets` in presets.
   - A passing auth error marks a valid credential refused until someone clicks "Use again" or replaces it (#78); consider retrying a refused credential after a while.

5. [ ] **Onboarding guide (Hypi) leftovers** (branch `feat/onboarding-guide`, review minors):
   - Two tabs: no `storage` listener, so a second tab shows Hypi's old state until it reloads (writes already read before they write).
   - A toast sits on the same spot as Hypi and covers its buttons for its 6 s.
   - Progress is per browser (`localStorage`); move it to a per-member column if the tour showing again on a new device annoys people.

6. [x] **Dashboard step 2: timeline.** One lane per agent and person for today, 7 d or 30 d: runs as bars (done, running, waiting for a person, failed), decisions by people as marks, a "now" line; a click opens the run protocol; key `t`. The approved design has it (artifact WxcBBbF85AwKxzNWrpTZVD, `project/Main.dc.html`). Also left out of step 1: j/k/enter/a on the attention list (done).
   - [x] Tokens and the last tool of a running run on the dashboard (the scheduler keeps them in memory, `/live` returns them).
   - [x] "blocks N more" on a failed task (`blocks` in `GET /tasks`).
   - [x] Gate decisions and delivery reviews on the timeline, read from the audit log (`gate.decide`, `task.release`). Gate requests decided at the gate itself have no decider and stay off.
   - [ ] The design's open-question mark on a person's lane is missing: a question has no addressee (`inbox.user_id` is empty); the hatched bar on the agent's lane shows the wait.
7. [ ] **Remote runner on macOS**: the agent's CLI runs on the Mac itself (native Read/Edit there), on top of the remote hosts. First: how to sandbox a run on macOS (no bubblewrap). ~4–6 days.

## From the Paperclip comparison (2026-11-17)

- [x] **Company-wide full-text search** over tasks, comments, documents and results (SQLite FTS5), reachable from the nav search (`f`, ⌘K), which today matches sections, agents and task titles only. ~1–2 days.
- [ ] **Chat with agents over Telegram (later Slack/Discord)**: reply to a notification to answer a question or decide an approval, or start a chat. Today Telegram only notifies. ~2–3 days.
  - [x] Replying to a notification posts a comment as the person, which also answers an open question (slice 1, `docs/telegram-chat.md`)
  - [ ] Approvals over Telegram: inline buttons (Approve / Reject) decided through the `…/decide` routes; the notification must carry the approval/plan/mail id
  - [ ] Messages without a reply: answer the person's single open question, or ask which one
  - [ ] Chat with an agent from Telegram (`chat_send`), one chat per Telegram conversation
  - [ ] Persist the poll offset, if duplicates after a crash show up in practice
  - [ ] Telegram slice 1 leftovers:
    - A `getUpdates` 2xx answer without a `result` array makes the loop spin without sleeping
    - DB errors in `handle` give misleading "can't reply" / "not linked" texts
    - Every `link()` error shows "expired"
    - A refused link (disabled person, DB error) still spends the code
    - The "bad token" warning resets on a new bot id, not a new token: a second wrong token for the same bot logs no new warning
    - A worker timeout can still post the comment late while the person is told it failed
    - The linking UI's polling and `window.open` have no unit tests
    - The `getMe` failure log prints `Ok("…")`
    - Test gaps: no 502 test; the new-code test ignores POST statuses; the audit test only counts rows
    - No test of the 403/404 reply or of `x-hyperhq-front` / `content-type`
    - `handle` re-reads the token
    - The link hook runs in every channel pane, and an abandoned flow polls for 10 min
    - `bot_id` is read after `send`
    - `PUT` validates `chat_id` before the telegram branch
    - Channel delete and its audit are not one transaction
    - [ ] Re-check the LDAP role before posting a Telegram reply (look up the person in LDAP, push `/members/{id}/sync` when it changed)
    - [ ] Unlink Telegram when other sessions are revoked (password change)
    - [ ] Reset the 1-hour notification dedup when a question is answered, so a follow-up question reaches Telegram
- [x] **Dashboard** (step 1; the timeline is item 6 above): one page with what runs now, what waits or hangs, what finished today and the budget state, plus a timeline of runs and status changes. Overlaps the ideas "Agent wall" and "Morning standup". ~2 days.
- [x] **Create a sub-task by hand** in the task view (today only agents create them via `create_subtask`).
- [ ] *Low priority (dropped for now, 2026-11-17):* **Per-tool connector permissions**: each connector tool is allowed, ask first or off. Covers the `github` toolset point above (`delete_repository`). ~1–2 days. Brainstormed so far:
  - Tool names: a curated list for the `github` preset plus names learned from runs (the CLI's `init` event, else `tool_use` calls; check whether `init` lists deferred MCP tools).
  - Tools without an entry behave as today (no rule, auto mode decides).
  - Leaning towards rules in the run's `settings.json` (`mcp__<connector>__<tool>` in `deny`/`ask`/`allow`, next to `agents::permission_rules`); "ask first" then reuses the approval card. Alternatives weighed: GitHub's `X-MCP-Tools` header (GitHub only, no "ask"), an own MCP proxy (weeks).

## Ideas (not decided)

- ~~Live output via SSE instead of 1 s polling~~ Dropped 2026-11-20: the CLI emits whole messages and tool calls seconds apart (no `--include-partial-messages`), so SSE would save under a second against 1 s polling that only runs while a log is open. Worth it only together with token-by-token output.
- Command line (`:assign @nova 42`, `:pause all`)
- Agent wall: all running agents side by side
- Run replay with jumps to tool calls
- Step into a running run (pause, add a note, resume)
- Status line: budget, rate limit, who is waiting for me
- Morning standup per agent: done, blocked, cost
- Approve or reject straight from the push notification
