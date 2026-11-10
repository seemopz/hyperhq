# HyperHQ

A self-hosted workplace for mixed teams of people and Claude agents, organised like a company: org chart, mission → goals → tasks, a board, documents, routines and budgets. Agents run through the `claude` CLI, each run in its own sandbox.

Status: feature-complete against the design, not yet run on its target host. The design is in [docs/superpowers/specs/2026-10-27-hyperhq-design.md](docs/superpowers/specs/2026-10-27-hyperhq-design.md), the build plan in [docs/superpowers/plans/2026-10-27-hyperhq.md](docs/superpowers/plans/2026-10-27-hyperhq.md) (one detailed plan per milestone next to it).

## What it does

- **Work:** tasks with sub-tasks, dependencies, due dates, labels and a board; agents and people as assignees; @mentions; review gates (a person, an agent, or an agent then a person); manager agents propose plans that a person approves; routines that create tasks by cron, by hand or by webhook.
- **Agents:** defined as `AGENT.md` (model, rights, budget, secrets, connectors, skills) with revisions; templates from git repositories pinned to a commit; personal agents for people.
- **Runs:** the CLI gets a capped briefing on stdin and HyperHQ's tools over MCP (task, comments, delegation, questions to people, documents, mail drafts, approval gates). Hangs, rate limits (optionally switching to an API key meanwhile), auth failures and restarts are handled without losing queued work. The CLI version is pinned and probed before use, per instance or per company.
- **People:** inbox ("waiting for me"), questions and approvals, notifications by Web Push, Telegram, e-mail or webhook, local logins or LDAP.
- **Knowledge:** documents with revisions and passage comments, agent memory, result files with previews, a company skill library, an optional Nextcloud mirror (Deck board and files).
- **Control:** roles plus per-project rights, an append-only audit log, scoped service keys, encrypted secrets handed to each run only as needed, hard locks (no merge token without `may_merge`, mail only after a person sends it), monthly token budgets per agent, project and company.

## How it runs

One binary, two roles:

- `hyperhq front` — the web UI, logins and the API on a loopback TCP port (published with `tailscale serve`), `/health` for a monitor, and a Unix socket for its workers. Owns the small instance database (users, companies, billing accounts).
- `hyperhq worker --company <slug>` — one per company, under that company's OS user. Owns the company's SQLite file, queues and supervises its agent runs (bubblewrap on Linux), serves the company API on `run_dir/<slug>.sock`. The front proxies `/api/companies/<slug>/…` to it.

Operations — install, first start, updates with automatic rollback, snapshots, the acceptance checklist — are in [ops/README.md](ops/README.md); moving from Paperclip in [ops/CUTOVER.md](ops/CUTOVER.md). External approval gates speak [docs/approval-gate-interface.md](docs/approval-gate-interface.md).

## Development

Requirements: Rust (the version in `rust-toolchain.toml`, installed by rustup), Node with pnpm for the web UI.

```bash
cargo test --workspace
(cd web && pnpm install && pnpm test)
```

`--workspace` matters: it builds `fake-claude`, the scripted stand-in for the `claude` CLI that most tests run against (`crates/fake-claude/scenarios/`). `crates/hyperhq/tests/paperclip_regressions.rs` holds one test per failure mode the design guards against. One smoke test uses the real CLI and your login (a few cents of Haiku):

```bash
cargo test -p hyperhq --test e2e -- --ignored smoke
```

### Run it locally

```bash
cargo build --workspace && (cd web && pnpm build)
sh scripts/dev-stack.sh
```

Then open http://localhost:8470 and log in as `dev` with the password `development password` (a local test account; data lives in `/tmp/hyperhq-dev`). Agents with the model `fake:success` (or another scenario name) run against the fake CLI; set `claude_bin = "claude"` and a real model to run real agents.

### Try it with real agents (macOS or Linux)

```bash
sh scripts/try-local.sh
```

Builds HyperHQ, asks once for a username, e-mail, full name and a password, and runs one company `home` at http://localhost:8471 with the real `claude` CLI and your Claude login on this machine. Data stays in `~/.hyperhq-local` between runs; Ctrl-C stops it. If you tried a version before usernames, remove `~/.hyperhq-local` once after updating: its database predates the username migrations. There is no sandbox here (bubblewrap is Linux-only), so agents are not isolated from each other or from your files: give them harmless tasks. Running HyperHQ for real is the Linux install in [ops/README.md](ops/README.md).
