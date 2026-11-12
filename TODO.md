# TODO

## Open from the v1 shift (SLEEPLESS-REPORT.md → Next)

- [x] Linux check (vm-hyperhq, Debian 13, 2026-11-11 at `145cd92`): `cargo test --workspace`, clippy, fmt, `pnpm test`/`build` and a release build pass
- [ ] Choose a license
- [x] Sandbox check on the Debian host (`ops/spikes/sandbox-check.sh`): feasible on vm-hyperhq (bwrap 0.12.0)
- [x] Setup wizard and systemd units on vm-hyperhq: `hyperhq setup` end to end with the real CLI; worker `Type=notify` with `WatchdogUSec=1min`, a stopped worker is killed by the watchdog and restarted; exit 78 without restart for sandbox off, `tick_ms` too long and a broken `hyperhq.toml` (worker and front)
- [x] Exit 78 for the remaining start-time config errors: a missing `front_socket_group`, a too-long `run_dir` and unreadable notify secrets (checked on vm-hyperhq)
- [ ] Cutover from Paperclip (`ops/CUTOVER.md`, acceptance checklist in `ops/README.md`)
  - [x] Acceptance checklist on vm-hyperhq (2026-11-11, company `test`): health, watchdog/exit 78, login throttle (429 on the sixth), haiku "Reply with: ok" with its report in the thread (after this fix; before it the run was stopped by its own `set_status done`), file permissions, the view inside a run, restart during a run (`interrupted`, requeued as `resume_after_shutdown`), worker keeps its queue with the front stopped, `admin update`/`rollback`, routine disabled/run now/webhook, password change logs out other sessions
  - [ ] Recheck `/health` snapshot ages after a day of running (instance installed 2026-11-11 10:01 UTC)
  - [ ] Notification channel "Send test" with a real Telegram or SMTP target
  - [ ] Merge-less `GITHUB_TOKEN` check with real `GITHUB_TOKEN` / `GITHUB_TOKEN_NO_MERGE` secrets
  - [ ] An external `/health` monitor (none on vm-hyperhq yet): check that it alarms on `systemctl stop hyperhq-front`
  - [ ] The view inside a run with a project: its repository mounted read-only
- [ ] Release 1.0 (`Release-As: 1.0.0` after the test company's week)

## New

1. [x] **Decide: subscription or API key for agent runs.** Decided 2026-11-12: company and department level only, no per-person credentials. A company keeps an ordered list of API keys and subscription tokens (drag to reorder); runs move to the next one when a credential's credit is used up or it is rate-limited; a department may have its own list (Admin → Claude access, `worker/credentials.rs`). Source: https://code.claude.com/docs/en/legal-and-compliance
2. [ ] **Terminal look for the web UI** (branch `feat/tty-design`). Shared parts and app frame done (panes, hotkey registry, status line, ? help, popups, New task, one route per company section). Inbox ported (list + detail, `toEntries` model, a/x with undo). Board ported (card cursor h/j/k/l, H/L or drag to move with undo, filter on /, phone column strip). Task, Chat, Agents, Docs, Costs, Notifications, Company (split into `web/src/views/company/`) and the terminal login ported too; each view keeps its styles in `web/src/views/<View>.css`. Next: a full walk through every view at desktop and 375px on the merged branch, then a PR.
   Backend gaps the design waits for (also listed in the ? help under "Not yet available"):
   - Live status: no route for running runs or agent status (`store::running_runs` is not routed).
   - Run logs only by 1 s polling, no streaming.
   - Run API without `tokens` / `cost_usd`.
   - Inbox items without `agent_id` (sender avatar).
   - Task title by the agent: the UI sends the description's first words as title (`views/NewTask.tsx` `draftTitle`).
   - Avatar field for agents and people (`worker/store.rs`, `deny_unknown_fields` in `worker/agents.rs`).
3. [ ] **Agent avatars.** Today only the first letter (`views/common.tsx:166`). Needs an avatar field in `worker/store.rs` and the AGENT.md frontmatter (`worker/agents.rs`, `deny_unknown_fields`). Ideas: pixel sprite from hash, ASCII face showing status, block monogram, role figure, poses like Paperclip, fill-level frame, own image dithered, agent designs its own. ~1 day.
4. [ ] **Claude login via web terminal.** xterm.js in the browser, PTY on the server, one `CLAUDE_CONFIG_DIR` per person. Depends on 1. ~2–3 days.
5. [ ] **Remote worker** (variant A): whole worker on another host, sockets forwarded over SSH, one forward user per company. First check whether Tailscale SSH forwards Unix sockets. ~1 day without code, 2–3 days native (TCP + per-company token).

## Ideas (not decided)

- Live output via SSE instead of 1 s polling
- Command line (`:assign @nova 42`, `:pause all`)
- Agent wall: all running agents side by side
- Run replay with jumps to tool calls
- Step into a running run (pause, add a note, resume)
- Status line: budget, rate limit, who is waiting for me
- Morning standup per agent: done, blocked, cost
- Approve or reject straight from the push notification
