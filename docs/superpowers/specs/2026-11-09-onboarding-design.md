# First-run onboarding: `hyperhq setup`

## Intent

Today a fresh HyperHQ instance is set up with a list of commands from `ops/README.md`
("First start"): `install.sh --company`, sandbox check, `admin cli-install`, `account-add`,
`company-add`, `user-add`, enabling units, then storing the agent token as a company secret in
the UI and creating the first agent there. The owner wants one guided, good-looking terminal
wizard instead: run once on a fresh host, answer a few questions, end up with a running instance,
a first company, their own admin login and a first agent to talk to.

Decided with the owner:

- **Terminal only.** No web onboarding. Reasons: creating a company needs root (OS user
  `hq-<slug>`, worker unit), the front runs unprivileged and has no API for companies or
  accounts, and a web setup page before an admin exists would be an open claim window.
- **Nice ASCII art**: a HyperHQ banner at the start, a closing screen at the end.
- **Steps, in this order**: company → Claude account → admin (the owner) → agent token →
  first agent → checks → start.
- **First agent**: name, title (free text, e.g. "CEO", "Master"), role
  (`manager`/`reviewer`/`worker`), `reports_to` = the admin; a short starter AGENT.md body is
  generated for it. Editing it later happens in the web UI.
- Not in the wizard: nftables, `tailscale serve`, LDAP, skills import, GitHub/mail secrets.

## Goals

- `sudo hyperhq setup` on a host where `ops/install.sh --binary … --web …` has run (config file,
  units and the `hyperhq` user exist) leaves: account, company, instance admin who is also admin
  member of the company, secret `CLAUDE_CODE_OAUTH_TOKEN` (or `ANTHROPIC_API_KEY`) in the company,
  one agent, an active claude CLI, and `hyperhq-front` + `hyperhq-worker@<slug>` enabled and
  running, `/health` OK.
- Secrets (password, token) are never echoed, never on argv, never in logs or the audit detail.
- Everything that can fail for environmental reasons (sandbox, CLI install, token) is checked
  **before** anything is written to the databases.

## Non-goals

- Resuming a half-finished setup. If a write step fails after the checks passed (unlikely: local
  inserts), the wizard prints what it created and the exact commands to remove it (SQL on the
  two databases as their owners, `userdel`); it does not undo its own writes. *(builder's call)*
- A second run on an existing instance, adding further companies (stays `install.sh --company` +
  `admin company-add`), non-interactive/scripted mode.
- Web onboarding, claim URLs, setup tokens.

## Anti-goals

- A setup path that works on an instance that already has users: the wizard must refuse.
- Files created as root inside `/var/lib/hyperhq` (the services would then fail to open them).
- Duplicating the business logic of existing admin commands.

## Flow

```
sudo hyperhq setup
  0. banner; refuse unless root; refuse if instance.db has any user or company
  1. ask: company slug (validate_slug), account id [main], kind [subscription|api_key]
  2. ask: admin e-mail, name, password (hidden, twice, non-empty)
  3. ask: token (hidden). subscription → CLAUDE_CODE_OAUTH_TOKEN, hint "claude setup-token";
          api_key → ANTHROPIC_API_KEY
  4. ask: agent name, title [CEO], role [manager], model [sonnet]
  5. summary of the answers (no secrets) → "Continue? [Y/n]"
  6. prepare + check (no DB writes yet besides cli_versions):
       a. OS user/group hq-<slug> + company dir, as install.sh --company does (idempotent)
       b. sandbox check against hq-<slug>; on failure stop with the script's output.
          If the config already says `sandbox = "off"`, skip it with a warning. The wizard never
          edits the config. *(builder's call)*
       c. claude CLI: if a version is active, probe it with the token; else ask for a version
          and run the existing install (which probes with the token)
  7. write: account-add, company-add, user-add (instance admin) as `hyperhq`;
            member (admin), secret, agent as `hq-<slug>` on the company DB
  8. systemctl enable hyperhq-front hyperhq-worker@<slug>, then `restart` both (the front joins
     the worker's group only on (re)start); wait for /health
  9. closing screen: URL (front listen address), login e-mail, "say hello to <agent>"
```

## How (decided)

- **New subcommand** `hyperhq setup` in `crates/hyperhq/src/main.rs`, implemented in a new
  module `crates/hyperhq/src/setup.rs`.
- **Privilege split**: the wizard runs as root for OS steps and systemctl. Every database write
  runs as the owning user by re-executing the binary through `runuser -u <user> -- hyperhq
  --config <path> admin …` (instance DB and CLI dir as `hyperhq`, company DB as `hq-<slug>`), so
  file ownership is right without chown. Secrets go to the child on stdin, never on argv.
- **New admin subcommands** (useful on their own, and what the wizard calls):
  - `admin member-add <company> <user-id> --name <name> --role admin` — inserts the `members`
    row in the company DB. It takes the id and name explicitly because `hq-<slug>` cannot read
    `instance.db` (mode 0600, owned by `hyperhq`); `admin user-add` prints the new user's id so
    the wizard (and an operator) has it. *(builder's call)*
  - `admin secret-set <company> <NAME>` — value from the first stdin line, through `Vault` with
    the company's `secret.key`.
  - `admin agent-add <company>` — AGENT.md on stdin, saved with `agents::save`.
  Existing: `account-add`, `company-add`, `user-add`, `cli-install`.
- **Starter AGENT.md** generated from the answers: frontmatter `name`, `description`, `model`,
  `title`, `role`, `reports_to: <admin name>`. No `secrets:` entry: runs get the CLI credential
  (`ENV_SECRETS`) automatically (`worker/scheduler.rs:272`). Body of 3–4 sentences: leads the company, splits work into tasks
  for others, asks the owner when something is unclear, keeps answers short.
- **Hidden input** via termios from the existing `nix` dependency (enable its `term` feature);
  no new crate.
- **Sandbox check script** `ops/spikes/sandbox-check.sh` is embedded with `include_str!` and run
  as `sh -s -- hq-<slug>`, because the repo is not on the host.
- **ASCII art and colour**: plain ANSI, only when stdout is a TTY. Art lives as constants in
  `setup.rs`.
- **Docs**: `ops/README.md` "First start" leads with `sudo hyperhq setup`; the manual command
  list stays below as the reference for what it does. The line "There is no claim URL" stays true.

## Testing

- Unit tests for the pure parts: answer validation, the generated AGENT.md parses and validates
  (`agents::parse`/`validate`), the "already set up" guard, the planned command list for the
  privilege split.
- Tests for the new admin subcommands against a temp data dir (member row, secret round-trip
  through `Vault`, agent saved with revision).
- Not unit-tested: real `useradd`, `runuser`, `systemctl`, sandbox script — exercised on the VM.

## Left to the builder

- Exact wording of prompts and the ASCII art.
- How the token reaches the CLI probe (env on the child process, not `set_var`).
- Where the front URL on the closing screen comes from (config `front.listen`; mention that
  `tailscale serve` is separate).
