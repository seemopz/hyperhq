# Sleepless shift: guildhq-v1

Branch `sleepless/2026-10-27` from `docs/workbench-design` · started 2026-10-27 23:01 · ends when the user says stop

## Summary

_Interim, 2026-10-28 14:30 (shift started 2026-10-27 23:01; no restarts; the session sat idle from about 05:05 to 09:05)._

GuildHQ went from an approved design to a feature-complete implementation of every milestone in the plan (M0–M9): a Rust binary (front + one worker per company) with SQLite, a React web UI, a fake `claude` CLI for tests, systemd units, an install script, update/rollback and a cutover runbook. After that, a spec-vs-code check found 14 gaps (mostly UI for API that existed); all are closed, among them routines, project rights, budgets, the audit log, passwords, project connectors, a reviewer-then-person review gate, an API-key fallback during rate limits and per-company CLI pins. 303 commits on `sleepless/2026-10-27`, about 35,000 lines in `crates/`, `web/`, `ops/` and the docs, 301 Rust tests (one more against the real CLI) and 8 web tests, all green; clippy and rustdoc clean. Every API route and every agent tool is called by a test, and every external integration (webhook, Telegram, Web Push, SMTP, LDAP, Nextcloud Deck and WebDAV, Torwart) runs against a fake server; for Deck, WebDAV, LDAP (LLDAP) and Telegram the calls were also checked against the real API's documentation, which found three bugs. Web Push and SMTP go through libraries (`web-push-native`, `lettre`); Torwart follows GuildHQ's own interface document. Every milestone and every later batch was reviewed by fresh subagents, plus a cross-milestone security audit, a reliability audit (months of operation), a UI–API contract check, a review of the web UI's state handling, a concurrency review of the backend, an ops-docs check, a bug hunt in the modules no review had covered, a dependency audit and a second security review of everything after the first audit — which found that an agent could make the worker's own git run a command outside the sandbox; task repositories were redesigned (one clone per task, the shared repository read-only in runs) and that redesign reviewed again. All findings are fixed (see Findings). A user manual (`docs/manual.md`) and an architecture blueprint (`docs/architecture.md`) exist; CI and release-please are set up for the first push. Nothing was pushed: there is no remote yet. What still needs the owner: the Linux sandbox check on the Debian host, the repository and license, and real accounts for Telegram, SMTP, LDAP, Nextcloud, Web Push and Torwart. Webhook, Telegram, Web Push, both SMTP paths, the Nextcloud mirror, Torwart and the LDAP sign-in are tested against fake servers (the LDAP fake was written last, a minimal BER server); its defaults match LLDAP's documented integrations (bind as `uid=…,ou=people`, filter `(|(uid=…)(mail=…))`, groups `cn=…,ou=groups`, `memberOf`), and the display name now falls back to `cn`, where LLDAP keeps it per Authelia's guide. That LLDAP returns `memberOf` on user entries is documented only indirectly; the test company shows it.

## Plan

Source: owner's prompt ("get as close to 1.0 as possible, plan and create tasks yourself"). Tasks are the milestones of `docs/superpowers/plans/2026-10-27-guildhq.md`.

1. Write the implementation plan (roadmap M0–M9, detailed M0/M1).
2. M0 spikes that need no production host: real CLI fixtures (Task 0.1), config isolation recipe (Task 0.3), sandbox check script + docs (Task 0.2 without running it on `vm-agents`).
3. M1 runtime core, Tasks 1.1–1.12.
4. M2 detailed plan, then implementation.
5. M3 detailed plan, then implementation.
6. Further milestones in order (M4 code parts without deploy, M5 UI, …).
7. Quality work.

## Done

| Item | Commits |
|---|---|
| Implementation plan (roadmap M0–M9, detailed M0/M1) | `97feb5f` |
| M0: real CLI fixtures, config-isolation recipe, sandbox check script (not run on a host) | `5d90f5f` |
| M1 1.1–1.2: workspace, config, SQLite schemas | `c1c28b6` |
| M1 1.3: fake claude CLI with 15 scenarios | `10f6fd0` |
| M1 1.4: stream-json parser (structured fields only) | `a73e94b` |
| M1 1.5/1.6/1.8: supervisor (SIGINT first, hang detection), briefing, retry policy | `09ffa33` |
| M1 1.7/1.9: durable queue, limits, coalescing, rate-limit pause, restart recovery | `3959946` |
| M1 1.10/1.11: worker API over Unix socket, front with proxy, /health, pause fan-out | `4e65c26` |
| M1 1.12: e2e suite with real processes; real-CLI smoke test passed once | `ab481f4` |
| M2 detailed plan | `8772dd5` |
| M2 2.1/2.2: local users, sessions, login throttling, authenticated proxy, CSRF rule | `528b638`, `8a709de` |
| M1 review (subagent): 11 of 12 findings fixed, 105 tests green | `a22b98e` |
| M2 2.3/2.4: roles, project rights, append-only audit, projects, mission, goals, goal chain in briefing | `b4b109a` |
| M2 2.5: sub-tasks, dependencies with cycle check, automatic wakes | `815e6a1` |
| M2 2.6: agents as AGENT.md with revisions, restore, reporting lines, pause | `f58d4bd` |
| M2 2.7/2.8: scoped service keys, @mention wakes | `735f71e` |
| M3 plan | `e9c98b9` |
| M3 3.1/3.2: per-run token, MCP tools on the worker socket, `guildhq mcp-stdio` bridge; real-CLI smoke passes with the MCP server | `82cbe86` |
| M2 review (subagent): all 11 findings fixed, 140 tests green | `094ba7c`, `f4b27aa` |
| M3 3.3–3.5: questions and approvals through the inbox without holding run slots, permission rules per run, agent change proposals | `eb9aae5` |
| M3 3.6: fake CLI calls the real MCP bridge; e2e for delegation, questions, approvals | `f899ebd` |
| M3 review (subagent): all 11 findings fixed | `08368e6` |
| M4 plan | `9d6fee1` |
| M4 4.2: encrypted secrets (XChaCha20-Poly1305), only listed secrets per run, removed after | `fc5ac02` |
| M4 4.4: per-agent auto-memory directory + API | `e01cf81` |
| M4 4.3: git worktree per task, folder links, results kept, cleanup after 14 days | `54ea414` |
| M4 4.1: bubblewrap per run (Linux, `sandbox = "bwrap"`), MCP-only worker socket | `c1f132a` |
| M4 4.5/4.6: pinned CLI with probe and rollback; systemd units, tmpfiles, install script, runbook | `9166f46` |
| M4 review (subagent): all 11 findings fixed | `9271d92` |
| M5 plan; front serves the web app | `ae7871a`, `78202d1` |
| M5 web UI (React): login, inbox, board, task thread with live run protocol, agents with org chart and AGENT.md editor, company page; checked in the browser at desktop and 375 px | `f898ece` |
| M6 plan | `8b91e49` |
| M6: tokens and cost per run, monthly budgets (warn 80 %, hold at 100 %), cost dashboard | `c203e0c`, `a2d19b7` |
| M6: routines (cron once per slot, manual, webhook via the front; overlap skip/queue/parallel) | `4c13bf2` |
| M6: live chat (pooled process, auto-close, fresh restart with history, chat → task), UI checked in the browser | `e73aa39`, `5c6767b` |
| M6: optional resume mode with fallback, in one removable module | `ef3b002` |
| M7 plan | `7451d0e` |
| M7 7.1: people as assignable workers, personal inbox, due-date reminders, user management in the front | `6dd346f` |
| M7 7.1 UI: assign to people, "My tasks", members and logins | `fcc4fde` |
| M7 7.2: company settings with project overrides, review before delivery and after completion, agent language | `82f6123` |
| M5/M6 review (subagent): findings fixed | `3e0134e` |
| M7 7.3: documents with revisions, passage comments, attachments, `read_knowledge`/`write_knowledge`, Docs UI; checked in the browser (conflict merge, passage comment, 375 px) | `bc50c33` |
| M7 7.4: review gate (person or agent), plan approval with `propose_plan`, settings UI, release buttons; checked in the browser | `c649b2c` |
| M7 7.5: artifacts (results list, previews, downloads; links never followed, sandbox CSP); checked in the browser | `8ef050e` |
| M7 7.6: agent templates from git pinned to commits (diff before update), personal agents with limits; checked in the browser | `dbf5962` |
| M7 review (subagent): 11 of 12 findings fixed | `f88e866` |
| M8 plan; M8 8.1 notifications (outbox, webhook, Telegram, e-mail, Notifications page) | `296d8bf`, `f679f09` |
| M8 8.2: connector library (stdio/http MCP servers, secret references, rendered per run) | `1753b02` |
| M8 8.4: hard locks: merge-less GitHub token without `may_merge`; mail only as drafts a person sends | `4f3ea44`, `bd40268` |
| M8 8.3: approval-gate interface v1 (`docs/approval-gate-interface.md`), `request_approval`/`get_approval`, inbox decisions; checked in the browser | `f54a85a` |
| M8 8.5: LDAP (LLDAP) sign-in, groups → instance admin and company roles, identity kept by e-mail | `c5a6112` |
| M8 8.6: Nextcloud Deck mirror (cards ↔ tasks, GuildHQ wins conflicts, Deck version kept in the thread) | `74215ac` |
| M8 8.6b: documents ↔ Nextcloud folders over WebDAV (both versions kept on conflict) | `c336597` |
| M8 review (subagent): 12 of 13 findings fixed | `56875d8` |
| M9 plan | `7cc66ad` |
| M9 9.1: snapshots every 6 h (7 days) and `admin snapshot` | `a887796` |
| M9 9.2: workers drain on stop (`drain_secs`, 120 s) | `0db1726`, `67ce0ff` |
| M9 9.3: `admin update` with health check and automatic rollback, `admin rollback [--restore]` | `cbcbd28` |
| M9 9.4: `tests/paperclip_regressions.rs`, one test per spec §18 row | `c9b6d72`, `79e2ce8` |
| M9 9.5: cutover runbook `ops/CUTOVER.md` | `66a0318` |
| Spec gap §9: company skill library, per-run skills via `--add-dir`, `admin skills-import` | `67f07b9` |
| Spec gaps: board/documents switches in the UI; Web Push channel | `78297a0`, `28f2d7b` |
| M9 review (subagent): 11 of 12 findings fixed | `c1edb47` |
| Quality: snapshot age in `/health`; leaving members (personal agents paused, admins told); Deck mirror compares by content; real-CLI smoke checks every tool is listed; notifications only to the company's members; webhooks and push only to public addresses; README | `34795a9`, `41122cc`, `95c96ab`, `f14bd13`, `bd2fbd6`, `6df4833`, `bd8a25f` |
| Quality: project-level setting overrides in the UI; `install.sh --web` installs the UI (was missing from deployment) | `a33bf3e`, `66102ea` |
| Quality: Web Push on several devices per person; acceptance checklist extended | `1c1a655`, `bd38701` |
| Spec gap §8: chats get GuildHQ's tools (reading only; changes go through a task) | `680766a` |
| UI: edit a task's title, description, priority and due date; dependencies by title | `13942dd`, `00ac556`, `173d437` |
| Cross-milestone security audit (subagent): all 11 findings fixed | `9e2b507`, `c34e54f`, `b88e7ff`, `a609ab2` |
| After the audit: sandbox check script covers the new masks; personal agents lead nobody; chat e2e; run protocols kept 180 days (`protocol_keep_days`) | `2ba4a1a`, `416cf2e`, `60ef0ca`, `a877357` |
| Quality: docs layout table and CLI help texts; person assignees need write access to the task's project (closes the open M7 low finding); rustdoc clean | `fd7761e`, `296913f`, `9e8ac4e`, `5751ca0` |
| Quality: example config tested with its commented sections; project link points at the folder the sandbox mounts | `414d778`, `13a9d8c` |
| Review of everything since the audit (subagent): all 4 findings fixed | `c0d39f1`, `9c7c944`, `3b2b5bb` |
| Lowered rights (role, project right, LDAP sync) flag the person's stranded open tasks in the admins' inbox once; reassigning resolves the flag | `217748b` |
| Spec-vs-code gap check (subagent): 14 gaps, mostly UI for existing API. Closed so far: LDAP uid login field; task project/goal/labels, board project filter, unassign, clear due date (and any reassignment now stops the old agent); project edit with repo/folder and per-project rights; goal status/parent; budgets; audit log view; routines UI with webhook; password change and admin reset; per-agent chat idle (`limits.chat_idle_min`); Markdown preview of result files | `79ed401`, `8e14e1e`, `e9437bf`, `a9150b7`, `0a95b94`, `edcf3bf`, `3914ca7`, `ed197aa`, `9244cb8`, `67e0c68`, `78f3172` |
| Spec gaps, continued: review gate by an agent then a person (`agent:<name>+human`; also closed a check that let a personal agent be named reviewer that way); project default connectors (company admins only, they carry secrets); fallback API key while the subscription is rate-limited (`ANTHROPIC_API_KEY_FALLBACK`) | `99aecd9`, `bc8d794`, `afdc462` |
| Review of the spec-gap work (subagent): all 6 findings fixed | `04bd00d`, `918b2c0`, `0f51fa6`, `8d3c9be`, `f2ce482`, `72fe9a8` |
| Last spec gap: a company can stay on its own claude CLI version (`admin cli-pin`) | `453b040` |
| Reliability audit (subagent, operations rather than security): all findings fixed | `307eeb0`, `bccaf06`, `55b1f6c`, `e1261cb`, `2376612`, `440e8a1`, `afa7c87`, `1e61b51` |
| Review of the reliability fixes (subagent): empty repositories, renamed default branches, stale local branches, a chat-folder race, unreadable notify answers, shutdown wait; plus one task at a time per repository | `3336c2f`, `06ea560`, `362ba4f` |
| UI–API contract check (subagent): every call matched except two, both fixed — result files with spaces, umlauts or `?` in their names could not be opened (the front forwarded decoded paths), and personal agents were offered as reviewers; also a prompt note on the task worktree layout | `e8a9ba0`, `839c7af`, `11bd058` |
| Quality: build and host requirements in the ops docs (Linux build, git 2.42+, npm); the run limit is per company (cutover note); e2e for unassigning a running task; unused dependency removed; full suite three times without a flaky test; real-CLI smoke test green again | `43fc87c`, `4f49afa`, `3791c6a`, `e7b7b35`, `7c82057`, `f529ec5`, `95d994a` |
| Quality: tests for code that had none — approval-gate housekeeping (requests that never reached the gate, expired credentials removed from the vault) and the worker's notification retry (only what the front names is sent again; no answer retries the batch), the latter extracted from the drain loop | `b27f42c`, `6c34f80` |
| Fix: the agent page put a failed load's error text into the memory-file editor (and AGENT.md's), so saving wrote it over the file; loads now throw and show the error; the memory editor got its missing label. Checked in the browser with a forced 502 and a normal load | `81118c6` |
| Web UI state review (subagent): 10 findings, all fixed — a failed save closed the task editor and lost the text (and saved untouched fields over others' edits); double clicks made two chats or two tasks from one chat (also refused by the API now); AGENT.md saves silently undid a newer revision (now `base_revision`, 409); "New skill"/"New connector" with a name in use replaced that one whole; member selects stayed usable mid-save; the due date was saved per keystroke; the live protocol could show lines twice; drafts carried over to another agent or document; a slow settings answer from the previous company; doc drafts lost on search or edit. Checked in the browser on the dev stack | `ab4caa8`, `0f111b5` |
| Review of those fixes (subagent): edits now compare with the state they started from (the polled task or a reload mid-draft could still undo someone else's change), AGENT.md loads revisions before the text, two simultaneous chat-to-task calls make one task (test fails without the lock), skill and connector names are checked against a fresh list, a half-typed date is not saved as "no date", and a failed reload after a successful save no longer reports the save as failed. Checked in the browser | `5e41c73`, `320b814` |
| Member changes send only the changed field (`PATCH /members/{id}`; `reports_to: ""` clears the team lead), so two admins no longer undo each other; checked in the browser from a stale page | `7556337` |
| A new skill or connector is saved with `?create=true`; the API refuses a name in use (409), so nothing is replaced even when two people save at once | `e24de49` |
| Concurrency review of the backend (subagent; check-then-act split across database calls): all six fixed, each with a test that fails without the fix — **parallel login attempts got past the five-failure throttle** (the attempt is now counted before the password check); two Nextcloud passes at once (loop and "Sync now") made duplicate tasks and cards; an edit made during a Nextcloud pass was recorded as synced and could later be overwritten from Deck or the file; the chat pool could be exceeded; a reopened or woken task could lose its folder to the cleanup; two people could decide one approval-gate request at once. The review of the Nextcloud fix found three older mirror bugs, also fixed: a text edit in Deck reset statuses without a stack of their own (blocked → open), an unknown status name in the stack map broke every pass, and a file linked by name overwrote the page instead of being kept as a copy | `0ab42e6`, `4ffea5c`, `2fddd87`, `f06492d`, `e18457e`, `77b479e` |
| The two places the concurrency review left out: template sources now fetch one at a time and clone into a side folder moved in whole (two first fetches at once failed, and a half-done clone counted as the worker's copy; test fails without the fix); LDAP role pushes now go out in order per person (see Findings) | `ac6e9a9`, `535c4d2` |
| Ops docs checked against the code (subagent): 11 mismatches fixed — the cutover never got `home` running (the front needs a restart to join a new worker's group, and nothing started `guildhq-worker@home`); it pointed at a "First start" that creates `home` instead of `test`; stored the token before the services ran; ran the sandbox check before its user existed; changed limits without the restart they need. Also: the `/health` fields, the `ls` acceptance check, the skills import from a home folder `guildhq` cannot read, `sudo` for rollback, the LDAP account-linking note, and `tailscale serve` in its 1.52+ form (checked in Tailscale's docs) | `a2c1d10`, `0644fca` |
| An ended session (directory logins last 12 hours) left every view showing "log in first"; now a login form opens over the page, which stays as it was, so a half-written comment or edit survives. Checked in the browser | `4cea6a3` |
| CI and releases, ready for the first push: `.github/workflows/ci.yml` runs fmt, clippy, the full test suite and a release build on Ubuntu 24.04 (the first Linux run of everything), plus the web typecheck, tests and build; `release-please` with a manifest for `crates/guildhq` (starts at 0.0.0, minor bumps before 1.0, tags `vX.Y.Z`). Action versions looked up on GitHub (checkout v7, setup-node v7, pnpm/action-setup v6, release-please-action v4). Not run: there is no remote yet | `fbdf3a3` |
| User manual (`docs/manual.md`) and architecture blueprint (`docs/architecture.md`), written by two subagents from the code and checked against it; the blueprint updated for the staging change made while it was written | `aacca4a` |
| Fixes from writing the docs: a decided agent-change proposal closed the task's other pending ones; agents' questions reached only admins, not the person whose task it is; budget notices named ids; the inbox said "Nothing is waiting" with tasks listed and showed raw notice kinds; a per-project board override that did nothing; logout without the CSRF rule; the mirror and gate polls filled the audit log with secret reads; install.sh accepted slugs guildhq refuses; chats ignored a rate-limited subscription and never reported their own limit; routines made through the API started enabled, and "run now" refused a disabled one; stale comments; two acceptance checks that did not match what runs see; `read_knowledge` by id ignored the page's own documents switch; `admin account-add`/`company-add` left no audit row | `e98ebcf`, `0f141cb`, `80e297e`, `3ff3352`, `39ac3d1`, `dd2abf7`, `e627045`, `3469520`, `fb93275`, `b86e944`, `8c19c27`, `e0cbf7b`, `fb373f9`, `f2a2910` |
| A test for the chat rate-limit path (the fake CLI's chat can now hit the limit) found it never worked once the chat had answered before: the run counted as a success, so the subscription was not paused; the pause now follows the reported limit | `49643ee` |
| External APIs checked against their docs instead of only my fakes: LDAP defaults match LLDAP's integrations (display name now falls back to `cn`, `45b0de0`) and a fake directory tests the sign-in (`408881c`); Nextcloud Deck calls match the Deck API v1.0, but **every pushed update cleared the card's due date and moved it to the end of its stack** — the API replaces every field; now the card's own due date and position are sent back (the fake Deck now replaces fields like the real one). Files were written without WebDAV preconditions, so an edit made in Nextcloud between listing and writing was overwritten; writes now send `If-Match` / `If-None-Match: *` and leave a changed file to the next pass (the fake now honours both). Telegram (4096 characters) and Web Push (about 4 KB) got inbox texts uncut, so a long agent question failed on both and was retried until given up; texts are now cut at a character boundary, the link kept | `db8dc13`, `ac00d48`, `562016a` |
| Dependency audit: web clean (`pnpm audit`); Rust checked against the OSV database (no `cargo audit` installed). Fixed by patch updates: rustls (8 advisories, among them TLS secrets in `Debug` output and a key-exchange downgrade), rustls-webpki and webpki-root-certs (distrusted intermediates). Left, see Findings: rsa, crypto-bigint, block-buffer, unsafe-libyaml | `a4f8439` |
| Browser walk on the dev stack after the day's changes: all six views load without errors; a routine made in the UI starts disabled and "run now" creates its task; the task's run goes through the fake CLI; inbox headings are readable; project overrides no longer offer the board. Dead sandbox overlays removed. Real-CLI smoke test green again after the day's changes (briefing, MCP tools, task clones) | `e757fb9` |
| Bug hunt in modules no review had covered (subagent): 9 findings, all fixed with tests — **an agent budget of 0 crashed run accounting** (division by zero; the run stayed "running" for good); `write_knowledge` in a project task made a shadow copy instead of updating the company page it had read; a tool result over 1 MiB switched off hang detection for the rest of the run (and a huge final result counted as a crash); a person's comment waited out a retry backoff; templates in folders with umlauts were invisible; a reopened task lost its results; skill scripts were not executable; renaming a manager orphaned its reports; the briefing named comment authors by id and times in epoch ms; also its two small ones: `get_comments` skipped comments of the same millisecond when paging, and a shared notice could overwrite a person's own inbox item | `f7506ed`, `44e7abb`, `4c98440`, `7e475f9`, `f07dea0`, `677f63c`, `f2f2df3`, `8171b18`, `d1a8fb1`, `61a1748`, `d21f2fb`, `9f38445` |
| Security review of everything since the audit (subagent): **an agent could make the worker's own git run a command outside the sandbox** by planting a `commondir` file in the project's shared bare repository (reproduced); agents could also read and move other tasks' branches there. Fixed at the root: every task now gets its own clone that borrows the project's objects, the shared repository is read-only in runs, and the worker's git ignores and deletes `commondir`. Also: cleanup never follows a planted `repo` link, and failed logins count under one name however it is spelled (invisible characters). The review of the redesign found the clone was built in the agent's folder (a timed second run could plant a filter), followed links, used a resolved path the sandbox would not mount, and left the shared repository prunable by a manual `git gc`; all fixed, each with a test that fails without it | `f43a494`, `d38fa31`, `b84f9a9`, `1df8155` |

## Decisions and questions

- **No push, no PR.** The repo has no remote; creating `seemopz/guildhq` needs the owner's OK. All work stays on the local branch `sleepless/2026-10-27`.
- **Rust installed via rustup** (owner's choice in chat, 2026-10-27 23:00): `rustup` 1.99.1, profile minimal + clippy + rustfmt.
- **Owner allowed choosing common crates/npm packages.** Each choice is listed in the plan's tech stack.
- **Plan shape:** one roadmap with detailed M0/M1; M2–M9 get their own detailed plan at milestone start, because their interfaces depend on what M0/M1 learn about the CLI.
- **Nothing on `vm-agents`.** Sandbox spike runs there only after the owner's OK.
- **Subscription credential for runs: `CLAUDE_CODE_OAUTH_TOKEN`** (from `claude setup-token`, one year) plus a fresh per-run `CLAUDE_CONFIG_DIR`, instead of sharing the `/login` credentials file. Reason: the file is rewritten on refresh and would have to be writable inside every sandbox. Docs-verified, not yet tested with a token. Details: `docs/spikes/claude-cli.md`.
- **Dropped `rusqlite_migration`** (needs an older rusqlite); migrations are ten lines on `PRAGMA user_version`.
- **No license field** in Cargo.toml: choosing a license is the owner's decision (open question).
- **Real CLI used for fixtures and one smoke test** on the owner's subscription (about ten tiny Haiku runs, cents of API-equivalent usage).
- **Budget tokens = input + output + cache writes**, over every model of a run (subagents included); cache reads are left out because they would dominate every budget at a tenth of the price. Cost is the CLI's own `total_cost_usd` estimate, so there is no price table to maintain.
- **Chat runs get GuildHQ's tools for reading only** (tasks, comments, documents); anything that changes work goes through "Turn into task". Chats do not count against the per-agent run limit, only against the chat pool.
- **Documents show their Markdown source as text**, not rendered HTML: no Markdown/sanitizer dependency yet, and passage comments anchor exactly on the selected source text. Rendering can come with the artifact previews (M7 Task 5).
- **Agents write documents of their task's project and company-wide ones**; updating needs the revision they read (`base_revision`), new pages attach to their task.
- **Plan decisions need write access to the task's project** (any member, not only team leads), and only people decide. Approved sub-tasks are created as the proposing agent's, so it can manage them.
- **Templates are any `AGENT.md` in the source repository** (name = front matter); a source must be pinned to a full 40-character commit, never a branch. Fetching runs only on add, preview and pin (and when the worker has no copy yet).
- **Personal agents** are off by default; defaults when switched on: 2 per person, 2,000,000 tokens a month each. Owners cannot edit their agent's AGENT.md (it stays the approved template); agent managers can.
- **Run protocols are removed after 60 days** (`protocol_keep_days`, 0 keeps them; first 180, lowered after the reliability audit because a line may hold up to 1 MiB of tool output): every stream line of every run would otherwise grow the company database for good; reports, outcomes and usage stay.
- **UI polls instead of streaming** (1 s for a running run, 10 s for boards); SSE only if that proves too slow.
- **Separate MCP socket for sandboxed runs (planned, M4):** today the bridge reaches the worker's main socket. In M4 only an MCP-only socket is mounted into the sandbox, so a run cannot even try the people API.
- **Per-company CLI versions are pins on the instance's installed versions** (§6.10, `admin cli-pin`): installs and probes stay in one place; a company can stay on any probed version while others move on.
- **Readings of ambiguous spec lines:** "global" task-run limit = per worker (company); the briefing's "short summary" = the why-chain, description and latest comments; "autonomy per project" = the per-project overrides of plan approval and review; connectors are generic MCP slots (no built-in Vaultwarden); passage comments only on documents, not on result files.
- **Fallback API key is opt-in by the secret's presence** and handed to runs only while the subscription is paused; a run rate-limited on that key retries after a minute instead of waiting for the subscription.
- **No migration for the old worktree layout.** Task clones replaced worktrees of a shared repository before any install existed; an install made from an older commit would need its `repos/` and task folders recreated (the review of the redesign named this).
- **The fallback key also reaches personal agents and chats during a pause**, exactly as the subscription token reaches them at other times (the security review asked). A chat started during a pause keeps using the key until it goes idle, billed per token. Kept: leaving them out would stop personal agents and chats for the whole pause.
- **Documents stay raw text in the UI; only result files get the Markdown preview**, because passage comments quote the document's source text.
- **Spike finding that changed the design:** the CLI can emit a `result` and keep running while background tasks finish; SIGTERM then gives exit 143 after a success result. The outcome is the last `result`; runs end at process exit.

## Blocked

- **Linux verification (needs the owner):** `ops/spikes/sandbox-check.sh` on `vm-agents` (or another Debian 13 host). Until then bwrap behaviour, the systemd unit properties and SIGINT through bwrap are reasoned from documentation only.
- **Push and repository (needs the owner):** no remote exists; creating `seemopz/guildhq` and pushing need the owner's OK. Before the first push, expire the reflog (see Findings: purged test records).
- **Real external systems (needs the owner's accounts):** Telegram bot, SMTP, LLDAP, Nextcloud Deck/WebDAV, a Torwart gate and Web Push were tested only against in-process fakes of their protocols.
- **License:** no license chosen yet (owner's decision).

## Findings

Reliability audit (subagent; months of operation, not security), all fixed. The serious one: **a second task in the same repository project destroyed the first task's unpushed branch, and an agent pushing its branch blocked every later task of the project** — the worker fetched straight into the local branches the worktrees had checked out; now it fetches into `refs/remotes/origin/*` and starts each task from the remote default branch (reproduced in a test first). Also: the Deck mirror created a duplicate task and card every minute once a linked task left the listing window (more than 1000 tasks, or held); the board silently dropped old open tasks; one broken notification channel made everyone's messages repeat up to 20 times, and dropped push subscriptions never switched off; disk use grew without bound (28 snapshot copies per company, every update snapshot kept, chat folders kept, 180-day protocols); a run whose failure could not be recorded (full disk) blocked its agent until restart; the scheduler loop logged every second while the database was broken; a chat failing to start held a chat slot; reminders scanned all tasks every second without an index.

Spec-gap review (subagent), all fixed. Medium: **an agent's result file could freeze a reviewer's browser tab** (backtracking regexes in the new Markdown preview; now bounded, with a size cap and a timing test); **an instance admin could reset their own password without the current one** (a stolen session was enough to lock the owner out). Also: a rate-limited fallback key paused the subscription for every company and requeued every minute for ever; a longer chat idle time was not treated as a widening; personal agents received project connectors (and their secrets) through project rights a project manager grants; a result preview could show another file's text; resending the same due date reset reminders; stranded-task flags stayed when rights came back.

Post-audit review (subagent), all fixed. Medium: **the new assignee check could be skipped** by sending an empty person along with a project move (`c0d39f1`). Low: plans named people who could not work in the project and failed only at approval; failures while removing old protocols were silent; the sandbox check did not cover the read-only repo hooks (the more dangerous overlay).

M2 review (subagent), all fixed in `094ba7c` and `f4b27aa`. The serious one: **workers trusted identity headers from anyone who could reach their socket**, and agent runs share the worker's OS user. Now the front proves itself with a secret only its OS user can read (`data_dir/front.secret`); workers learn only its hash. Others: mention retries lost, comments starting tasks that wait on dependencies, cancelled dependencies blocking forever, legacy agents not exportable, coarse service-key scopes, sub-tasks escaping project rights, argon2 holding the DB lock, stop audit before effect, non-atomic run start, company names visible anonymously.

M3 review (subagent), all fixed in `08368e6`. The two serious ones: **an agent with `may_edit_agents` could widen its own or a report's rights** (secrets, connectors, budget, limits were not compared) — now every widening goes to a person; and **run tokens lay in the task folder shared by runs on the same task** — now in a private per-run directory. Also: approvals were keyed by task only and never expired; mentioned agents could block or close someone else's task; agent comments woke tasks waiting for a person.

M4 review (subagent), all fixed in `9271d92`. Serious ones: **pinned CLIs and project repositories were not mounted into the sandbox** (every sandboxed run would have failed); **the memory API followed symlinks an agent planted** (an agent could have made a person overwrite the company's secret key); **cleanup copied a symlinked `results/`** (secrets into the results folder, and a copy loop); **bwrap swallowed SIGINT**; **`instance.db` could be created world-readable** under sudo; the front's internal socket did not check who was asking. Linux-only behaviour (bwrap, systemd properties) is reasoned from documentation and still needs the host check.

**Test records with session environment were committed and are purged.** The fake CLI writes its invocation (including its full environment) into its working directory; one test ran it in the crate directory, and 12 such files landed in commits `15632b4`/`d3a1e94`. They contained this Claude session's environment (e-mail, account and organisation UUIDs, a messaging token). Nothing was pushed. The files were removed from the local history with `git filter-branch` over the unpushed commits from `15632b4` on, the backup ref deleted, `.fake-claude/` ignored, and the test fixed. The old objects remain only in the local reflog until git expires them. Recommendation: let them expire (or `git reflog expire --expire=now --all && git gc --prune=now`) before the first push.

**Real-CLI finding (M3):** `claude` refuses to start when the `--permission-prompt-tool` names a tool the MCP server does not list. The smoke test caught it; `approve` now exists (denies until the inbox flow lands in Task 3.4).


Cross-milestone security audit (subagent), all fixed. Three would each have defeated the per-run sandbox: **the worker ran git in a project's bare repository that agents can write**, so a planted hook or config ran outside the sandbox (now: worker git without hooks/fsmonitor/ext, the repo's config and hooks mounted read-only into runs); **a project manager could point a project's folder at the company's own data** and have any agent copy keys and databases (now: only company admins set folders and repositories, never inside GuildHQ's data); **a `.claude/settings.json` planted in a task folder or committed to a repository was loaded by the next run there** (hooks, env), so one agent could steal another's secrets through a mention (now: `.claude/` is hidden behind an empty read-only tmpfs in every sandboxed run). Also: agents could reshape themselves (role, model, questions) without a person, anyone could decide a personal agent's approvals and mail, a personal agent could claim a free reviewer name, the login throttle could be sidestepped by spelling, memory reads and the briefing copy could follow planted links, the worker's pause endpoint trusted any process on its socket, and the session cookie lacked `Secure` behind tailscale serve. These sandbox measures, like the rest of bwrap, still need the Linux host check.

M9 review (subagent), fixed in `c1edb47`. Serious one: **`admin rollback --restore` failed exactly when it was needed** — after a failed update had migrated the instance database, the old binary refused that database while listing the units, before restoring anything. Also: running `admin update` with the build output as both source and target reported success without updating; a failed `systemctl restart` skipped the rollback; a company named "instance" would have overwritten the instance database on restore; snapshots held the database lock (stalling the scheduler and `/health`); chats could start during a drain and were cut off; the example config put `drain_secs` inside `[limits]` (startup failure if uncommented). The open low finding (snapshot time in `/health`) is fixed in `34795a9`.

M8 review (subagent), fixed in `56875d8`. Serious ones: **a stdio connector's whole parent directory was mounted into the sandbox**, so `command: "/x"` or a program inside the company folder exposed the secret key, the database and other runs' tokens; **gate credentials went back as tool results** and were kept in the run protocol readable by any viewer; **a gate's bearer token was an ordinary secret**, so an agent given it could approve its own requests. Also: LDAP could take over a local account (even an instance admin) by e-mail, LDAP removals did not end sliding 30-day sessions, gate requests could wait forever (gate removed, forgotten, over 200 pending), credentials never expired from the store, a crash mid-send left a mail stuck, notifications were acknowledged before sending, and Telegram errors carried the bot token. The open low finding (recipients of other companies) is fixed in `bd2fbd6`.

M7 review (subagent), fixed in `f88e866`. Serious ones: **review runs never started** (the scheduler stopped every run of a non-assignee unless it was a mention), so an agent reviewer left tasks in `in_review` forever and review after completion never ran; the tests had bypassed the scheduler. **Anyone could read and drive another person's chat with their personal agent**, and mentions could wake someone's personal agent. Also: rejecting a held task skipped dependency and parent wakes, a plan approval could fail halfway and leave the task blocked, personal inbox items were never resolved, removed members could still release tasks of former reports, and the document editor could overwrite a newer revision after a page reload. Open (low) then: assigning a person never checked their project rights (fixed in `9e8ac4e`), and removing a member left their tasks and personal agents in place (fixed in `41122cc`).

M5/M6 review (subagent), fixed in `3e0134e`. Serious ones: **chats ran without the agent's permission rules, memory directory, credential and sandbox**, and ignored a paused agent and used-up budgets; **stopped or timed-out runs were charged 0 tokens** (now the tokens streamed so far); **a failed resume could be resumed again** in a loop. Also: an old chat process could remove a newer session of the same chat, chats had no max run time, refused messages were stored anyway, chats took an agent's task slot, routine crons accepted seconds, re-enabling a routine fired every missed slot, webhooks fired disabled routines without a rate limit, and the UI could show a slow, stale poll answer over a newer one.

M1 review by a fresh subagent (read-only). Fixed in `a22b98e`:
1. Run setup errors (CLI missing, folder not writable) stalled tasks silently → now a crash with retry and inbox item.
2. Queued runs ignored reassignment, cancellation and blocking → skipped as `stopped`; reassigning or closing a task stops the running run.
3. A CLI orphaned by a worker crash could give one agent two runs → recovery kills the recorded process group first.
4. Any process on the front socket could pause an account forever → pauses capped at 8 days; `guildhq admin account-unpause` added. **Still open:** binding the caller to its own account (SO_PEERCRED), planned with the per-company OS users in M4.
5. `notify_after: 0` made retries silent → treated as 1.
6. `/health` stayed green while every tick failed → tick time only moves on success; repeated tick errors logged once a minute.
7. Finishing a run was several autocommits → one transaction; `synchronous=FULL`.
8. A rate-limit reset time in the past caused an instant requeue loop → pause at least one minute.
9. The failure streak never reset after a person stepped in → a human-caused wake starts a new streak.
10. Shutdown raced a running tick → shutdown takes the tick lock.
11. `--strict-mcp-config` was missing → added.
12. Daemonised tools escape the process group → stderr reader no longer leaks; real fix is a cgroup per run (M4).

Web UI state review (subagent), all ten fixed (see Done). The worst: **a failed save of a task's title or description closed the editor and threw the typed text away**, and **"New skill" or "New connector" under a name already in use replaced that skill or connector whole** without asking. New skills and connectors are saved with `?create=true`, which the API refuses for a name in use. Member changes now send only the changed field (`7556337`).

Concurrency review (subagent), all fixed (see Done). The serious one: **the login throttle counted a failure only after the slow password check**, so an attacker sending many attempts at once got as many guesses as requests, not five. Left as is: in the Nextcloud task pull, a person's edit landing in the few milliseconds between the recheck and the write is overwritten by Deck's value (the reviewer judged the window too small to matter); LDAP role pushes run in the background per login; an older push could land after a newer one when a person signed in twice within moments while their groups changed. Now each person's pushes go out one at a time and a push that is no longer the newest is dropped (`535c4d2`).

Dependency advisories without a compatible fix, judged not to affect GuildHQ: `rsa` (Marvin timing attack) comes in through web push (`web-push-native` → `jwt-simple`) but GuildHQ signs VAPID with P-256 and never uses RSA; `crypto-bigint` 0.5 timing variability affects that P-256 signature, which no attacker can time over the network in a useful way, and the fix needs a major version `web-push-native` does not support yet; `block-buffer` 0.10 only after a panic inside the hasher; `unsafe-libyaml` (behind `serde_yaml_ng`, parsing AGENT.md) is unmaintained but has no known vulnerability. Re-check with `cargo audit` in CI once the repository exists.

## Next

In order:

1. **Linux first** (vm-devbox is enough, before vm-agents): `cargo test --workspace` and a release build. Everything ran on macOS only; there is no Linux-only code behind `cfg`, TLS is rustls (no OpenSSL), and task clones need git 2.28+. After the first push the `ci` workflow does the same on Ubuntu.
2. **Repository and license**: choose a license, create `seemopz/guildhq`, push. Before the push run `git reflog expire --expire=now --all && git gc --prune=now`: purged test records with this session's environment still sit in the local reflog (see Findings). A scan of every reachable commit and tracked file (2026-10-28 14:30) found no tokens, keys, personal addresses or local paths; only `example.org` addresses in examples. For release-please, allow GitHub Actions to create pull requests (Settings → Actions → General).
3. **Sandbox on the real host**: `ops/spikes/sandbox-check.sh` on the Debian host (after `install.sh --company test`, as `ops/CUTOVER.md` says). The bwrap mounts — task folder writable, the project's repository read-only, `.claude/` masked — have only been checked as argument lists, never run.
4. **Cutover**, following `ops/CUTOVER.md` with the acceptance checklist in `ops/README.md`. In the test company, exercise once what only the real host and accounts can show: two agents in one repository project (separate clones, each pushing its own branch), a Deck board with a few dozen cards, Web Push on a phone (drop the subscription and see the channel switch off), the fallback API key during a rate limit, a chat during a rate-limit pause (refused), an LDAP sign-in by uid and by e-mail with groups mapping to roles (so far only against a fake directory), and `admin update` twice (old update snapshots pruned). Whether agents use the newer tools well (`read_knowledge`/`write_knowledge`, `propose_plan`, `send_mail`, `request_approval`) is for the test company to show.
5. **1.0**: when the test company has run its week, a commit with the footer `Release-As: 1.0.0` makes the release PR propose 1.0.0.

Still a judgement call for the owner: the global task-run limit is per company (worker), not per instance; with one company that is the same.

For people who use or maintain GuildHQ: `docs/manual.md` (every feature) and `docs/architecture.md` (how it is built).
