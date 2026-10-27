# Sleepless shift: guildhq-v1

Branch `sleepless/2026-10-27` from `docs/workbench-design` · started 2026-10-27 23:01 · ends when the user says stop

## Summary

_Written at the end of the shift: what changed, real duration including restarts and pauses._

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
- **Spike finding that changed the design:** the CLI can emit a `result` and keep running while background tasks finish; SIGTERM then gives exit 143 after a success result. The outcome is the last `result`; runs end at process exit.

## Blocked

## Findings

## Next
