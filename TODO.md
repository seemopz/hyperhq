# TODO

## Open from the v1 shift (SLEEPLESS-REPORT.md → Next)

- [x] Linux check (vm-hyperhq, Debian 13, 2026-11-11 at `145cd92`): `cargo test --workspace`, clippy, fmt, `pnpm test`/`build` and a release build pass
- [ ] Choose a license
- [x] Sandbox check on the Debian host (`ops/spikes/sandbox-check.sh`): feasible on vm-hyperhq (bwrap 0.12.0)
- [x] Setup wizard and systemd units on vm-hyperhq: `hyperhq setup` end to end with the real CLI; worker `Type=notify` with `WatchdogUSec=1min`, a stopped worker is killed by the watchdog and restarted; exit 78 without restart for sandbox off, `tick_ms` too long and a broken `hyperhq.toml` (worker and front)
- [x] Exit 78 for the remaining start-time config errors: a missing `front_socket_group`, a too-long `run_dir` and unreadable notify secrets (checked on vm-hyperhq)
- [x] Cutover from Paperclip (`ops/CUTOVER.md`, acceptance checklist in `ops/README.md`): HyperHQ goes fresh onto vm-hyperhq with the company `home`; the try-out instance (company `test`) is removed first
  - [x] Acceptance checklist on vm-hyperhq (2026-11-11, company `test`): health, watchdog/exit 78, login throttle (429 on the sixth), haiku "Reply with: ok" with its report in the thread (after this fix; before it the run was stopped by its own `set_status done`), file permissions, the view inside a run, restart during a run (`interrupted`, requeued as `resume_after_shutdown`), worker keeps its queue with the front stopped, `admin update`/`rollback`, routine disabled/run now/webhook, password change logs out other sessions
  - [x] Recheck `/health` snapshot ages after a day of running on the fresh instance (2026-11-20, after 5 days: both about 44 min, limit 6 h; snapshots every 6 h, journal clean)
  - [x] Notification channel "Send test" with a real target (2026-11-16): Telegram test and a real ask_human notification arrived; e-mail test sent over SMTP port 465 (delivered, confirmed 2026-11-22)
  - [x] Merge-less `GITHUB_TOKEN` check with real secrets (2026-11-16): without `may_merge` the merge answers 403, with it 200; same through the `github` connector
  - [x] An external `/health` monitor (2026-11-20): Uptime Kuma on another host alarms on `systemctl stop hyperhq-front`; /health unreachable, worker keeps running
  - [x] The view inside a run with a project (2026-11-16): the repository is a writable clone per task on branch `task/<id>` (by design; agents push their branch), not read-only
  - [x] Re-run `cargo test -p hyperhq --test e2e -- --ignored smoke` with a logged-in CLI (2026-11-20, claude 2.1.312, local checkout: passed): confirms the `mcp__hyperhq__*` allow rule (#71) keeps auto mode from refusing HyperHQ tools
- [ ] Release 1.0 (`Release-As: 1.0.0` after the test company's week)

## New

- [ ] **Agents deploy pull request builds here** (`hyperhq-update --pr`, ops/README.md, Pull request builds). Left for the owner:
  - GitHub token on the host: add **Actions: Read-only** to `/etc/hyperhq/github.token`.
  - HyperGate: this host as a target whose user may run `sudo hyperhq-update`, command timeout ≥ 5 min; then `servers: [<target>]` in Forge's AGENT.md.
  - First deploy through the gate not tried yet: whether the asking run's end during the worker restart and the wake afterwards go as described.
- [ ] **Shared Cargo build dir per agent** (`agents/<id>/cargo-target`): only for local runs. Mac runner jobs still build into the task's `target/`; a runner-side dir would need a Seatbelt write rule and its own size cap. Runs of one agent on several tasks at once wait for each other's Cargo lock.
- [ ] **Tasks as sessions, left open after step 1** (spec §6.4):
  - Not tried with the real CLI yet: a resumed run in the bwrap sandbox, with the transcript put back into its fresh `claude-config/` (does `--resume` find it, and does the CLI keep the session id?). Run it on the test VM before relying on it.
  - Runs on a Mac runner always start fresh: the runner would have to upload `claude-config/projects/` with the results and get it back in the next job.
  - Kept transcripts of a reassigned task stay until the task folder is cleaned up.
  - Steer (step 2): the real-CLI test `smoke_real_claude_steer` has not run yet (no CLI login in the developer sandbox); run `cargo test -p hyperhq --test e2e -- --ignored smoke` once. Seen on 2.1.337 without a login: the echo keeps HyperHQ's `uuid`, and a message sent during a turn gets a turn of its own after it.
- [ ] **Project removal, left open** (design `docs/superpowers/specs/2026-12-02-project-archive-delete-design.md`):
  - Not tried in a running app yet (deleting with a queued run in both modes, moving a task with kept results, the department page with archived projects).
1. [x] **Decide: subscription or API key for agent runs.** Decided 2026-11-12: company and department level only, no per-person credentials. A company keeps an ordered list of API keys and subscription tokens (drag to reorder); runs move to the next one when a credential's credit is used up or it is rate-limited; a department may have its own list (Admin → Claude access, `worker/credentials.rs`). Source: https://code.claude.com/docs/en/legal-and-compliance
2. [ ] **Terminal look for the web UI** (branch `feat/tty-design`). Shared parts and app frame done (panes, hotkey registry, status line, ? help, popups, New task, one route per company section). Inbox ported (list + detail, `toEntries` model, a/x with undo). Board ported (card cursor h/j/k/l, H/L or drag to move with undo, filter on /, phone column strip). Task, Chat, Agents, Docs, Costs, Notifications, Company (split into `web/src/views/company/`) and the terminal login ported too; each view keeps its styles in `web/src/views/<View>.css`. Walked on 2026-11-12 (every route and popup at 1280 and 375px: scripted overflow check plus screenshots); live status, tokens and cost per run, inbox sender and `set_title` are in.
   Still open:
   - [x] Agent avatars show blocked (2026-11-30): `GET /agents` sends `blocked` (assigned a task in status blocked), `agentState` in `web/src/bot.ts` picks running › blocked › paused › idle. People got their initial in a colour of their name (one of the bot hues) instead of a pixel face, decided 2026-11-20.
3. [x] ~~**Claude login via web terminal.**~~ Dropped 2026-11-18, superseded by 1: a `claude setup-token` token pasted into Admin → Claude access does the job. A Paperclip-style CLI login on the server would not reach sandboxed runs (each gets a fresh `CLAUDE_CONFIG_DIR`), and copying its OAuth login into parallel runs breaks when one refreshes the token.
4. [x] **Remote hosts** (replaces "remote worker, variant A", decided 2026-11-19): agents tied to SSH hosts by label (first a Mac with Xcode), probed every 30 s, runs wait for a usable host and pause when it goes away, Mac set up with `ops/mac-host-setup.sh` (design `docs/superpowers/specs/2026-11-19-remote-hosts-design.md`). Tailscale SSH was ruled out: it forwards Unix sockets only under the login user's home, `/tmp` or `/run/user/<uid>`. Still open:
   - Try it on a real Mac: the setup script, whether the Simulator boots over SSH for a user without a graphical session, and watching the agent live (Screen Sharing into its own session through an SSH tunnel).
   - [x] On the server (2026-12-02, test VM): `ssh -F …` inside bubblewrap, and the probe under the worker unit's hardening, both with a successful login over loopback and a real run (details in `docs/HANDOFF.md`).
   - [x] Done 2026-11-20: "waiting for host" as the dashboard's queue reason; a task bound to the host its first run got per label (`task_hosts`); the 2026-11-19 review minors.
   - A bound task waits for its host however long it is gone; the only way out is deleting the host or removing the label from it. Consider a "move to another host" action if that hurts.
   - [x] A data dir with a `'` in its path broke `GIT_SSH_COMMAND`/`RSYNC_RSH`: the `'` is now written as `'"'"'`, which `sh` and rsync both read (2026-12-02).
5. [x] **Pick a design.** 2026-11-17: the tty rework (#54) is merged, with key symbols and the nav search taken over from the fresh design; #59 is closed.
6. [x] **Open points from the 2026-11-16 live test** (fixed items are in PRs #52–#83; state in `docs/HANDOFF.md`):
   - [x] The `github` connector exposes every default toolset (incl. `delete_repository`): the preset now sends `default,actions` and excludes `delete_repository`.
   - [x] A passing auth error marks a valid credential refused until someone clicks "Use again" or replaces it (#78): a refused credential is now tried again every 30 minutes.

5. [ ] **Onboarding guide (Hypi) leftovers** (branch `feat/onboarding-guide`, review minors):
   - Progress is per browser (`localStorage`); move it to a per-member column if the tour showing again on a new device annoys people.

6. [x] **Dashboard step 2: timeline.** One lane per agent and person for today, 7 d or 30 d: runs as bars (done, running, waiting for a person, failed), decisions by people as marks, a "now" line; a click opens the run protocol; key `t`. The approved design has it (artifact WxcBBbF85AwKxzNWrpTZVD, `project/Main.dc.html`). Also left out of step 1: j/k/enter/a on the attention list (done).
   - [x] Tokens and the last tool of a running run on the dashboard (the scheduler keeps them in memory, `/live` returns them).
   - [x] "blocks N more" on a failed task (`blocks` in `GET /tasks`).
   - [x] Gate decisions and delivery reviews on the timeline, read from the audit log (`gate.decide`, `task.release`). Gate requests decided at the gate itself have no decider and stay off.
   - [x] The design's open-question mark on a person's lane: a question has no addressee (`inbox.user_id` is empty), so it goes on the lane of the person who created the task (who is notified of it), at the window's left edge when it was asked earlier; on a task an agent created it stays off.
7. [ ] **Remote runner on macOS**: the agent's CLI runs on the Mac itself (native Read/Edit there). Designed 2026-11-22 in `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md` (Tart VM, runner dials out, Seatbelt sandbox per run). Implementation in eight slices, one PR each (`docs/superpowers/plans/2026-11-22-mac-remote-runner.md`), ~11.5 days plus the spike on the VM.
   - [x] S1 seams: `supervise` over any `Process`, run paths rendered per `Place`, `mcp-stdio --url`, the front lets run tokens reach `mcp/tools` and `mcp/call`
   - [x] S2a runner records: `runners` table, pairing code → runner token (`ghq_rp_`/`ghq_rk_`, front passes them to `runner/*` only), `runner/poll` heartbeat, `run_on:` in AGENT.md (runs wait "waiting for runner <label>", chats refused until S2b)
   - [x] S2b remote runs: the scheduler sends `run_on` runs (and every run of a task bound to a runner) to a usable runner; job, stream, stop, exit, results and memory uploads over `runner/*`; a quiet runner's runs requeue without an attempt and wait for it; chats on runners; run tokens from outside only for runner runs
   - [x] S3 `hyperhq runner --no-sandbox`: polls, fetches jobs, writes the run folder, clones the task's repository, runs the CLI, streams back, applies stops and input, uploads results and memory, reports the exit; stops its runs after 120 s without the server and uploads when back.
   - [x] S4a Seatbelt: each run on a runner goes through `sandbox-exec` with a profile rendered on the server (own folders writable, other runs, the token and `.ssh` closed, `.claude` unwritable, signals inside); the runner self-checks the sandbox at start and takes no work if it fails; pinned CLI versions from `/usr/local/hyperhq/cli`, a runner without the pinned one waits; Xcode and screen notes in the briefing; a macOS CI job runs the real sandbox
   - [x] Spike on hq-ios (`docs/spikes/mac-runner-vm.md`, 2026-11-29): the launcher concept works. Four results contradicted the spec; the owner decided and the spec is updated
   - [x] S4b-1 fixes from the spike (profile, fixed tool paths, PATH and caches of runs, one runner, leftover CLIs, agent note)
   - [x] S4b-2 launcher app, clean runner stop, cleanup after a run (`hyperhq-procs`, off unless `runner.toml` turns it on), a limit on repeated host-loss requeues, results over 2 MB, macOS release asset; tested on hq-ios with the real runner (a script stood in for the `claude` CLI)
   - [x] S5 sudo approvals: `request_sudo` on runners (an admin allows one run of one command, the call waits 4 minutes, a later yes wakes the agent), root helper `hyperhq runner --root` with its own token (`ghq_rr_`), a command goes out at most once and stops with its run, the cleanup waits for it, "agents may sudo" (one run at a time, no sudoers rule). Tested on the VM, with one run of the real `claude` CLI (plan 5.8)
   - [x] S5 open points: late root polls count for nothing, a person's no answers the same command for a day, no new run while an ended run's command is stopped (what is left: plan, Task 5.7 "Known limits")
   - [x] S5b `hyperhq ui`: agents on a runner read, click and type through the Accessibility API (Swift helper `mac/ui`); tested on the VM with a stand-in for the CLI
   - [x] Decided (2026-12-02): S5b ships without clicks in the iOS Simulator; `xcodebuild test` and screenshots stay the way for iOS. `hyperhq ui` does not reach into it on its own: the elements appear only after an unsandboxed client has read Device Hub once (cause not found, `docs/spikes/mac-runner-vm.md`)
   - [x] S6 `hyperhq mac setup|open|start|stop|pause|status|password|reset|upgrade|remove`: built and tested against fake `tart`/`ssh`/`security`/`sudo` only, **not yet run on a real VM** (plan 6.8). The server unbinds a runner's tasks when a fresh VM pairs; the runner truncates its log
   - [ ] S6 on the VM (plan 6.8), including the root helper changes of #139, which never ran there
   - [ ] A runner whose token was revoked does not pair again through `hyperhq mac setup`; until then `reset`
   - [ ] `mac`: pin the Xcode images by digest, and the CLI by a checksum that does not come from the registry
   - [ ] S7 runners page and docs, with the "agents may sudo" switch (the client has none)
   - [ ] Try the runner in a VM with SIP on (owner, 2026-12-02: not required for now)
   - [ ] Setup self-test: the runner takes a screenshot and reads its own window, then reports "ready"; also brings up the window-picker prompt during setup

## From the Paperclip comparison (2026-11-17)

- [x] **Company-wide full-text search** over tasks, comments, documents and results (SQLite FTS5), reachable from the nav search (`f`, ⌘K), which today matches sections, agents and task titles only. ~1–2 days.
- [ ] **Chat with agents over Telegram (later Slack/Discord)**: reply to a notification to answer a question or decide an approval, or start a chat. Done for Telegram. ~2–3 days.
  - [x] Replying to a notification posts a comment as the person, which also answers an open question (slice 1, `docs/telegram-chat.md`)
  - [x] Approvals over Telegram: inline buttons decide approvals, plans and mail drafts through the `…/decide` routes; the notification carries the id (slice 2, `docs/telegram-chat.md`)
  - [x] Buttons for gate requests, agent changes and delivery reviews (slice 3, `docs/telegram-chat.md`); an agent change only when it widens nothing
  - [x] Messages without a reply answer the person's single open question; with several the bot asks which one, with buttons (slice 4, `docs/telegram-chat.md`)
  - [x] Chat with an agent from Telegram: `/chat`, `/stop`, one open chat per person (slice 5, `docs/telegram-chat.md`)
  - [x] Persist the poll offset (2026-11-30): `telegram_poll` per bot, written before an update is handled (migration 014)
  - [x] Telegram slice 1 leftovers (branch `fix/telegram-leftovers`): the review bugs and test gaps, plus re-checking the LDAP role before a Telegram reply, unlinking Telegram on a password change and ending the repeat window when a question is answered. Left as they are (reasons in the PR): the link hook in every channel pane (it does nothing until Connect is clicked).
- [x] **Dashboard** (step 1; the timeline is item 6 above): one page with what runs now, what waits or hangs, what finished today and the budget state, plus a timeline of runs and status changes. Overlaps the ideas "Agent wall" and "Morning standup". ~2 days.
- [x] **Create a sub-task by hand** in the task view (today only agents create them via `create_subtask`).
- [x] File upload on tasks (2026-12-02, design `docs/superpowers/specs/2026-12-02-task-file-upload-design.md`)
- [ ] **Tool proxies** (design draft `docs/superpowers/specs/2026-12-15-tool-proxy-design.md`, open questions there): strong credentials (first `GITHUB_TOKEN`) stay in the vault, runs reach the service through HyperHQ, rules per call (allow, ask first, deny) with an audit row each. Step 1 the MCP proxy for `http` connectors (`github` first), step 2 `git push` through HyperHQ with ref rules. ~2 weeks for both. Would supersede the per-tool connector permissions below and the `GITHUB_TOKEN_NO_MERGE` twin.
- [ ] *Low priority (dropped for now, 2026-11-17):* **Per-tool connector permissions**: each connector tool is allowed, ask first or off. Covers the `github` toolset point above (`delete_repository`). ~1–2 days. Brainstormed so far:
  - Tool names: a curated list for the `github` preset plus names learned from runs (the CLI's `init` event, else `tool_use` calls; check whether `init` lists deferred MCP tools).
  - Tools without an entry behave as today (no rule, auto mode decides).
  - Leaning towards rules in the run's `settings.json` (`mcp__<connector>__<tool>` in `deny`/`ask`/`allow`, next to `agents::permission_rules`); "ask first" then reuses the approval card. Alternatives weighed: GitHub's `X-MCP-Tools` header (GitHub only, no "ask"), an own MCP proxy (weeks).

## Ideas (not decided)

- ~~Live output via SSE instead of 1 s polling~~ Dropped 2026-11-20: the CLI emits whole messages and tool calls seconds apart (no `--include-partial-messages`), so SSE would save under a second against 1 s polling that only runs while a log is open. Worth it only together with token-by-token output.
- Chat answers word by word (`--include-partial-messages`). Since 2026-12-06 a chat shows the agent's steps (text between tool calls, tool calls) while it works; only the answer itself still arrives whole.
- Command line (`:assign @nova 42`, `:pause all`)
- Agent wall: all running agents side by side
- Run replay with jumps to tool calls
- Step into a running run (pause, add a note, resume)
- Status line: budget, rate limit, who is waiting for me
- Morning standup per agent: done, blocked, cost
- Approve or reject straight from the push notification
