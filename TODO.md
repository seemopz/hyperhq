# TODO

## Open from the v1 shift (SLEEPLESS-REPORT.md → Next)

- [ ] Linux check on vm-devbox: `cargo test --workspace` and a release build
- [ ] Choose a license
- [ ] Sandbox check on the Debian host (`ops/spikes/sandbox-check.sh`)
- [ ] Cutover from Paperclip (`ops/CUTOVER.md`, acceptance checklist in `ops/README.md`)
- [ ] Release 1.0 (`Release-As: 1.0.0` after the test company's week)

## New

1. [ ] **Decide: subscription or API key for agent runs.** Own subscription login in the unmodified CLI is allowed; one login shared by several people is not; automated runs under a subscription are a grey area. Compliant route: API key from the Console for agent runs, Team seats with `forceLoginOrgUUID` for people. Source: https://code.claude.com/docs/en/legal-and-compliance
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
6. [ ] **Setup wizard stores the probe token.** Once PR #8 (`hyperhq setup`) is on `main`: also write the token it asks for to `cli-probe.token` (`cli::set_probe_token`), so the System view can install CLI updates without a second entry.
7. [ ] **Show `directory_missing` to admins.** `GET /api/users` and the Members view show "missing from the directory", so an admin can see why a directory person cannot sign in.

## Ideas (not decided)

- Live output via SSE instead of 1 s polling
- Command line (`:assign @nova 42`, `:pause all`)
- Agent wall: all running agents side by side
- Run replay with jumps to tool calls
- Step into a running run (pause, add a note, resume)
- Status line: budget, rate limit, who is waiting for me
- Morning standup per agent: done, blocked, cost
- Approve or reject straight from the push notification
