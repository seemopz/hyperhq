# GuildHQ

A self-hosted workplace for mixed teams of people and Claude agents, organised like a company: org chart, mission → goals → tasks, routines and budgets. Agents run through the `claude` CLI.

Status: early development. The design is in [docs/superpowers/specs/2026-10-27-guildhq-design.md](docs/superpowers/specs/2026-10-27-guildhq-design.md), the build plan in [docs/superpowers/plans/2026-10-27-guildhq.md](docs/superpowers/plans/2026-10-27-guildhq.md).

## How it runs

One binary, two roles:

- `guildhq front` — public API and `/health` on a loopback TCP port, account coordination for workers on a Unix socket. Owns the small instance database (accounts, companies).
- `guildhq worker --company <slug>` — one per company, under that company's OS user. Owns the company's SQLite file, queues and runs its agents, serves the company API on `run_dir/<slug>.sock`. The front proxies `/api/companies/<slug>/…` to it.

## Development

Requirements: Rust (the version in `rust-toolchain.toml`, installed automatically by rustup).

```bash
cargo test --workspace
```

`--workspace` matters: it builds `fake-claude`, the scripted stand-in for the `claude` CLI that most tests run against (`crates/fake-claude/scenarios/`). One smoke test uses the real CLI and your login:

```bash
cargo test -p guildhq --test e2e -- --ignored smoke
```

### Run it locally with the fake CLI

```bash
cargo build --workspace
mkdir -p /tmp/ghq && cat > /tmp/ghq/guildhq.toml <<'EOF'
data_dir = "/tmp/ghq/data"
run_dir = "/tmp/ghq/run"
claude_bin = "target/debug/fake-claude"
EOF
target/debug/guildhq --config /tmp/ghq/guildhq.toml admin account-add main --kind subscription
target/debug/guildhq --config /tmp/ghq/guildhq.toml admin company-add lab --account main
target/debug/guildhq --config /tmp/ghq/guildhq.toml front &
target/debug/guildhq --config /tmp/ghq/guildhq.toml worker --company lab &
curl -s localhost:8470/health
curl -s -X POST localhost:8470/api/companies/lab/agents -H 'content-type: application/json' \
  -d '{"name":"demo","model":"fake:success","prompt":"You are a demo agent."}'
```

Create a task with `POST /api/companies/lab/tasks` (`{"title": "…", "assignee_agent_id": "<id>"}`) and follow it with `GET /api/companies/lab/tasks/<id>/runs` and `GET /api/companies/lab/runs/<run>/events`. Use `claude_bin = "claude"` and a real model name to run real agents.
