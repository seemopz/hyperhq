# HyperHQ architecture

A map of how HyperHQ is built, for whoever maintains it next. It was written from the code at
commit `7549e36`; where it and the design spec
(`docs/superpowers/specs/2026-10-27-hyperhq-design.md`) or the spikes disagree, the code is right.
Paths are relative to the repository root; `src/` means `crates/hyperhq/src/`.

Contents

1. [The big picture](#1-the-big-picture)
2. [Data on disk](#2-data-on-disk)
3. [Databases](#3-databases)
4. [Module map](#4-module-map)
5. [Request flows](#5-request-flows)
6. [The run lifecycle](#6-the-run-lifecycle)
7. [Security model](#7-security-model)
8. [Integrations](#8-integrations)
9. [Operations internals](#9-operations-internals)
10. [Testing](#10-testing)
11. [Extension guide](#11-extension-guide)

---

## 1. The big picture

HyperHQ is one Rust binary (`hyperhq`, `src/main.rs`) with three long-lived roles and a set of
admin subcommands, plus a React single-page app served by the front.

```
 Browser ──HTTPS──▶ tailscale serve :443 ──HTTP──▶ 127.0.0.1:8470
                                                    ┌──────────────────────────────┐
                                                    │ hyperhq front   (user hyperhq)│
                                                    │ owns instance.db, front.secret│
                                                    │ serves web/dist, /api, /auth  │
                                                    └──┬───────────────────────▲────┘
                         HTTP/1.1 over Unix sockets    │ proxy, system calls   │ front key + CLI,
                         (identity headers + secret)   │                       │ notify
                         ┌─────────────────────────────┴───┐     ┌────────────┴───────────┐
                         ▼                                       │  run_dir/front.sock     │
              run_dir/home.sock                                    └──────────▲──────────────┘
          ┌───────────────────────────┐                                       │
          │ hyperhq worker --company  │───────────────────────────────────────┘
          │ home        (user hq-home)│        one company per instance:
          │ owns companies/home/…     │        another company is another instance
          └──────┬────────────────────┘
                 │ spawns one process group per run / live chat
                 ▼
          bwrap … -- claude -p --output-format stream-json …   (stdin: briefing, stdout: events)
                 │ stdio JSON-RPC (MCP)
                 ▼
          hyperhq mcp-stdio --socket run_dir/home.mcp.sock --token-file <private>/token
                 │ HTTP over Unix socket, "Authorization: Run <token>"
                 ▼
          run_dir/home.mcp.sock  (the same worker, MCP routes only)
```

### Processes

| Process | Started by | Runs as | What it does | Code |
|---|---|---|---|---|
| `hyperhq front` | `hyperhq-front.service` | `hyperhq` | Web UI, login/sessions, Owner API, proxy to workers, `/health`, notification delivery, internal socket for workers | `src/front.rs`, `src/notify.rs`, `src/auth.rs`, `src/ldap.rs` |
| `hyperhq worker --company <slug>` | `hyperhq-worker@<slug>.service` | `hq-<slug>` | Owns one company database; company API; scheduler and run supervision; background loops | `src/worker/` |
| `claude` CLI (one per task run or live chat) | the worker (`src/run/supervisor.rs:127`) | `hq-<slug>`, inside bubblewrap when `sandbox = "bwrap"` | The agent | `src/adapter/claude.rs` |
| `hyperhq mcp-stdio` | the CLI, from the run's `mcp.json` | same as the CLI, inside the sandbox | Bridges MCP JSON-RPC on stdio to the worker's MCP socket; needs no config file (`src/main.rs:152`) | `src/mcp_stdio.rs` |
| `hyperhq ui …` | an agent in a run on a macOS runner | same as the CLI, inside the sandbox | Reads, clicks and types in apps through the Accessibility API, with the launcher's grant; execs the Swift helper `hyperhq-ui` next to it, because `unsafe` is forbidden in Rust (design `docs/superpowers/specs/2026-12-02-mac-runner-ui-design.md`) | `mac/ui/` |
| `hyperhq mac …` | the owner, on their own Mac | the owner (never root) | Creates the Tart VM, installs the runner, launcher and root helper in it over SSH, pairs it (with `fresh_vm` the server unbinds the runner's tasks; `runner/cli` names the CLI to install), opens its screen, starts, stops, resets and removes it. State in `~/.config/hyperhq/mac/<vm>/`, the VM's password in the login keychain | `src/mac/` |
| `hyperhq admin …` | an operator | `hyperhq` or root (see §9) | Users, the company, CLI versions, update/rollback, snapshots, skill import | `src/main.rs:43`, `src/ops.rs`, `src/cli.rs` |

Logs go to stderr for every role (`src/main.rs:145`), because stdout is the JSON-RPC channel of
`mcp-stdio`.

### OS users, groups and sockets

Set up by `ops/install.sh`; sockets live in `run_dir` (`/run/hyperhq`, created `1770
root:hyperhq-sock` by `ops/systemd/hyperhq.tmpfiles.conf`, sticky so nobody removes another
user's socket).

| Name | Kind | Members / purpose |
|---|---|---|
| `hyperhq` | user | Runs the front. Member of `hyperhq-sock` and of the `hq-<slug>` group (`install.sh` adds it), so it can reach the worker socket. |
| `hq-<slug>` | user + group | Runs one company's worker and its agent runs. Member of `hyperhq-sock`. |
| `hyperhq-sock` | group | Lets workers reach `front.sock`; owns `/etc/hyperhq` (config readable by workers). |

| Socket | Bound by | Mode / group | Clients | Routes |
|---|---|---|---|---|
| `run_dir/front.sock` | front (`src/front.rs:667`) | 0660, chown to `front_socket_group` | workers | `internal_router` (`src/front.rs:653`): `/internal/companies/{slug}/link`, `/internal/companies/{slug}/notify` |
| `run_dir/<slug>.sock` | worker (`src/worker/mod.rs:53`) | 0660, group `hq-<slug>` | front, `admin` commands | `api::router` (`src/worker/api.rs:256`) — the whole company API |
| `run_dir/<slug>.mcp.sock` | worker (`src/worker/mod.rs:54`) | 0660, group `hq-<slug>` | `mcp-stdio` inside runs | `api::mcp_router` (`src/worker/api.rs:249`): `/mcp/tools`, `/mcp/call`, `/mcp/ack` only |

All sockets are bound with `uds::bind_exclusive` (`src/uds.rs:14`): a live socket means another
process serves it, so a second worker for the same company refuses to start; a stale file is
replaced. The front identifies the OS user on the other end of `front.sock` with `SO_PEERCRED`
(`Peer`, `src/front.rs:887`) and `speaks_for` (`src/front.rs:901`) allows root, the front's own
uid, or `hq-<slug>` for company `<slug>` only.

### What speaks HTTP, and where

| Surface | Listener | Notes |
|---|---|---|
| Public routes | (in `src/front.rs`) | `/auth/*`, `/api/users`, `ANY /api/company/{*rest}` (proxied to the one worker's `/{rest}`), `POST /hooks/{routine}` (routine webhooks), `/health`, the UI files. No slug in any public path; `/api/companies…` and `/hooks/{slug}/…` are gone. |
| Public UI/API | TCP `front.listen`, default `127.0.0.1:8470` (`src/config.rs:77`) | Loopback only; published with `sudo tailscale serve --bg --https=443 http://127.0.0.1:8470`. A busy port is an error, never another port (`src/front.rs:666`). |
| Front ↔ worker | HTTP/1.1 over UDS (`src/uds.rs`, hyper client, one connection per request) | Front forwards `content-type`, `content-disposition`, `content-security-policy` back (`src/uds.rs:44`). |
| Outbound from front | `reqwest`/`lettre`/`ldap3` | Web Push, webhooks, Telegram, SMTP for notifications; LDAP. |
| Outbound from worker | `reqwest`/`lettre`/`git`/`ssh` | Approval gates, Nextcloud, agent mail (SMTP), `git clone/fetch` for projects and templates, `ssh <host> true` probes of remote hosts (§8.9). |
| Inside runs | the CLI talks to Anthropic; bwrap shares the network (`--share-net`) | Egress filtering is nftables per `hq-<slug>` user (`ops/README.md`), not HyperHQ. |

### Background loops

| Loop | Process | Interval | Code |
|---|---|---|---|
| Scheduler tick (reminders, routines, start runs) | worker | `tick_ms` (1000 ms) or a `poke()` | `src/worker/scheduler.rs:1143` |
| CLI/front-key refresh | worker | 60 s (1 s while the front is down) | `src/worker/mod.rs:196` |
| Notification outbox drain | worker | 5 s | `src/worker/notify.rs:97` |
| Approval-gate polling + credential housekeeping | worker | 10 s | `src/worker/gates.rs:409` |
| Remote host probes (`ssh <host> true`, §8.9) | worker | 30 s, and at once after a host is saved | `src/worker/hosts.rs` (`probe_loop`) |
| Nextcloud mirror | worker | 60 s | `src/worker/nextcloud.rs:856` |
| Task/chat folder cleanup, oversized Cargo build dirs, protocol pruning | worker | 1 h | `src/worker/mod.rs:136` |
| Company DB snapshot | worker | 6 h | `src/db/mod.rs:150` |
| Instance DB snapshot | front | 6 h | `src/front.rs:674` |
| Telegram poll (`getUpdates` long poll, replies and answers to open questions → task comments, buttons → decisions, messages → the open chat with an agent, §8.1) | front | continuous (25 s long poll; 5 → 60 s backoff on errors; 30 s sleep without a token) | `src/telegram.rs` |
| Telegram answers (reads followed agent chats, sends new answers, §8.1) | front | 2 s (after trouble, that chat pauses 2 → 60 s, or as long as Telegram's 429 asks) | `src/telegram/agent_chat.rs` |
| Claude CLI version check (`cli_latest`, a notice per new version) | front | 24 h | `src/system.rs` |

---

## 2. Data on disk

`data_dir` defaults to `/var/lib/hyperhq` in production (`ops/hyperhq.toml.example`). Helpers for
the paths are on `Config` (`src/config.rs:154-186`) and `workspace::Layout`
(`src/worker/workspace.rs:66`).

```
data_dir/                                  0751 hyperhq            ── front
├── instance.db (+ -wal, -shm)             0600                     front (admin cmds write too)
├── front.secret                           0600  random token (64 hex chars); workers only learn its sha256
├── vapid.key                              0600  Web Push key pair (src/notify.rs:141)
├── snapshots/instance-<UTC>.db            0700/0600  front's six-hourly copies
├── admin-snapshots/<label>/               root  `admin snapshot` / `admin update` copies
│     instance-<UTC>.db, company-<slug>-<UTC>.db
├── cli/<version>/bin/claude               0755 pinned CLI installs (src/cli.rs); read-only in runs
├── cli-home/                              HOME and npm cache of installs, version checks, probes
├── cli-probe.token                        0600  credential of probe runs (System view or `admin cli-token-set`)
└── companies/                             0755 root
    └── <slug>/                            0700 hq-<slug>            ── worker of <slug>
        ├── company.db (+ -wal, -shm)      0600
        ├── secret.key                     0600  32-byte vault key (src/worker/secrets.rs:42)
        ├── snapshots/company-<UTC>.db     six-hourly copies
        ├── run-secrets/<run-id>/          0700  private dir of a running run (removed at its end)
        │     token, mcp.json, prompt.md, settings.json, briefing.md,
        │     secrets/<NAME>, claude-config/, home/, skills/.claude/skills/<name>/
        ├── attachments/<task-id>/         files people attached; originals, never mounted, never cleaned
        ├── tasks/<task-id>/               one folder per task (rw in the task's runs)
        │     results/                     deliverables, copied out before cleanup
        │     repo/                        the task's own git clone (repository projects)
        │     project -> <folder>          symlink (folder projects)
        │     .claude/                     masked by an empty read-only tmpfs in runs
        ├── repos/<project-id>.git         bare clone per repository project (read-only in runs)
        ├── staging/                       task clones and uploads while the worker builds them (never mounted)
        ├── projects/<project-id>/results/<task-id>/   results kept after cleanup ("_none" without project)
        ├── chats/<chat-id>/               working folder of a live chat
        ├── agents/<agent-id>/memory/      Claude Code auto-memory of one agent (rw in its runs)
        ├── agents/<agent-id>/cargo-target/ CARGO_TARGET_DIR of all the agent's local runs (rw in them; emptied above 20 GB)
        ├── sessions/<task-id>/<agent-id>/ 0700  CLI transcripts kept between sandboxed runs for resume (never mounted)
        └── templates/<source-id>.git      bare clones of agent template sources
```

Ownership rules:

- The front unit has `InaccessiblePaths=-/var/lib/hyperhq/companies`
  (`ops/systemd/hyperhq-front.service`): the front never touches company data; everything goes
  through the worker socket.
- A worker unit can write only `companies/<slug>` and `run_dir`, and cannot see `instance.db` or
  `front.secret` (`ops/systemd/hyperhq-worker@.service`).
- `run_dir` holds only sockets. Without the `secrets` setup (unit tests) runs use
  `<company>/run-private/` instead of `run-secrets/` (`src/worker/scheduler.rs:129`).
- `run-secrets/` is wiped on worker start (`src/worker/scheduler.rs:529`), so secret files of runs
  that died with the worker never stay on disk.

---

## 3. Databases

SQLite through `rusqlite` (bundled), one file per company plus one small instance file.

- `db::open` (`src/db/mod.rs:50`) creates the file `0600` itself, then sets
  `journal_mode=wal`, `foreign_keys=on`, `synchronous=full` (an acknowledged enqueue survives power
  loss) and a 5 s busy timeout, then migrates.
- **Migrations** (`src/db/mod.rs:187`): plain SQL files compiled in with `include_str!`
  (`COMPANY_MIGRATIONS`, `INSTANCE_MIGRATIONS`, `src/db/mod.rs:11-48`). `PRAGMA user_version` holds
  the number applied; each pending file runs in its own transaction and bumps the version. A
  database with a higher version than the binary knows is refused — which is why rolling back past
  a migration needs `admin rollback --restore` (§9).
- **Access from async code**: `Db` wraps one `Arc<Mutex<Connection>>`; `Db::call` runs the closure
  on tokio's blocking pool (`src/db/mod.rs:205-226`). The worker API wraps that again as `api::db`
  (`src/worker/api.rs:107`), which flattens errors into `ApiError`.
- Ids are UUID v7 strings (`db::new_id`), times are Unix milliseconds (`db::now_ms`).

### Instance database (`instance.db`, owned by the front)

| Table | Migration | Purpose |
|---|---|---|
| `companies` | 001, 006, 009 | The slug; optional pinned `cli_version`. (009 dropped the billing `accounts` table: credentials live per company, §6.2.) |
| `users` | 002, 005 | People: `username` (lowercase, unique), `email` (contact only, not unique), `name`, `directory_id` (stable LDAP id), argon2 hash, `instance_admin`, `disabled`, `directory` (LDAP vouches). |
| `sessions` | 002 | `sha256(token)` → user, expiry, last seen. |
| `login_failures` | 002 | One row per failed (or in-flight) login, keyed by the throttle key. |
| `instance_audit` | 002 | Append-only (triggers abort UPDATE/DELETE) log of instance actions. |
| `cli_versions` | 003 | Installed CLI versions: `candidate` / `active` / `previous` / `failed`. |
| `user_channels` | 004 | Each person's notification channels, one JSON config per kind. |
| `telegram_sent` | 011, 012 | Every Telegram message sent: `(bot_id, chat_id, message_id)` → company, task, kind, person, and the item its buttons decide (`ref_id`: approval, plan, mail, gate request, proposal or held task) or answer (a question with options: `<inbox id>:<updated_ms>`); for an agent's answer (kind `chat`), `ref_id` is its HyperHQ chat. Maps a reply to its task or chat and a press to its item; rows older than 30 days are deleted on insert. |
| `telegram_chats` | 013 | The agent chat each person has open in Telegram: bot, Telegram chat, company, HyperHQ chat, agent name, when their last message was sent while answers are passed on (`follow_ms`, else 0) and the last answer passed on (`last_id`). Deleted by `/stop` and when Telegram is unlinked or linked again. |
| `system_notices` | 007 | System inbox: one row per subject (`key`, e.g. `cli_update:<v>`), open until dismissed, installed or superseded. |

### Company database (`companies/<slug>/company.db`, owned by its worker)

| Table | Migration | Purpose |
|---|---|---|
| `departments`, `department_members` | 001 | The level between company and project: name, description, lead (`lead_user_id` or `lead_agent_id`, at most one), `run_limit` (task runs at once, NULL = none), and which people are in it. Seeded with `general` ("General"). `agents`, `projects`, `routines` and `tasks` each carry a required `department_id`; moving and merging are plain updates (`src/worker/departments.rs`). |
| `agents` | 001, 004, 016 | Agent rows: model, effort, prompt, config JSON, `front` (full AGENT.md frontmatter as JSON), `paused`, `owner_user_id` (personal agents), `template`, `department_id` (a column, not frontmatter). |
| `agent_revisions` | 004 | Every saved AGENT.md body, with actor; restorable. |
| `tasks` | 001, 002, 006, 009, 012 | Work items: status (fixed list), assignee agent or person, project, goal, parent, labels, priority, due date, `held` (review before delivery), creator, routine, `department_id`, `triage` (1 = waits in its department's inbox). |
| `task_deps` | 003 | Task → task dependencies. |
| `comments` | 001 | Task thread (human, agent or system). |
| `steered_comments` | 043 | A comment a running run took while it worked (steer, §6.4): comment, run, when the CLI confirmed it. |
| `runs` | 001, 006, 008, 010, 011 | One row per CLI process: kind `task`/`chat`, trigger, `queued`/`running`/`finished`, attempt, `not_before_ms`, pid, outcome, usage, report, `token_hash` (MCP token while running), `agent_report`, tokens/cost/model, `department_id` (set at start: the task's department, a chat: the agent's; what budgets, costs by department and the run limit count), `session_id`, `resumed_from`, `chat_id`. |
| `run_events` | 001 | The run's protocol: every stdout line with sequence number. Pruned after `protocol_keep_days`. |
| `inbox` | 001, 012, 036 | Items for people: shared (`user_id` NULL) or personal, coalesced with a `count`; `choices` holds a question's options and the recommended one (JSON, `store::Choices`; NULL: open-ended); `escalated` marks approvals the admins were told about after a day. |
| `meta` | 001 | Key/value scratch. |
| `members` | 002, 012 | Company members: role `member`/`admin`, `reports_to` (org chart only; approvals follow the department lead). |
| `projects` | 002, 025 | Projects: optional `repo_url` or `folder`, default `connectors`. |
| `project_rights` | 002 | Per-person right on a project: `read`/`write`/`manage`. |
| `mission`, `goals` | 002 | The single mission row and the goal tree. |
| `audit` | 002 | Append-only company audit log (triggers forbid UPDATE/DELETE). |
| `service_keys` | 005 | Scoped API keys: name, scopes JSON, `sha256(token)`, last used, revoked. |
| `approvals` | 006, 039 | CLI permission prompts and auto mode blocks waiting for / decided by a person, keyed per task by `sha256(agent, tool, target)` (§7.3). 039: `blocked_by` (the classifier's reason), `waiting_run` (the `manual` run whose call waits), `used_ms` (when the decision reached the agent). |
| `sudo_commands` | 035 | Commands agents on a runner ask to run as root (§8.10): the runner, the run that asked last, the state (`asked`, `parked`, `ready`, `running`, `done`) and the result. Same id as its `approvals` row, which holds the yes or no. |
| `proposals` | 006, 038 | Proposed AGENT.md changes waiting for a person; `base_rev` is the target's newest revision when filed. |
| `secrets` | 007 | Encrypted secrets: name, nonce, ciphertext. |
| `budgets` | 008 | Monthly token budgets per project, per department or for the company (agent budgets live in AGENT.md). |
| `routines` | 009 | Cron/manual/webhook routines: task template, overlap policy, `webhook_hash`, `enabled`, next/last fire; `pass_body` (037). |
| `chats`, `chat_messages` | 010 | Live chats with an agent and their transcript. |
| `chat_steps` | 043 | What an agent did on its way to a chat answer: its text between tool calls and its tool calls (`stream::steps`), per run line (`seq`) and block (`part`). Shown in the chat, never part of the history a fresh process gets; pruned with the run protocols. |
| `task_reads` | 046 | Read receipts: when a person last read a task (`read_ms`, 0 = marked unread). A task is unread for them while its newest activity (`updated_ms` or its newest comment) is later; tasks they never read count as read up to `meta.task_reads_since`, the time the migration ran. Opening a task (`GET /tasks/{id}`) and creating one mark it read; a person's own edit or comment keeps it read only if it was read before. `GET /tasks` returns `activity_ms` and `unread`, `POST /tasks/read` marks by hand. |
| `settings` | 013 | Company settings; a row with a `project_id` overrides for that project. |
| `documents`, `document_revisions`, `document_comments`, `task_documents` | 014 | Wiki pages with full revisions, passage comments, task attachments. |
| `plans` | 015 | A manager agent's proposed sub-tasks awaiting approval. |
| `template_sources`, `template_approvals` | 016 | Git sources of agent templates pinned to a commit; templates approved for personal agents. |
| `notifications` | 017, 032 | Outbox of messages to people (written with the inbox item); `ref_id` names the item it is about (approval, plan, mail, gate request, harmless proposal or held task; for a question with options `<inbox id>:<updated_ms>`, which is that wording of it), so Telegram can offer buttons. |
| `connectors` | 018 | Connector library (MCP servers) as JSON. |
| `grants` | 018, 038 | Who gets what: `(scope, scope_id, kind, name)`. Kind `secret` with scope `company`/`department`/`agent`, kind `connector` with scope `department`/`project`. |
| `mails` | 019 | Agent mail drafts and their fate (`draft`/`sending`/`sent`/`discarded`). |
| `gates`, `gate_requests` | 020 | External approval gates and requests sent to them. |
| `nextcloud_config`, `deck_boards`, `deck_cards` | 021, 024 | Deck mirror configuration and card ↔ task mapping with fingerprints. |
| `nextcloud_folders`, `doc_files` | 022 | Document ↔ Nextcloud file mirror. |
| `skills`, `skill_files` | 023 | Company skill library (text files per skill). |
| (indexes) | 026 | Board and reminder indexes on `tasks`. |
| `notes`, `note_shares` | 027 | A person's private notes (Markdown `body`, `author_id`, `task_id` once turned into a task) and with whom each is shared: `(note_id, kind, target_id)` with kind `department`/`project`/`user`. No MCP tool reads them. |
| `search` | 029 | FTS5 full-text index (`unicode61`, accents removed) over task titles and descriptions, comments, documents and result file names: `(kind, id, task_id, title, body)`. Triggers on `tasks`, `comments` and `documents` keep it in sync; result names are written by the worker when a run ends (`search::index_results` in `Scheduler::finish`) and once for existing tasks at the first start after the migration (meta `search_results_pending`, `Scheduler::index_existing_results`). Self-contained rather than external content, because `VACUUM INTO` may renumber the implicit rowids of the TEXT-keyed base tables. |

---

## 4. Module map

### Binary entry and shared plumbing

| File | Responsibility |
|---|---|
| `src/main.rs` | CLI parsing (clap): `front`, `worker`, `mcp-stdio`, `admin …`; tracing to stderr; SIGTERM/SIGINT shutdown future. |
| `src/lib.rs` | Module list. |
| `src/config.rs` | `Config` from one TOML file shared by front and workers (`deny_unknown_fields`); path helpers; `validate_slug`; `check_sandbox` (`sandbox = "off"` only with `dev = true`). |
| `src/db/mod.rs` | Open/migrate SQLite, `Db` async wrapper, snapshots (`VACUUM INTO`) and their retention. |
| `src/db/migrations/{instance,company}/*.sql` | Schema, one file per change. |
| `src/uds.rs` | HTTP/1.1 over Unix sockets: `bind_exclusive`, a minimal `Client`. |
| `src/sdnotify.rs` | systemd notify (`$NOTIFY_SOCKET`, path or abstract): `READY=1` after start recovery, `WATCHDOG=1` from the scheduler tick; the check of `tick_ms` against `$WATCHDOG_USEC`. |
| `src/stream.rs` | Parses `claude --output-format stream-json` lines into `StreamEvent`s; reads structured fields only. |

### Front

| File | Responsibility |
|---|---|
| `src/front.rs` | `FrontState`; public router (UI files, `/auth/*`, `/api/users`, `/api/company/…` proxy, routine webhooks, `/health`); internal router for workers; CSRF rule; identity headers; admin functions that write the instance DB (`add_user`, `add_company`). |
| `src/auth.rs` | Argon2 passwords, session tokens (only hashes stored), login throttle, directory users. |
| `src/ldap.rs` | LDAP (LLDAP) sign-in: service bind, search, user bind; group → role mapping. |
| `src/notify.rs` | Notification channels (webhook, Telegram, e-mail, Web Push), per-person channel API, SSRF-safe resolver, delivery endpoint for workers. |
| `src/telegram.rs` | Two-way Telegram: link code endpoint `POST /api/me/channels/telegram/link`, `/start <code>` linking, the `getUpdates` poll loop, replies to notifications and answers to open questions posted as task comments and button presses decided through the worker, as the person. |
| `src/telegram/agent_chat.rs` | Chatting with an agent from Telegram: `/chat`, `/stop`, messages to the open chat, and the loop that passes answers on. |
| `src/notify_settings.rs` | The instance's transports (public URL, bot token, SMTP) set on the System page, sealed in `instance.db`. |
| `src/cli.rs` | Pinned CLI versions: install into `data_dir/cli/<v>`, probe, activate, roll back, per-company pin; latest-version check; probe token. |
| `src/setup.rs` | `hyperhq setup`, the first-run wizard (root): asks everything, prepares and checks (OS user, sandbox, CLI probe), then writes through `admin …` children run as each file's owner (`runuser`); the company-side admin commands. |
| `src/system.rs` | System inbox of the Owner (`/api/system*`): notices, daily CLI version check, one-click install job, rollback, probe token. Never installs on its own. |
| `src/ops.rs` | `admin snapshot`, `admin update` (snapshot, swap, restart, health check, auto-rollback), `admin rollback [--restore]`, skill import. |
| `src/mcp_stdio.rs` | The MCP stdio server inside runs; forwards `tools/list` and `tools/call` to the worker; answers a failed `pre_tool_use` with `deny`. |

### Runs (shared by task runs and chats)

| File | Responsibility |
|---|---|
| `src/adapter/mod.rs` | `RunSpec` (everything to start one run) and the `RuntimeAdapter` trait. |
| `src/adapter/claude.rs` | `ClaudeCli` builds the `claude -p` command line; `PinnedCli` picks the active version or the configured fallback. |
| `src/run/sandbox.rs` | `SandboxMode`, `SandboxPlan`, `bwrap_args`. |
| `src/run/supervisor.rs` | Spawns the process group, writes the briefing, reads stdout line by line (capped), watchdog, stop escalation, stderr tail. |
| `src/run/outcome.rs` | `StopReason`, `RunReport`, `Outcome` and `decide()`. |
| `src/run/retry.rs` | Per-agent retry policy (backoff or fixed attempts). |
| `src/run/resume.rs` | Session resume (the default for task runs, `session: fresh` opts out), keeping transcripts between sandboxed runs, and the fall-back to a fresh run. |
| `src/run/briefing.rs` | The capped briefing (why, task, last comments), the follow-up prompt of a resumed run (new comments only) and trigger notes. |

### Worker

| File | Responsibility |
|---|---|
| `src/worker/departments.rs` | Departments: CRUD, members, merge, the default department of new things (`default_for`), the lead of a task's department, the `reports_to` rule. |
| `src/worker/mod.rs` | Worker start-up: open DB, bind sockets, build the scheduler (env allow-list, secrets, MCP, sandbox), recover, spawn loops, serve, drain on stop. |
| `src/worker/api.rs` | The company HTTP API (106 route paths), the `Actor` extractor, `check()`, service-key scopes, task/comment/wake helpers used by MCP too. |
| `src/worker/authz.rs` | `Role`, `ProjectRight`, `Permission`, `Actor::can` (rights); `Object`, `visible` (who sees what). |
| `src/worker/scheduler.rs` | The run queue: tick, limits, start/execute/finish, process setup (secrets, settings, skills), MCP config, sandbox plan, recovery, shutdown/drain, cleanup. Every successful tick pings systemd's watchdog (`src/sdnotify.rs`; `WatchdogSec=60` in the worker unit). |
| `src/worker/chat.rs` | Live chats: one CLI with open stdin per chat, chat pool, idle close, chat → task. |
| `src/worker/mcp.rs` | HyperHQ's MCP tools for agents: `RunCaller` (run-token auth), tool schemas, dispatch, questions, plans, proposals. |
| `src/worker/approvals.rs` | Permission prompts (`approve`, the `manual` wait), matching and handing out decisions, the `PreToolUse` and `PermissionDenied` hooks, the wake note's decided calls. |
| `src/worker/workspace.rs` | Task folders, per-task git clone from a bare repo, project folder links, results copy and cleanup, the hardened `git()` helper. |
| `src/worker/store.rs` | SQL for agents, tasks, comments, runs, inbox (plain functions on a connection). |
| `src/worker/domain.rs` | Projects, mission, goals, settings, @mentions, reminders, dependencies and the wakes they cause. |
| `src/worker/agents.rs` | AGENT.md parse/validate/render, revisions, permission flags → CLI permission rules, `grants_beyond`. |
| `src/worker/secrets.rs` | The vault (XChaCha20-Poly1305), hard-lock names, per-run materialisation. |
| `src/worker/connectors.rs` | Connector library; which connectors a run gets; render into `mcp.json` with `secret:` values resolved. |
| `src/worker/sudo.rs` | Commands as root on a runner (§8.10): `request_sudo`, its wait, what the root helper fetches and reports. The helper itself is `src/runner/root.rs`. |
| `src/worker/hosts.rs` | Remote hosts (§8.9): table and validation, the in-memory `Board` (health, which run holds which host, `claim`/`release`), the run's ssh files, key generation, the probe loop. |
| `src/worker/skills.rs` | Skill library; copy an agent's skills into the run's private dir. |
| `src/worker/grants.rs` | Grants of secrets (everyone, department, agent) and connectors (department, project); `for_run` gives what one run may receive. |
| `src/worker/gates.rs` | External approval gates (`docs/approval-gate-interface.md`): submit, poll, decide, store credentials. |
| `src/worker/hypergate.rs` | Server access through HyperGate (§8.11): `server_read`, `server_run` and `server_session` over interface v2, the wait and the park. |
| `src/worker/mail.rs` | Agent mail drafts and sending them after a person decides. |
| `src/worker/nextcloud.rs` | Deck board ↔ tasks and WebDAV folder ↔ documents mirror. |
| `src/worker/notify.rs` | Notification outbox: queue with the inbox item, drain to the front, backoff. |
| `src/worker/routines.rs` | Routines: cron next-fire, overlap policy, firing. |
| `src/worker/templates.rs` | Agent templates from git sources pinned to a commit (bare clones, diff before re-pinning). |
| `src/worker/usage.rs` | Token/cost accounting, monthly budgets, 80 % warnings and 100 % stops, usage report. |
| `src/worker/ratelimit.rs` | How long a rate-limited credential is skipped (default, clamp). |
| `src/worker/audit.rs` | Append-only audit log: `Who`, `record`, paging. |
| `src/worker/notes.rs` | Private notes: storage, and for which reader a note is shared (the `shared` input of `visible`). |
| `src/worker/documents.rs` | Documents with revisions (optimistic `base_revision`), passage comments, attachments, search. |
| `src/worker/search.rs` | Company-wide full-text search: the user's words as a quoted prefix query, hits per kind with snippets, each hit filtered through `visible` before it counts; result names into the index. |
| `src/worker/artifacts.rs` | Result files: list, open without following links (`O_NOFOLLOW` per component), content types. |
| `src/worker/files.rs` | Files people attach to a task: names and limits, add (temp file, then rename), remove, copy into a run. Routes `/tasks/{id}/files`. |

### Other crates and tests

| File | Responsibility |
|---|---|
| `crates/fake-claude/src/main.rs` | Scripted stand-in for the `claude` CLI (§10). |
| `crates/fake-claude/scenarios/*.jsonl` | Scenario scripts selected by `--model fake:<name>`. |
| `crates/fake-claude/fixtures/real/*.jsonl` | Recorded output of the real CLI, parsed in `src/stream.rs` tests. |
| `crates/hyperhq/tests/support/mod.rs` | `Stack`: starts real front and worker processes against fake-claude. |
| `crates/hyperhq/tests/e2e.rs` | End-to-end flows, plus the ignored real-CLI smoke test. |
| `crates/hyperhq/tests/paperclip_regressions.rs` | One test per failure mode of the predecessor (spec §18). |

### Web UI (`web/src`, React 19 + Vite, no router or state library)

| File | Responsibility |
|---|---|
| `main.tsx` | Mounts `<App/>`. |
| `App.tsx` | Session check (`/auth/me`), login form, re-login overlay on `SESSION_ENDED`, the shell (`navBlocks`: work, team, company and, for admins, admin; keys 1-9), the nav search (`Jump`: title hits on the client, `GET /search` hits grouped by `jumpGroups`) and view selection by route. |
| `api.ts` | `api()` fetch wrapper (always JSON, raises `ApiError`, fires `SESSION_ENDED` on 401), `apiText()`, `co(method, path)` for company calls (`/api/company/…`), shared types. |
| `router.ts` | Hash routes without a company: `#/dashboard`, `#/inbox`, `#/tasks/<id>`, `#/notes/<id>`, `#/team/agents`, `#/team/people`, `#/company/mission|costs`, `#/admin/<section>` (`ADMIN_SECTIONS`) and `#/me`: `parse`, `href`, `useRoute`. |
| `poll.ts` | `usePoll`: load now and every N ms while the tab is visible; only the newest answer wins. |
| `events.ts` | Turns stored stream-json lines into readable lines for the live run view. |
| `board.ts` | Board columns and sorting; the list view's orders (`sortList`, newest activity first by default) and the view and order kept in `localStorage` (`board-prefs`). |
| `markdown.tsx` | Minimal Markdown → React elements (no HTML): result previews, pages, notes, and with `breaks` the bubbles and steps of threads and chats. |
| `styles.css` | All styles. |
| `logic.test.ts` | Vitest unit tests for router, board, events, documents, labels, markdown. |
| `views/Dashboard.tsx` | The company at a glance: tiles, needs attention, budgets, running and queued runs (`/live` with tokens and last tool, `/queue`), recent audit entries (admins). Reads the Inbox sources through `loadInbox`; "blocks N more" comes from `blocks` in `GET /tasks`. |
| `views/Timeline.tsx` | The dashboard's timeline: runs, waits for a person and people's decisions of today, 7 or 30 days (`/timeline?from=&to=`, same reading rules as `/live`). |
| `views/Inbox.tsx` | "Waiting for me": inbox items, approvals, plans, proposals, mails, gate requests, task release. |
| `views/Board.tsx` | Kanban by status, or (`v`) a list newest activity first with unread tasks marked (`u` toggles, "Mark all read"); filters, new task. |
| `views/Task.tsx` | Task detail: thread, edit, dependencies, documents, runs with live protocol (polls `/runs/{id}/events?after=`), stop, artifacts. |
| `views/Agents.tsx` | Org chart; agent detail with AGENT.md editor, revisions, memory, skills, templates, start chat. |
| `views/Chat.tsx` | A live chat: messages, close, turn into task. |
| `views/Departments.tsx` | Department list with org chart, and one department's page: lead, inbox (triage), people, agents, projects, grants (`company/Grants.tsx`), budget and run limit, routines. |
| `views/Company.tsx` | Mission, goals, projects and rights, members and logins, settings, secrets, service keys, connectors, gates, Nextcloud. |
| `views/Costs.tsx` | Monthly usage report and budgets. |
| `views/Docs.tsx` | Documents: search, list, page with revisions and passage comments. |
| `views/Notes.tsx` | Private notes: list, note page with editor, sharing and turn into a task. |
| `views/Notifications.tsx` | The person's profile: notification channels (incl. Web Push via `public/sw.js`), password change. |
| `views/common.tsx` | `ErrorLine`, `useAction`, `when`, `Badge`. |
| `public/` | Served as is: `sw.js`, fonts, the logo (`favicon.svg` is the source; `favicon.ico`, `apple-touch-icon.png`, `icon-192.png`/`icon-512.png` are rendered from it) and `manifest.webmanifest` (name and icons only, no `display`, so nothing opens differently). |

---

## 5. Request flows

### 5.1 Login and session

```
Browser                      front (src/front.rs:250)                    instance.db
  │ POST /auth/login {username,password}  (JSON)
  │──────────────────────────▶ csrf_ok?  ──no──▶ 403
  │                           username := trim+lowercase
  │                           auth::login_lookup ───────────────────────▶ count failures (15 min) for throttle_key
  │                             ≥5 ──▶ 429                                insert a failure row now
  │                           spawn_blocking: login_check (argon2;        user row (or none)
  │                             unknown username verifies a dummy hash;
  │                             every 401 takes ≥ 1 s)
  │                           no local match and [ldap] set?
  │                             ldap::authenticate → directory_login → auth::directory_user
  │                             (background: PUT /members/{id}/sync on each mapped company)
  │                           auth::login_record ───────────────────────▶ success: clear failures, purge expired
  │                                                                       sessions, insert sha256(token)
  │◀── 200 {user} + Set-Cookie hyperhq_session=<token>; HttpOnly; SameSite=Lax; Path=/; Max-Age=30d; Secure
```

- Throttle: `MAX_FAILURES = 5` in `FAILURE_WINDOW_MS = 15 min` (`src/auth.rs:17`), counted per
  `throttle_key` (lowercase printable ASCII only, `src/auth.rs:291`) so every spelling of a login
  shares one count. The attempt is recorded before the password check, so parallel guesses cannot
  slip through (`src/auth.rs:302`).
- Sessions: 30 days for local users, slid forward at most once an hour on use
  (`src/auth.rs:411`); directory users get 12 hours, never extended (`DIRECTORY_SESSION_MS`).
  `Secure` is on unless `front.secure_cookies = false` (dev only).
- Password change (`POST /auth/password`) goes through the same throttle and ends every other
  session (`src/auth.rs` `set_password_hash`); admin reset via `PATCH /api/users/{id}` ends all.
- LDAP vouches only for directory users or new people. A local account is linked by an instance
  admin (`PATCH /api/users/<id> {"directory": true}`); the next directory sign-in whose uid equals
  its username binds it and keeps the user id. A local username shadows the same uid, so while a
  local `admin` exists the directory's `admin` cannot sign in (the local admin is the break-glass
  login). Directory accounts never accept a local password. Marking an account that was turned
  local again drops its old link (an entry recreated under a new id) and the missing mark; turning
  an account local clears the missing mark too, since the presence job skips local accounts.

### 5.2 A browser API call through the front to a worker

Example: `PATCH /api/company/tasks/<id>`.

1. **Route** — `/api/company/{*rest}` → `proxy` (`src/front.rs:761`).
2. **Authenticate** (`src/front.rs:184`): a `Bearer ghq_sk_<slug>_…` header is a service key and is
   passed through unchecked (the worker checks it); anything else needs a live session cookie, and
   mutating methods must pass `csrf_ok`.
3. **Company**: the slug comes from `the_company` (the one row in `companies`), never from the path;
   without a row the answer is 503 `no company yet` (after auth).
4. **Path filter**: first segment `internal`, `health` or `mcp`, or any `.`/`..` segment → 404.
   The raw (still percent-encoded) path and query are forwarded; body limit 16 MiB.
5. **Identity headers** (`src/front.rs:223`), built from scratch so nothing the client sent under
   these names survives: `x-hyperhq-front: <front secret>`, `x-hyperhq-user-id`,
   `x-hyperhq-user-name`, `x-hyperhq-instance-admin: 0|1` — or just the `authorization` header for
   a service key.
6. **Worker socket** `run_dir/home.sock` (`uds::Client`).
7. **Worker middleware** `key_scopes` (`src/worker/api.rs:201`): only for bearer requests; the
   matched route must be in `KEY_ROUTES` with a scope the key has, else 403.
8. **`Actor` extractor** (`src/worker/api.rs:115`): a bearer token is looked up in `service_keys`;
   otherwise `x-hyperhq-front` must hash to the `front_auth_hash` the worker learned from the front
   (`learn_from_front`, `src/worker/mod.rs`). The role comes from `members`; the Owner is
   `Admin`.
9. **Handler**: runs inside `api::db(...)` on the blocking pool; calls
   `see(&actor, &Object::…)` to read or `check(c, &actor, Permission::…, project)` to change
   (`src/worker/api.rs`), opens a transaction,
   changes data, writes `audit::record` in the same transaction, commits. Wakes (agent runs) are
   enqueued after the commit (`st.sched.enqueue`, which also `poke()`s the tick loop).
10. **Response**: the front copies status, content type, `content-disposition` and
    `content-security-policy`, and adds `x-content-type-options: nosniff`. An unreachable worker is
    502.

Routine webhooks (`POST /hooks/{routine}`, `src/front.rs:98`) skip the session: the front
forwards only `x-hyperhq-token` and the body (up to 16 KB; a larger one is replaced by the header
`x-hyperhq-body-too-large`) to the worker's `/internal/routines/{id}/webhook`, which compares
its hash with `routines.webhook_hash`, requires `enabled = 1`, and refuses a second firing within
60 s with 429 (`src/worker/api.rs`). With `routines.pass_body`, an oversized body is 413 and a
non-UTF-8 one 400, both only after the token matched. Every other failure looks like 401 to the
caller.

### 5.3 An agent's tool call (MCP)

```
claude CLI ──stdin──▶ hyperhq mcp-stdio (src/mcp_stdio.rs:45)
   {"method":"tools/call","params":{"name":"comment","arguments":{…}}}
                         │ token from --token-file (<private>/token, 0600)
                         │ POST /mcp/call  Authorization: Run <token>   over run_dir/<slug>.mcp.sock
                         ▼
               worker mcp_router → RunCaller extractor (src/worker/mcp.rs:54)
                 sha256(token) = runs.token_hash AND runs.status='running'
                 → run id, agent, task, mentioned?, reviewing?, chat?
               call_tool → dispatch (src/worker/mcp.rs:328) → tool → reuse api::*_as helpers
                         ▼
   {"content":[{"type":"text","text":…}],"isError":false|true}  ──stdout──▶ CLI
```

- `initialize` and `ping` are answered by the bridge itself; it supports MCP protocol versions
  `2025-11-25` back to `2024-11-05` (`src/mcp_stdio.rs:15`).
- The token is created per run in `write_mcp_config` (`src/worker/scheduler.rs:544`); only its hash
  is stored, and `finish` sets `token_hash = NULL`, so a token is valid only while its run runs.
- Tool errors become `isError: true` text the agent can read; `approve` (the CLI's
  `--permission-prompt-tool mcp__hyperhq__approve`) always answers a decision JSON, even on
  internal errors (`src/worker/mcp.rs:213`). `approve` itself is in `src/worker/approvals.rs`.
- The bridge handles one message at a time, so a waiting call (`approve` of a `manual` agent,
  `request_sudo`) holds the run's other HyperHQ calls.

Tools (`src/worker/mcp.rs:127`): `get_task`, `get_comments`, `search`, `comment`, `set_status`,
`set_title`, `create_subtask`, `ask_human`, `propose_agent_change`, `approve`, `report`,
`propose_plan`, `send_mail`, `request_approval`, `get_approval`, `read_knowledge`, `write_knowledge`.
A chat run gets only `get_task`, `get_comments`, `search`, `read_knowledge`, `approve` (`CHAT_TOOLS`,
line 52), and `approve` in a chat always denies. `pre_tool_use` and `permission_denied` are for CLI
hooks only (every run's settings deny them to the model); in a chat they answer `{}`.

`ask_human` takes 2–4 `options` (`label` of at most 40 characters without `@`, optional
`consequence`) and then needs `recommended`, an index from 0. The thread comment lists them and
`inbox.choices` stores them (`store::upsert_question`; a new question on the task replaces them).
A click in the Inbox or Task view posts the comment "Answer: <label>" through
`POST /tasks/{id}/comments`, so it resolves the question and wakes the agent like a typed answer.
With `ask_human: assume` the agent is told to go on with the recommended option.
`AskUserQuestion` (through `approve`) keeps its options when it asks a single, single-choice
question whose options pass the same checks; "(Recommended)" at the end of a label marks the
recommended one, else it is the first. Otherwise only its text is asked.

---

## 6. The run lifecycle

### 6.1 States and triggers

```
           enqueue_run (coalesces per agent+task)                 finish (one transaction)
 wake ───────────────────────────────▶ queued ──tick: mark_running──▶ running ──supervise──▶ finished
 (assignment, comment, mention,          ▲   not_before_ms ≤ now                       outcome ┐
  agent_comment, agent_mention,          │                                                     │
  dependency_done, children_done,        └────── requeue: retry / rate_limit_resume / ─────────┘
  review, approval, reopened, routine,           resume_after_shutdown / recovered /
  triage, …)                                     mention_retry; a failed resume: same trigger
```

- `store::enqueue_run` (`src/worker/store.rs`) inserts a `queued` run unless one is already
  queued for the same agent and task; a queued run is upgraded to `review`/`approval`/`triage` when
  such a wake arrives, because those allow more.
- **One run per agent and task** (spec §6.4): `tick` never starts a queued run while the same
  agent has a running run on the same task, whatever `per_agent` allows. A wake during a run (a
  comment, an answer, …) therefore waits in the one queued run, which folds every further wake,
  and starts after the running run has finished. That run resumes the session and is given every
  comment posted since the session's last run began (§6.3, step 7), so three comments make one
  follow-up run that sees all three. If the running run closed the task (`done` by the agent
  itself) while a person's `comment` wake waited, the waiting run opens the task again with a
  system comment instead of being skipped (`closed_since`); a task a person closed stays closed.
- **Steer** (spec §6.4): a comment or @mention wake goes through `Scheduler::wake_for_comment`
  first. If the agent has a running, not stopping run on the task that may take it (`steerable`:
  not a review, triage or answer-only run, and a plain comment never into a mention run), the
  comment is written to that run's stdin (`briefing::steer_message`) and the wake waits for the
  CLI's echo (`--replay-user-messages`, matched by the `uuid` HyperHQ sent, else by text). Echoed:
  a `steered_comments` row (migration 043), no queued run, and a resumed run's follow-up prompt
  leaves the comment out once that run succeeded (`store::comments_since`). Not echoed before the
  run's stdin closed: the usual queued run, created as of the comment (`store::enqueue_run_at`).
  The supervisor (`Input::Steer`, `src/run/supervisor.rs`) sends the briefing as the first user
  message and closes stdin when a turn ends with every message confirmed, so the CLI exits; with
  messages still unconfirmed it waits up to `STEER_ACK_GRACE` (30 s) for their own turn. A
  stopping run takes nothing. `POST /tasks/{id}/comments` with `interrupt: true` (right: the
  run's stop button's) stops the assignee's run (`stop_task_runs`, outcome `stopped`; unlike the
  stop button it does not block the task) and queues the comment's run, which starts once the
  stopped run ended. That run resumes the last successful session, so it does not see what the
  stopped run did, only the thread.
- `not_runnable` (`src/worker/scheduler.rs:1185`) is checked when the run starts: done/cancelled
  tasks run only for `review` (done ones also for a person's `mention`, whose agent may then
  `take_over`); a non-assignee runs only for mention/review/triage triggers; a blocked
  task runs only for `HUMAN_WAKES` (assignment, comment, mention, reopened, approval); open
  dependencies allow only comment/mention/triage. A skipped run is finished as `stopped` with the reason.
- `requeue_trigger` (line 2248) keeps mention runs as `mention_retry`, reviews as `review` and triage as `triage`.
- **Handover and triage** (`handover_as`, `announce_triage` in `src/worker/api.rs`): `POST
  /tasks/{id}/handover` clears the assignee through `update_task_as` (which stops running runs),
  clears a project of another department, sets the target `department_id` and `triage = 1`. A task
  created with an explicit `department_id`, no assignee, by someone outside that department starts
  with `triage = 1` too. The department's lead then hears of it: a person gets a personal
  `handover` inbox item, an agent lead is enqueued on the task with trigger `triage` (its briefing
  says to assign, not to work), and without a lead the item is shared. Any new assignee sets
  `triage = 0` and resolves the item.

### 6.2 The scheduler tick and its limits

`run_loop` (`src/worker/scheduler.rs:1143`) does, every `tick_ms` or on `poke()`:
`domain::send_reminders` → `fire_routines` → `tick`. Errors are logged at most once a minute.

`tick` (line 978), under `tick_lock`:

1. Stops if shutting down.
2. (No company-wide stop any more: whether a Claude credential is free is checked per run in
   step 6, so a department with its own key keeps working while the company's credentials are blocked.)
3. Loads queued runs with `not_before_ms ≤ now` and all running runs.
4. **Limits** (`[limits]`, `src/config.rs:86`; counted per company worker):
   `per_agent` (default 1) counts only task runs, so an open chat never blocks task work;
   `global_tasks` (default 4; the example config sets 2) caps running task runs; `chat_pool`
   (default 2) caps chats (enforced in `chat_send`, `src/worker/chat.rs:240`).
   **Remote hosts** (§8.9): a run of an agent with `hosts:` needs, per label, a reachable, not
   paused, set-up host with fewer than `max_runs` runs on it; `Board::claim` records the pick
   (released when the run's private dir is removed, `drop_private`). A task is bound to the host
   its first run got per label (`task_hosts`): its later runs wait for that host. Otherwise the
   run stays queued; the API shows the labels (or the bound host) as `waiting_for_hosts`.
5. **Budgets**: `usage::exhausted` (`src/worker/usage.rs`) checks the agent's AGENT.md budget,
   the task's project budget, the budget of the task's department (a chat: the agent's) and the
   company budget for the current month; a used-up budget leaves the run queued and files one
   inbox item per scope and month. A department's spending is the tokens of the runs with its
   `runs.department_id`.
6. **Credential**: `credentials::choose` for the run's department (the task's, until the run
   starts) leaves the run queued while no Claude credential is free (see below).
   **Department limit**: `store::department_full` leaves a task run queued while the task's
   department already has `departments.run_limit` task runs running (NULL: no limit of its own).
7. Claims with `store::mark_running` (`UPDATE … WHERE status='queued'`), which also stores the
   task's department in `runs.department_id`, and `start()`s it. Chats store their agent's
   department when their run row is written.
8. Records `last_tick_ms` (shown by `/health`).

**Credentials, rate limits and used-up credit.** Claude credentials are rows of `credentials`
(`department_id` NULL for the company's list, `kind` api_key/subscription, `label`, `position`);
the value is the vault secret `claude:<id>`, reachable only through `credentials` and the
`/credentials` API (the secrets API refuses and hides those names). A run gets exactly one, chosen
by `credentials::choose` (`src/worker/credentials.rs`): its department's list top to bottom, then
the company's, skipping blocked ones; with none stored, the CLI's own login (`login`, treated as a
subscription). The CLI itself would take a set `ANTHROPIC_API_KEY` over anything else in `-p`
mode and has no fallback, so `process_setup` removes all credential variables from the run's
environment and sets only `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` for the chosen one;
`runs.credential` records its id. Blocks live in `credential_state` by id (`exhausted`, no end;
`rate_limited` until a time). A `rate_limited` run clamps the reset to 1 min – 8 days
(`src/worker/ratelimit.rs`) and blocks only its own credential (extend-only, `mark_limited`);
tokens of different Claude accounts have their own limits, so the next one in the list is used. A run
whose `assistant` event carries `error: "billing_error"` (the CLI's synthetic "Credit balance is
too low", read from CLI 2.1.312) ends `credit_exhausted`: the credential is marked exhausted, the
first run to notice files one `credential_exhausted` notice, and the run is queued again with the
same attempt. "Use again" (`POST /credentials/{id}/reset`) or a new value clears a block. At start `migrate_legacy` moves the
old fixed secrets (`ANTHROPIC_API_KEY`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY_FALLBACK`,
`ANTHROPIC_API_KEY:<dept>`) into the lists, re-encrypted under `claude:<id>` (the vault binds the
name); with the fallback key the subscription stays first.

### 6.3 Preparing a task run (`execute`, `src/worker/scheduler.rs:701`)

1. In one transaction: load agent and task, apply `not_runnable`, move an `open`/`blocked` task
   to `in_progress` (unless it waits for dependencies).
2. **Task folder** (`Layout::prepare`, `src/worker/workspace.rs:118`): `tasks/<id>/results/`
   always exists.
   - **Repository project**: under a per-repository lock, the bare clone
     `repos/<project>.git` is created once (`git clone --bare`) and then fetched with
     `+refs/heads/*:refs/remotes/origin/*`; its HEAD follows the remote default branch and local
     branch refs are deleted; the bare repo's config pins `gc.auto=0`, `gc.pruneExpire=never` and
     `maintenance.auto=false`, because task clones borrow its objects. The task gets **its own
     repository**, built in `staging/<task-id>` (a folder no run can reach, so an agent cannot plant
     a filter or link while the worker's git works there) and renamed to `tasks/<id>/repo/`:
     `git init -b task/<task-id>`, `objects/info/alternates` pointing at the bare repo's objects (by
     the same absolute path the sandbox mounts, not a resolved one), a fetch of
     `refs/remotes/origin/*` from the bare repo, checkout of the default branch as
     `task/<task-id>`, `origin` set to the real URL, `push.autoSetupRemote`. A `repo` that is a
     link, or has no real `.git` directory, is removed and rebuilt; the worker never runs git
     inside a task's clone after creating it. The bare repo is shared by all tasks of the project
     and is read-only in runs. (Older docs say "worktree"; the code uses this clone-with-alternates
     since `113a6a5`.)
   - **Folder project**: a `project` symlink to the canonical folder.
   - Only remote URLs are allowed (`https://`, `ssh://`, scp-style; `allowed_repo_url`, line 255).
   - Every git call goes through `workspace::git` (line 19): hooks off, fsmonitor off, `ext::`
     transport off, `gc.auto=0` (task clones borrow objects), no prompts, 10 min timeout; in a
     `*.git` directory it sets `GIT_DIR`/`GIT_COMMON_DIR` and removes a planted `commondir`.
   - **Attached files** (`files::copy_into`, both local and runner runs): the task's files are
     copied to `run-secrets/<run>/attachments/` and the prompt names them. The private folder is
     already mounted and already travels in a runner's job, so neither sandbox nor runner differ.
3. **Briefing** (`src/run/briefing.rs:51`): mission/goal chain ("why"), the task, the last 10
   comments (4 KiB each), capped at 32 KiB, plus a trigger note for reviews. It is piped to stdin,
   never put in the environment.
4. **Process setup** (`process_setup`, line 265) in `run-secrets/<run>/` (0700):
   - environment = the worker's allow-listed variables (`PASS_ENV`, `src/worker/mod.rs:38`) plus
     secrets: those granted to the run (`grants::for_run`, §7.4), materialised by
     `secrets::materialize`; the agent's `secrets:` list is only checked against them, and a
     mismatch files a `secret_not_granted` inbox item; plus
     exactly one Claude credential chosen by `credentials::choose` (§6.2), stored in
     `runs.credential`; plus the git identity: `GIT_AUTHOR_NAME`/`GIT_COMMITTER_NAME` and
     `GIT_AUTHOR_EMAIL`/`GIT_COMMITTER_EMAIL` from the settings `git_author_name` and
     `git_author_email` of the task's project (a chat: the company's), `{agent}` replaced by the
     agent's name (`domain::git_identity`), also named in the prompt;
   - in the sandbox a fresh `CLAUDE_CONFIG_DIR` and `HOME` inside the private dir;
   - the agent's `skills:` copied to `skills/.claude/skills/<name>/` (passed with `--add-dir`);
   - `settings.json`: permission rules from AGENT.md flags (`agents::permission_rules`,
     `src/worker/agents.rs:541`) and `autoMemoryDirectory = agents/<id>/memory`. Task runs that are
     not mention, review or triage runs also get hooks (`approvals::add_hooks`, `mcp_tool` on the `hyperhq` server):
     `PermissionDenied` in `auto`, `PreToolUse` when the agent has a decision on the task that
     still applies.
5. **Prompt file** `prompt.md`: the agent prompt + secret-file note + language note (setting
   `agent_language`) + where results go + the git branch note. Passed with
   `--append-system-prompt-file`.
6. **MCP config** `mcp.json` (`write_mcp_config`, line 544): the `hyperhq` server
   (`<exe> mcp-stdio --socket <slug>.mcp.sock --token-file <private>/token`; `alwaysLoad`,
   so its tool descriptions are in context from the start) plus the agent's
   connectors that the run's department or the task's project was granted, and the project's
   connectors (personal agents get only their own; `connectors::for_run`), with `secret:NAME`
   and `Bearer secret:NAME` values resolved: a granted connector carries its secrets, they need no grant of their own.
   Missing and ungranted connectors file a `connector_missing` inbox item.
7. **Resume** (`src/run/resume.rs`, the default; `session: fresh` in AGENT.md turns it off): the
   last successful session of this agent on this task is passed as `--resume`, and the briefing is
   replaced by a follow-up prompt (`briefing::follow_up`): the task status, the trigger and every
   comment since that session's last run started, without the agent's own, plus the trigger notes.
   A run starts fresh with the full briefing instead when there is no such session, the agent's
   AGENT.md got a revision since that run started (as Paperclip does on a changed config), the
   session already failed to resume once (a `resume_failed` run with that `resumed_from`), the run
   goes to a remote runner (its transcript would stay on the Mac and is not uploaded yet), or, in
   the sandbox, the transcript was not kept. In the sandbox the CLI's config dir lives in the run's
   private dir and goes with it, so after a successful run the worker copies its
   `claude-config/projects/` (folders and regular files only, `O_NOFOLLOW`, at most 256 MiB, else
   nothing is kept) to `sessions/<task>/<agent>/`, and copies it into the next run's config dir
   before the CLI starts. Without the sandbox the CLI keeps its transcripts in its own config dir.
   Kept sessions are removed with the task folder and when a project's tasks are deleted.
8. **Command** (`src/adapter/claude.rs:12`):
   `claude -p --output-format stream-json --verbose --model M --effort E --permission-mode P
   --setting-sources project --strict-mcp-config --append-system-prompt-file P [--resume S]
   --input-format stream-json --replay-user-messages
   [--add-dir SKILLS] --settings S --mcp-config C --permission-prompt-tool mcp__hyperhq__approve`,
   run in the work directory (the clone or the task folder). Task runs take stream-json on stdin
   (the briefing first, steered comments later); chats use `--input-format stream-json` alone. The binary is the company's pinned CLI
   (`PinnedCli`).
   `P` is the agent's `permission_mode` (`manual`, `auto`, `bypassPermissions`), capped by
   `process_setup`: `bypass` runs as `auto` in chats, in mention, review and triage runs, and
   without a sandbox, on the server or on a runner that reports none (`--no-sandbox`, dev only),
   then with a `bypass_refused` inbox item.

### 6.4 The sandbox plan (`sandbox_plan`, `src/worker/scheduler.rs:807`; `bwrap_args`, `src/run/sandbox.rs:59`)

| Path | Mount | Why |
|---|---|---|
| `/usr`, `/etc/ssl`, `/etc/resolv.conf`, `/etc/hosts`, `/etc/passwd`, `/etc/group`, `/etc/nsswitch.conf`, `/etc/ca-certificates`, `/etc/alternatives`, `/opt` | read-only (`--ro-bind-try`) | The system (`SYSTEM_RO`) |
| `/bin`, `/sbin`, `/lib`, `/lib64` | symlinks into `/usr` | Merged-/usr |
| `/proc`, `/dev`, `/tmp` | fresh proc, minimal dev, tmpfs | |
| hyperhq binary, `data_dir/cli`, the fallback CLI's install prefix | read-only | Run the CLI and `mcp-stdio` (`src/worker/mod.rs:102`) |
| connector programs (`stdio` commands) | read-only, the file only; refused if inside `data_dir` | `mount_programs`, line 432 |
| `repos/<project>.git` | read-only | Objects of the task clone (`project_ro_paths`) |
| `tasks/<task>` | read-write | The task folder |
| `agents/<agent>/memory` | read-write | The agent's memory |
| `agents/<agent>/cargo-target` | read-write | The agent's Cargo build dir (`CARGO_TARGET_DIR`), shared by its local runs |
| `run-secrets/<run>` | read-write | Prompt, settings, token, secrets, copies of the task's attached files, CLI config/home |
| project folder (folder projects) | read-write | `project_paths`, refused if inside or above `data_dir` |
| `<slug>.mcp.sock` | bind | The only HyperHQ socket visible |
| `.claude/` in the task folder and work dir | empty tmpfs, remounted read-only | No planted settings/hooks load |

Flags: `--unshare-all --share-net --die-with-parent`, **no** `--new-session` (the CLI must stay in
the process group the supervisor signals; bwrap does not forward signals), `--chdir <workdir>`.
With `sandbox = "off"` (the default) runs are not isolated from each other, so the worker refuses
to start unless the config also says `dev = true` (`Config::check_sandbox`, development machines
only); a dev worker logs it and `/health` reports `"sandbox": "off"`. Feasibility on a host:
`ops/spikes/sandbox-check.sh`, background in `docs/spikes/sandbox.md`.

### 6.5 Process supervision (`src/run/supervisor.rs`)

- Spawn with `env_clear()` + the run's env, `process_group(0)` (the CLI leads its own group),
  piped stdio, `kill_on_drop`; the pid is stored with the briefing size.
- The briefing is written to stdin; for chats stdin stays open and forwards messages.
- Stdout is read line by line, each line capped at `MAX_EVENT_BYTES` (1 MiB) + 1
  (`read_line_capped`). A cut-off line is not dropped: `stream::salvage` still reads the
  `tool_use_id`s a huge tool result closes and whether a huge final result succeeded. Every line goes to an unbounded channel; a writer task stores batches in
  `run_events` in one transaction, so a slow disk never blocks the pipe.
- **Watchdog** (line 44): the silence timer (`limits.silence_timeout_min`, default 10) is paused
  while any `tool_use` is open (matched by `tool_result` ids); `max_run_min` (default 60) always
  applies. `0` means off. Minutes are `limit_minute_ms` long (tests shorten them).
- **Stop escalation** (`begin_stop`, line 235): SIGINT to the group, SIGTERM after
  `sigint_grace` (20 s), SIGKILL after `sigterm_grace` (10 s). Triggers: watchdog, a stop request
  (`User`, `Shutdown`, `WaitingHuman`), or a rate-limit event in the stream.
- From the moment a task run's stop is requested, the scheduler marks it as stopping
  (`mark_stopping`, in memory): a decision is then not handed to its waiting call but wakes the
  agent.
- After the CLI exits, the whole group is SIGKILLed (backgrounded tools die), stdout is drained for
  up to 2 s, and the last 16 KiB of stderr kept.
- **Drain on stop** (`Scheduler::shutdown`, `src/worker/scheduler.rs:1104`): no new runs or chats,
  chats' stdin closes, running runs get `drain_secs` (120) to finish, then the rest get
  `StopReason::Shutdown` → outcome `interrupted` → requeued without counting as a failure. The unit
  has `KillMode=mixed`, `TimeoutStopSec=180`.
- **Recovery on start** (`recover_on_start`, line 932): wipes `run-secrets/`, resets mails stuck in
  `sending`, kills orphaned CLI process groups (`kill_orphan`), finishes `running` runs as
  `interrupted` and requeues them with the same attempt number.

### 6.6 Stream protocol and outcome

`stream::parse_line` (`src/stream.rs:104`) reads only structured fields: `system/init`,
`assistant` (tool_use ids, top-level `error` such as `authentication_failed`/`rate_limit`, usage per
message id), `user` (tool_result ids), `rate_limit_event`, `result`. Model or tool text is never
interpreted (a tool printing "please log in" is not an auth failure). Unparseable lines are stored
and ignored.

`outcome::decide` (`src/run/outcome.rs:47`):

| Outcome | When | `finish` does (`src/worker/scheduler.rs:915`) |
|---|---|---|
| `success` | a successful `result` event | posts the agent's `report` (or the result text) as a comment |
| `error` | an unsuccessful `result` | retry policy (or resume fallback) |
| `crashed` | no `result` | retry policy (or resume fallback) |
| `timeout_silence`, `timeout_max_runtime` | watchdog stop without success | retry policy |
| `auth_failure` | `authentication_failed` in the stream | blocks the task, `auth_failure` inbox item, no retry |
| `rate_limited` | rate-limit event or error without success | blocks the credential (§6.2); requeue now if another is free, else at the reset (`rate_limit_resume`) |
| `credit_exhausted` | `billing_error` in the stream without success | marks the credential exhausted, one `credential_exhausted` inbox item, requeue now with the same attempt (`credential_switch`) |
| `interrupted` | shutdown stop | requeue now (`resume_after_shutdown`) |
| `stopped` | stop by a person / reassignment | nothing |
| `waiting_human` | `ask_human`, `approve`, the `permission_denied` hook, `request_approval`, `propose_plan` ended the run, or a failure after the run asked a person | nothing (the tool already blocked the task and filed the inbox item) |
| `resume_failed` | a resumed run failed | fresh run queued at once with the same trigger and the full briefing; not a failure, and that session is not resumed again |

Usage (`tokens`, `cost_usd`, `model`, `session_id`) is recorded for every outcome; tokens are the
larger of the `result` figure and what was streamed (`RunReport::charged_tokens`). After every run
`usage::warn_if_close` files one 80 % warning per scope and month.

### 6.7 Retries

`run::retry` (`src/run/retry.rs:40`), per agent in AGENT.md `retry:`:

- `backoff` (default, `notify_after: 3`): retry after 1 min × 2^(n−1), capped at 1 h; a
  `run_failing` inbox item every `notify_after` consecutive failures.
- `fixed { attempts }`: retry after 1 min until `attempts` failures, then block the task with a
  `run_failed` inbox item.

`store::consecutive_failures` (`src/worker/store.rs:555`) counts back over failures only; stops,
shutdowns and rate limits do not break the streak, and a run a person caused starts a new one.
Setup failures before the process starts (`fail_setup`) are treated as `crashed`.

### 6.8 Live chats (`src/worker/chat.rs`)

A chat is one CLI process with `--input-format stream-json` and stdin kept open, run in
`chats/<chat-id>/` with the same process setup, sandbox and MCP config as a task run (chat tool
set). Its run row is inserted directly as `running` (never queued). `chat_send` (line 201)
refuses while stopping, for a paused agent or an exhausted agent/company budget, and when
`chat_pool` slots are taken. The first stdin line carries the last 30 messages as history; each
`result` event becomes an agent message; the text and tool_use blocks of `assistant` events before it
become `chat_steps`, which `GET /chats/{id}` returns as `steps` (newest 1000) and the UI shows
between the question and the answer (`web/src/chat.ts`). The chat closes after `chat_idle_min` quiet minutes
(default 10): stdin closes, SIGINT after up to 30 s. Chat runs have no silence timeout, only
`max_run_min`. "Turn into task" creates a task from the transcript.

### 6.9 Notifications and cleanup after runs

- Inbox items (`store::upsert_inbox`, `store::notify_user`, `src/worker/store.rs:612`) write a
  `notifications` outbox row in the same transaction (§8.1).
- Hourly loop (`src/worker/mod.rs:136`): `clean_task_folders` removes folders of tasks finished
  more than `task_cleanup_days` (14) ago — re-checked under `tick_lock`, results copied to
  `projects/<p>/results/<task>/` first, never following links (`Layout::clean`,
  `src/worker/workspace.rs:231`); `clean_chat_folders` removes quiet chats' folders;
  `clean_cargo_targets` empties an agent's `cargo-target/` above `CARGO_TARGET_MAX_BYTES` (20 GB)
  while none of its runs is queued or running (Cargo never drops old build output); protocol lines
  of runs ended more than `protocol_keep_days` (60) ago are deleted in batches of 5000
  (`store::prune_protocols`). Reports, outcomes and usage stay.

---

## 7. Security model

### 7.1 Trust boundaries

```
 Internet/tailnet ──▶ tailscale serve ──▶ front (TCP, loopback)          boundary A: login, CSRF, sessions
 front ──▶ worker socket                                                  boundary B: front secret in headers
 agent (CLI + its tools, untrusted) ──▶ <slug>.mcp.sock                   boundary C: run token, may_write rules
 agent ──▶ files                                                          boundary D: bwrap mounts, OS user
 company A ──✕── company B                                                boundary E: OS users, 0700 dirs, separate DBs
```

| Boundary | Enforced by |
|---|---|
| A | Session cookie (`HttpOnly`, `SameSite=Lax`, `Secure`), `csrf_ok` (writes are `application/json`, or `application/octet-stream` for `PUT` uploads; both need a CORS preflight cross-site, which is never granted; `Origin` must match `Host`), login throttle, argon2 (`src/auth.rs`, `src/front.rs`). |
| B | Workers accept a person's identity only with the front's secret, whose sha256 they learn from `front.sock` (`WorkerState::is_front_secret`, `src/worker/api.rs:50`). Needed because agent processes share the worker's OS user. Service keys are checked against `service_keys` and limited to `KEY_ROUTES`. |
| C | Run tokens valid only while the run is `running`; tools act as the agent and `may_write` (`src/worker/mcp.rs:283`) limits writes to the run's task, its sub-tasks and tasks the agent created; mentioned runs may only read and comment in that thread. Reads (`get_task`, `get_comments`, `search`, `read_knowledge`, `list_inbox`, `get_approval`) are not limited to the agent's own task: they go through `authz::visible` as the agent (§7.6), which is open in v1. |
| D | bubblewrap plan (§6.4), `.claude/` masks, secrets only in the run's private dir, hardened git, `O_NOFOLLOW` for result files and memory files, symlink-safe cleanup. |
| E | One OS user and one 0700 directory per company; the front cannot read company dirs (`InaccessiblePaths`); `speaks_for` on `front.sock`; notifications from a worker only reach that company's members (`src/notify.rs:559`). |

### 7.2 What an agent can and cannot reach (sandboxed)

| Can | Cannot |
|---|---|
| Its task folder, its clone, the project's bare repo (read), a folder project's folder | Other tasks' folders, the originals of attached files, `company.db`, `secret.key`, snapshots, other runs' private dirs |
| Its agent's memory dir and Cargo build dir (`CARGO_TARGET_DIR`, shared by the agent's local runs, so one task's build can leave output another task of the same agent uses) | Other agents' memory and Cargo build dirs |
| Its run's private dir (token, its own secret files) | `<slug>.sock` (people API), `front.sock`, `instance.db`, `front.secret` |
| `<slug>.mcp.sock` with its run token | Worker-only secrets (`MAIL_SMTP_URL`, `MAIL_FROM`, `NEXTCLOUD_MIRROR_PASSWORD`, Claude credentials by name, gate tokens) |
| The network (filtered by nftables outside HyperHQ) | The merge-capable `GITHUB_TOKEN` without `may_merge` |
| The remote hosts it picked, over `ssh -F $HYPERHQ_SSH_CONFIG` (key in its private dir, deleted after the run) | Other hosts' keys (`HOST_KEY_*` are worker-only); a host's key outside a run that picked it |

On a remote host the agent has every right of the host's agent user (`hyperhq-agent` on a Mac,
no admin rights, `authorized_keys` with `restrict`): the bubblewrap sandbox does not reach there.

Without the sandbox (`sandbox = "off"`, allowed only with `dev = true`) an agent runs as `hq-<slug>` with full access to that
user's files and sockets; the front secret and service-key checks still keep it out of the people
API, and `speaks_for`/the member filter keep it from other companies on `front.sock`. Nothing
masks `.claude/` there either, so a hook in a repository's settings could allow what `manual` or
`auto` would stop.

### 7.3 Hard locks

| Lock | Mechanism |
|---|---|
| **Merge** | For agents without `may_merge`, `secrets::locked_name` (`src/worker/secrets.rs:175`) hands out `GITHUB_TOKEN_NO_MERGE` under the name `GITHUB_TOKEN` (as a run secret file and as a connector `secret:` value); if the twin is missing they get nothing. Settings also deny `gh pr merge *` and `git merge *` (`agents::permission_rules`). |
| **Mail** | Agents only call `send_mail`, which stores a draft, comments and files a `mail` inbox item. Sending is a person's `POST /mails/{id}/decide` (humans only, `src/worker/api.rs:2767`): claim `draft→sending`, send over `MAIL_SMTP_URL` (TLS required) from `MAIL_FROM`, then `sent` or back to `draft` with the error. Both secrets are worker-only. |
| **Approvals** | What the CLI would prompt for (rules marked `ask`, and in `manual` its own prompts) goes to `mcp__hyperhq__approve` (`src/worker/approvals.rs:305`): a pending `approvals` row and an inbox item. For `auto` and `bypass` agents the task is blocked and the run ended; a decision wakes the agent (`approval`). For `manual` agents the call waits up to 240 s: decided in time it is answered and nothing is woken, else the task is blocked and the run ended. `AskUserQuestion` becomes `ask_human`. |
| **Auto mode blocks** | The `PermissionDenied` hook files the same card with the classifier's reason and answers at once; the run goes on (the prompt tells the agent not to reach the same thing another way). At the run's end (`success` or `waiting_human`) `approvals::settle_blocks` looks at the run's undecided block cards: a task still `in_progress` is blocked, a `done` or `cancelled` one loses them (and its inbox item), any other status keeps them. `approve` never blocks a `done` or `cancelled` task. Should the CLI fall back to prompting after repeated blocks (inferred, not observed), that reaches `approve`, which ends the run. Denials without a verdict, chats, and mention, review and triage runs get no card (`RunCaller::not_assignee`; `approve` there tells the agent to ask in a comment). Any other block files a card, an unreadable call one that a yes runs nothing for. |
| **Handing out a decision** | The target (`approvals::target_key`) is `command`, `run_in_background` and `timeout` for Bash, the path for `Edit`/`Write`/`NotebookEdit`, else the whole input. The `PreToolUse` hook and `approve` answer an allowance with the stored input, never the incoming one. A decision holds 24 h. A Bash yes and a file tool's decision, yes or no, are used once; an unused file yes ends with the woken run (`approvals::lapse`, on `success` or `stopped`). CLI `deny` rules win over the hook, `ask` rules still reach `approve`: a yes the hook spent is kept under `call:<run>:<tool_use_id>` for that call's prompt. A `pre_tool_use` call that fails would let the call run, so `mcp-stdio` answers it with `deny` (`mcp_stdio::hook_denial`); not covered are a hook the CLI never reaches (server not connected, timeout) and a failing `permission_denied`. |
| **Commands as root** | Only on a remote runner, through `request_sudo` (§8.10). A company admin says yes to one run of one command. Only a `sudo_commands` row makes an approval a sudo request, never its tool name. |
| **Approval gates** | `request_approval` submits to an external gate (§8.4); the gate's bearer token is worker-only (`secrets::worker_only` checks `gates.token_secret`); the credential is stored encrypted and readable only through `get_approval` by that agent on that task until it expires. |
| **Agent self-edit** | `propose_agent_change` applies directly only with `may_edit_agents`, for itself or a direct report, and never when `agents::grants_beyond` finds rights, budget or limits beyond the editor's, or a `permission_mode` (`manual` < `auto` < `bypass`) looser than the target's or the editor's; otherwise a `proposals` row for a person. A new agent (a name no agent has) is always a `proposals` row with no `target_agent_id`, refused when it would get more than its proposer; applying it creates the agent in the proposer's department. A proposal applies only while its target's newest revision is still `base_rev` (else 409; it can still be rejected; none filed before 038 has one), and only if the decision's `grants` names every secret applying would grant (`grants` on `GET /proposals`). |
| **Delivery to people** | With `review_before_delivery` (default on), a task an agent creates for a person is `held` until the person leading the task's department (else an admin) releases it (`src/worker/api.rs:1183`). |
| **Plans** | With `plan_approval` (default on), `create_subtask` refuses and managers must use `propose_plan`, decided by a person. The same holds for any agent whose sub-task names another `department`: handing work over needs a plan step. |
| **Department inbox** | The MCP tools `list_inbox` and `triage` work only for the agent in `departments.lead_agent_id`, and `triage` only on tasks of that department with `triage = 1`, assigning to agents, members and projects of that department. |

Soft rules (CLI permission rules from AGENT.md flags, `src/worker/agents.rs:541`): `may_push`,
`may_push_protected`, `may_delete_data`, `may_restart_servers`, `may_send_mail` become
`deny`/`ask` entries in the run's `settings.json`; `bypass` drops the `ask` entries and keeps
`deny`. They depend on the CLI honouring them. The same file allows `mcp__hyperhq__*`, so auto
mode's classifier never decides on HyperHQ's own tools, and denies the two hook tools.

### 7.4 Secrets vault (`src/worker/secrets.rs`)

- Per company key `companies/<slug>/secret.key` (32 random bytes, 0600, created on first start).
- XChaCha20-Poly1305 with a random 24-byte nonce; the secret's **name is the associated data**, so
  ciphertexts cannot be swapped between names.
- Every `put`, `read` and `delete` writes an audit row (`secret.write`/`secret.read`/`secret.delete`), except HyperHQ's own reads as `system` (the Nextcloud mirror and gate polls).
- API: `GET /secrets` lists names only; `PUT/DELETE /secrets/{name}` need `ManageCompany`.
- Grants (`src/worker/grants.rs`): `GET /grants` (everyone, names only),
  `PUT/DELETE /grants/{scope}/{scope_id}/{kind}/{name}` (`ManageCompany`, audit `grant.add` /
  `grant.remove`). Secrets take scope `company` (`scope_id` `company`), `department` or `agent`;
  connectors `department` or `project`. Only existing, not worker-only secrets and existing
  connectors can be granted; deleting a secret, connector or department deletes its grants,
  merging a department moves them. Removing an `agent` secret grant also takes the name off that
  agent's list (new revision, same transaction).
- An admin's save of an agent (`ManageCompany`: API saves, restore, applying a proposal) turns
  names added to `secrets:` into `agent` grants and removes the grants of removed names
  (`grants::sync_agent_list`). Agents, templates and the admin CLI grant nothing.
- Delivery (`grants::for_run`): `agent` grants of this agent; for company (not personal) agents
  also `company` grants, and `department` grants in task runs where the agent's and the task's
  department are both the grant's. The agent's list plays no part.
- Notice `secret_not_granted` (one open item per distinct message, tied to no task): a listed
  secret that no grant gives this agent in any kind of run (`grants::reaching`), a listed secret
  that does not exist, or a granted `GITHUB_TOKEN` withheld because the merge-less twin is missing.
- Per run (`materialize`): the granted names; worker-only (including Claude credentials) and
  invalid names are skipped; the rest go into `<private>/secrets/<NAME>` (0600, dir 0700) and the prompt
  tells the agent where. The one Claude credential goes into the environment (§6.2). The private dir is removed when the run ends and on worker start.
- `WORKER_ONLY_SECRETS` (line 142): `MAIL_SMTP_URL`, `MAIL_FROM`, `NEXTCLOUD_MIRROR_PASSWORD`,
  `ANTHROPIC_API_KEY_FALLBACK` (moved at start), plus the Claude credentials
  (`credentials::is_credential`: `claude:*` and the old fixed names; the worker hands a run exactly
  one, never by listing) and every gate's token secret.
- Instance-level channel secrets (Telegram bot token, SMTP password, LDAP bind password) are files
  named in the config, readable by `hyperhq` only; the config itself is group-readable by workers.
  The bot token and SMTP password can instead be set on the System page (`src/notify_settings.rs`):
  sealed in `instance.db` (`notify_settings`) with `data_dir/instance.key` (`Vault::seal`, the
  part's name as associated data). The config file wins for every part it sets.

### 7.5 CSRF rule (`src/front.rs:169`)

A cookie-authenticated `POST`/`PUT`/`PATCH`/`DELETE` must have `content-type: application/json`
and, if the browser sends `Origin`, its host must equal the `Host` header. Together with
`SameSite=Lax` this blocks cross-site forms. Applied in `proxy`, `login`, `change_password`,
`create_user`, `update_user` and the channel routes in `src/notify.rs`. Bearer (service-key)
requests skip it; `POST /auth/logout` does not check it.

### 7.6 Rights checks (`src/worker/authz.rs`, `src/worker/api.rs:171`)

`check(c, &actor, Permission, project)` loads the person's `project_rights` row when a project is
given and calls `Actor::can`:

| Actor | Rule |
|---|---|
| Human, no membership | nothing |
| Human `admin` (or the Owner) | everything |
| Human leading the project's department | `manage` on that project, whatever `project_rights` says (`authz::project_right`). Leads (and admins) also edit the department's routines, name, description and people (`check_leads`, `src/worker/api.rs`). |
| Human with a project right (inside that project) | `manage` → WriteTasks, ManageProject; `write` → WriteTasks; `read` → nothing. Replaces the company role up or down. |
| Human `member` | WriteTasks |
| Service key | WriteTasks, further limited per route by `KEY_ROUTES` + scopes (`tasks:read`, `tasks:write`, `comments:write`, `agents:read`, `runs:read`) |
| Agent (MCP) | WriteTasks, further limited by `may_write` |
| System | everything |

`Permission` values: `WriteTasks`, `ManageProject`, `ManageAgents`, `ManageCompany`. Reading is
not a permission: it is decided by `visible` alone.

**Who sees what** (org model spec §6): `authz::visible(actor, object) -> bool` is the one place
that decides it. `Object` names what is read and carries where it lives: `Company`,
`Department(id)`, `Project(id)`, `Agent(id)`, `Task { department, project }` (also its comments,
runs, results, approvals, plans and mail drafts), `Document { project }`, `Inbox { to }`,
`Chat { by }` (also the chat's run), `Note { by, shared }`. The v1 rules:

| Actor | Sees |
|---|---|
| Human without a company role | nothing |
| Human `member` or `admin` | everything, except inbox items addressed to someone else; a chat only if they started it or are an admin; a note only if they wrote it or it is shared with them (admins too) |
| Agent, service key, system (the Nextcloud mirror) | everything except personal inbox items, chats and notes (keys are further limited by `KEY_ROUTES`) |

Every GET handler of the people API calls `api::see` (or `seen_task`, `seen_document`, `seen_run`,
`seen_chat`), and lists are filtered row by row; a "no" is a 404, also for a person who is not in
the company (only `GET /me` answers 403, which the UI shows as "not a member"). The agents' MCP
read tools use the same helpers, and the Nextcloud mirror asks `visible` for the tasks and
documents it exports. The full-text search (`GET /search`, `search::query`) asks `visible` for every hit, as a `Task` (tasks, comments, result files) or `Document`, before the per-kind limit, so a hidden hit is neither shown nor counted. Admin pages (audit log, secrets, service keys, gates, Nextcloud settings) are
a right, `ManageCompany`, and answer 403. Two tests pin this: `authz::tests::visible_table` (every
actor kind against every object kind) and `api::tests::every_read_route_asks_visible` (every GET
route of `api::router`; a route missing from its table fails it). Not routed yet: the briefing (it
holds only the run's own task) and notifications (pushed to recipients picked by role in
`notify::queue`). "Restricted" departments and projects are later one rule in `visible` plus the
actor's departments.

**Notes** (org model spec §9) are the first object agents must not see. `visible` stays pure: the
query that loads a note (`notes::load`) also computes whether it is shared with the reader (named
as a person, member or lead of a shared department, or, for a shared project, in its department or
holding a right on it), and `api::seen_note` hands that to `visible` as `Note { by, shared }`. A
hidden note and a missing one give the same 404. Changes go through `own_note` (author only, 403
for a reader). No `/notes` route is in `KEY_ROUTES`, the MCP socket has no notes tool and `mcp.rs`
never names the tables; audit entries (`note.create`, `note.update`, `note.delete`) carry no text
and no share targets, because admins read the log. "Turn into a task" (`POST /notes/{id}/task`)
copies the text into a task's description, which is then as visible as any task.
`api::tests::a_note_is_private` and `a_shared_note_is_read_only` call the routes as another member,
an admin, a stranger, a service key and a live run (people API and every MCP read tool).
Rights come from roles, never from who created something. Personal agents (`owner_user_id`) can be
given work only by their owner, an agent manager or the agent itself (`may_use_agent`,
`src/worker/api.rs:2506`). The front's own calls (`system_request`, `src/front.rs:706`) use the
identity `system:<who>` with instance-admin rights.

### 7.7 Audit log

- Company: `audit` table, append-only by trigger, written with `audit::record`
  (`src/worker/audit.rs:22`) **inside the same transaction** as the change; actor kinds `human`,
  `agent`, `service_key`, `system`. Read with `GET /audit`.
- Instance: `instance_audit` for user creation, password changes, CLI activation/rollback
  (`src/front.rs`, `src/cli.rs`), `telegram.link` and `telegram.unlink`. A comment posted from
  Telegram is the worker's normal `comment.create` with `"via": "telegram"` in its detail; the
  worker accepts the `x-hyperhq-via` header only together with a valid front secret.

---

## 8. Integrations

### 8.1 Notifications

```
worker tx: inbox item ──▶ notifications row (dedup: same person+kind+task within 1 h is not re-sent)
worker drain_loop (5 s) ──▶ POST front.sock /internal/companies/<slug>/notify {items}
front: speaks_for? → GET /members from that worker → drop non-members
       for each item: every enabled channel of that person → {"retry": [ids that reached none]}
worker: mark sent / back off 10 s·2^n up to 1 h; give up after 20 attempts (inbox item stays)
```

- Recipients: personal items go to that person; shared items go to every company admin and, for
  an item asking for a decision on a task (question, approval, plan, mail, agent change), to the
  person who created that task (`notify::queue`, `src/worker/notify.rs`). Approvals (`approval`,
  `plan`, `mail`) go to the person leading the task's department **instead of** the admins; the
  admins are asked at once only when no person leads it. `notify::escalate` (every tick) notifies
  the admins once about such an item, or a `delivery_review`, that is still open after 24 hours.
  Who may decide is unchanged.
- Sub-tasks: with the setting `subtask_notices: lead` (default `all`; a project may override it),
  `notify::tell_coordinator` handles two notices about a sub-task: `run_failing` (retries go on)
  and the `review` of a run that ended without a status. The inbox item stays, but nobody is sent
  it. A system comment on the parent names the sub-task, and the parent's assignee agent is woken
  (`agent_comment`). People get the notice as before when that agent would not run now: none or a
  paused one, the sub-task's own agent, or a parent that is finished, blocked or waiting for
  dependencies. `children_done` alone is not enough, because a sub-task that is stuck never causes
  it. Every other kind never goes this way: decisions, the review gate's reviews, and whatever
  blocks a task.
- An agent cannot set a task to `done` while any of its sub-tasks is open (`mcp` `set_status`):
  a done parent is never woken by `children_done`, so the sub-tasks' results would go unread. It
  ends the run without a status instead; the run briefings say so. People can still close it.
- Roll-up (`lead` only): a successful run that owes it (`scheduler::roll_up_due`) sends its report
  as a personal `roll_up` item to the person who created the parent task, unless that task is
  itself a sub-task or no person created it. A run owes it when all sub-tasks were finished before
  it started and no successful run of that agent has started since. This does not depend on the
  trigger `children_done`, which retries, answered questions and coalesced wakes lose. If the run
  set no status, the `review` notice carries the report instead. Such a run's briefing asks for
  the roll-up (`briefing::ROLL_UP_NOTE`).
- Channels (`src/notify.rs:55`), one per (person, kind) in `user_channels`: `webhook` (https,
  public host name, HMAC with the person's secret), `telegram` (instance bot token file),
  `email` (instance SMTP), `push` (Web Push with the instance VAPID key `vapid.key`; a 404/410
  subscription is switched off). Webhook and push targets resolve through `PublicOnly`
  (`src/notify.rs:165`), which refuses private, loopback, link-local and Tailscale CGNAT addresses.
- Telegram is two-way (`src/telegram.rs`, design in `docs/telegram-chat.md`). `Channel::Telegram`
  carries `chat_id` and `verified`; the UI links with a one-time code (10 min, in memory) in a
  `t.me/<bot>?start=<code>` deep link, and `PUT` only toggles `enabled`. `deliver` records each
  sent message (`Notifier::send` returns its `message_id`) in `telegram_sent`. A reply travels:

  ```
  front poll_loop: getUpdates ──▶ handle: private chats only, verified channel → active person
       reply_to_message ──▶ telegram_sent → (company, task) of that person
       no reply, or a reply to an agent's answer, with a chat open ──▶ POST /chats/<id>/messages
       no reply ──▶ GET /inbox + /tasks/<id> as that person: open questions in telegram_sent
                    one ──▶ its task · several ──▶ bot asks with buttons, a press picks the task
       ──▶ POST /tasks/<id>/comments as that person, x-hyperhq-via: telegram ──▶ bot answers in the chat
  ```

  The worker answers `answered` when the comment resolved an open `ask_human`. Replies decide
  nothing; items with a `ref_id` get Allow/Deny-style inline buttons on a verified chat, and a
  press (`callback_query`, answered at once) goes to the item's decide route (`BUTTONS`) as the
  person after the same checks. A question with options gets one button per option instead
  (`o:<index>`, unless its text is too long to be shown in full); a press comments
  "Answer: <label>" if that wording of the question is still open. `notify::pending` joins the
  options from the inbox, so a question answered or reworded before sending has no buttons.
  A directory
  person is looked up in LDAP again before either acts (role pushed when it changed). Old rows
  without `verified` still get notifications. One bot token, one poller: a
  webhook or second poller makes Telegram answer 409 (logged once).
  `/chat` and `/stop` start and end one HyperHQ chat per person (`telegram_chats`). Answers come
  back through `relay_loop`, which reads `GET /chats/<id>` as the person until the process ends.
- People manage channels at `/api/me/channels…` and test them with `…/test`; `public_url` builds
  links to tasks.
- The transports (`public_url`, bot token, SMTP) come from `[notify]` or, part by part where the
  file is silent, from `/api/system/notify/{part}` (Owner only; `notify_settings.rs`). The
  notifier keeps them behind a swappable `Arc`, so a change applies without a restart; a stored
  row that no longer decrypts or builds is logged and left out, never stops the front.

### 8.2 LDAP (`src/ldap.rs`)

Config `[ldap]`: URL (`ldaps://` or `ldap://` + `starttls`), service `bind_dn` with
`bind_password_file`, `base_dn`, `uid_attribute` (default `uid`), `id_attribute` (default `entryUUID`), mail/name attributes, optional `admin_group`, and
`[[ldap.groups]]` group → role. Sign-in: service bind, search `(<uid_attribute>=<login>)`,
exactly one entry, bind as that DN with the password. `roles()` takes the highest mapped role
(`None` removes membership) and the admin flag. Without any `[[ldap.groups]]` LDAP decides only login and Owner (`admin_group`): membership is left alone and people are added by hand; otherwise the front pushes the role to the worker via
`PUT /members/{id}/sync` in the background, newest sign-in wins (`src/front.rs:403`).
Accounts are linked by the entry's `id_attribute` in `users.directory_id`, so a renamed uid keeps the
account. Username, e-mail and full name are refreshed at each sign-in; an unusable or taken uid gets
a fallback username (`-2`, …). An hourly job in the front (`src/directory.rs`, only with `[ldap]`)
pages through the directory (500 per page) and marks directory accounts whose id is gone as missing
and ends their sessions; they return when the entry reappears (job or sign-in). Admin-disabled
accounts stay disabled. On an LDAP error, or when none of the linked accounts is found, nothing
changes and a warning is logged.

### 8.3 Nextcloud mirror (`src/worker/nextcloud.rs`)

Configured per company (`PUT /nextcloud` with URL and user; password in the worker-only secret
`NEXTCLOUD_MIRROR_PASSWORD`). Every 60 s: each mapped project ↔ a Deck board (tasks ↔ cards,
compared by content fingerprints; when both changed HyperHQ wins and Deck's version is kept as a
comment plus an inbox item), and each mapped folder ↔ documents over WebDAV (etags +
document revisions). Agents never wait on it.

### 8.4 Approval gates (`src/worker/gates.rs`, `docs/approval-gate-interface.md`)

A company admin registers a gate (name, URL, token secret). `request_approval` submits
`POST {base}/v1/requests`, blocks the task and ends the run; the poll loop reads
`GET {base}/v1/requests/{gate_id}` every 10 s; a final state stores any credential in the vault
(`credential_secret(id)`), files the result and wakes the agent with trigger `approval`. If the
gate says `decidable_elsewhere`, people can decide from the inbox
(`POST /gate-requests/{id}/decide` → `POST …/decision`). Requests expire after 7 days pending.

### 8.5 Routines and webhooks (`src/worker/routines.rs`)

A routine has a task template, optional five-field cron (server local time, `croner`), an overlap
policy (`skip`: comment on the open task instead; `queue`: the new task depends on the open one;
`parallel`), `enabled`, an optional webhook token (only its hash is stored) and `pass_body`, which
puts a webhook's body into the task description (or the skip comment) as a fenced data section. The tick fires due
routines once per slot (no catch-up after downtime). Firing creates the task, audits
`routine.fire` and wakes the assignee unless the task waits for a dependency. A routine belongs to
a department (`department_id`); its lead and the admins manage it, and its tasks land in that
department unless the routine names a project (then the project's). Manual firing:
`POST /routines/{id}/fire`; webhook: §5.2.

### 8.6 Templates (`src/worker/templates.rs`)

Template sources are git repositories pinned to a full commit hash; the worker keeps a bare copy in
`templates/<id>.git` (one fetch at a time). Every `AGENT.md` at that commit is a template. Moving a
source to a new commit shows the diff first (`/templates/sources/{id}/preview`). Agents created from
a template record `<source>@<commit>:<path>`. Admins approve templates for personal agents
(`personal_agents` setting, per-person limit and default monthly budget).

### 8.7 Connectors (`src/worker/connectors.rs`)

The company library of MCP servers: `stdio` (a program on the server, args, env) or `http` (URL,
headers). Values `secret:NAME` are resolved per run (worker-only names refused, merge lock
applied). A run gets the agent's `connectors:` plus its project's defaults (not for personal
agents). Stdio programs are mounted read-only into the sandbox.

### 8.8 Skills (`src/worker/skills.rs`)

Claude Code skills (a `SKILL.md` and text files) stored in `skills`/`skill_files`. Agents list them
under `skills:`; each run gets a fresh copy under `<private>/skills/.claude/skills/<name>/` and the
CLI flag `--add-dir`. `admin skills-import` reads folders and uploads them through the worker
(`src/ops.rs:310`).

### 8.9 Remote hosts (`src/worker/hosts.rs`, design `docs/superpowers/specs/2026-11-19-remote-hosts-design.md`)

Machines agents work on over SSH, first a Mac with Xcode; the agent itself still runs on the
server. Table `hosts` (`030_hosts.sql`, name + JSON config: `target`, `port`, `public_key`,
`host_keys`, `labels`, `max_runs`, `paused`); the private key is the vault secret
`HOST_KEY_<NAME>`, made by `POST /hosts/{name}/key` with the host's `ssh-keygen` and never
returned. A host without `target`/`host_keys` is pending (waits for `ops/mac-host-setup.sh`'s
line) and is neither probed nor picked. "Add Mac" calls the key route with `?create=true` (409
on a taken name); a new key for an existing host clears its host keys, so it is pending until the
script ran again.

- **Health**: `probe_loop` runs `ssh -F <cfg> <name> true` for every set-up host each 30 s
  (15 s timeout), reading keys as `Who::SYSTEM` (not audited) into a `probe-*` dir under the
  run-private root. Health lives only in memory (`Board`). A host whose key cannot be read
  counts as failed; the others are still probed. An "ok" older than 90 s does not count
  (stuck probes must not keep runs starting). Members see the status but not the probe's error
  (ssh's last line names the address).
- **Gate**: `tick` and `chat_send` (under the chats lock, before the run row exists) call
  `Board::claim` for agents with `hosts:`; a chat with no usable host is refused. The pick is
  released when the run leaves `running` (task runs, in `start`) or its private dir is removed
  (`drop_private`, chats).
- **Binding** (`031_task_hosts.sql`): `tick` writes a task run's picks into `task_hosts` with
  `mark_running`; a bound label takes only that host while it exists and carries the label (the
  row goes with the host), so a retry finds the files the previous run left. Chats are not bound.
- **Run setup**: `process_setup` writes `<private>/ssh/{config,known_hosts,key-<host>}` (one
  `Host <label>` block each, `StrictHostKeyChecking yes`, `BatchMode yes`, `HostKeyAlias`),
  sets `HYPERHQ_SSH_CONFIG`, `GIT_SSH_COMMAND`, `RSYNC_RSH` and names the aliases in the prompt.
  Paths are quoted (double quotes in the config, single quotes in the two commands).
  `-F` is needed: OpenSSH reads `~/.ssh` from the passwd home, not `$HOME`.
- **Loss**: the second failed probe in a row, at least 20 s after the first (a save's extra
  round does not count), stops every run on the host with
  `StopReason::HostLost` → `Outcome::Interrupted`, requeued without an attempt counted (trigger
  `resume_after_host_lost`); it waits in the queue until the host is back. Pausing a host never
  stops running runs.
- **Rights**: `hosts:` in AGENT.md is checked by `grants_beyond` like `secrets:`; department
  grants do not cover hosts.

---

### 8.10 Commands as root on a runner (`src/worker/sudo.rs`, `src/runner/root.rs`, design `docs/superpowers/specs/2026-11-20-mac-remote-runner-design.md`)

An agent on a remote runner (a macOS VM) calls `request_sudo(command, reason)`. Root's commands
never go through the runner, whose user and token runs may reach.

- **Who may ask**: only a run working on a task for its assignee. Mention, review and triage runs
  do not get the tool, also with "agents may sudo": a later decision could not wake them.
- **What a yes covers**: one run of one command text, for this agent, task and runner, within 24
  hours. It does not cover the files the command uses: a run can change a script in its folder
  after the yes, and the inbox says so. Only a person with `ManageCompany` can decide. The command
  is one line of printable ASCII. A line whose first word is `brew` runs as the runner's user, any
  other as root.
- **The call** waits up to 4 minutes. Without an answer the run ends (`WaitingHuman`), a later
  decision wakes the agent, and the same call goes on with the request. A command starts only
  while its run is running and that run has called `request_sudo`.
- **At most once**: handing a command out and marking it `running` is one statement. A command the
  helper does not list in a poll is `done` with "may have run" and never goes out again. Each
  poll names the helper process and its number, so one that arrives late, or still waits after a
  newer one, neither gives up nor takes a command. Right
  before it starts a command, the helper asks the server once more whether it still may.
- **The result** counts as delivered only when `mcp-stdio` has written it to the CLI and confirmed
  it (`POST /mcp/ack`, with the id from the result's `_meta`). Until then (for a day) the same call
  returns the stored result and runs nothing, also with "agents may sudo". Two calls at once get the same one.
  If the CLI ends, or drops the call, after that but before it uses the result, the same call is a
  new request.
- **A no** of a person answers the same call for a day, without a new request or notification,
  until a person comments on the task. Another command text is a new request.
- **The root helper** (`hyperhq runner --root`, a LaunchDaemon) has its own token (`ghq_rr_…`, from
  the pairing, valid only on `runner/root/*`) in the root-only folder `/usr/local/hyperhq/root`. It
  listens on nothing, takes only `https://` (unless `allow_http` is set, for tests) and never writes
  to `/etc`. It opens the working directory folder by folder without following links, below
  `<home>/hyperhq/tasks/`, and starts `/bin/sh -c` there with a fixed environment, its own process
  group and a limit of 10 minutes. It keeps the last 32 KiB of output.
- **Ending**: when the run is stopped or over, the runner is paired again or the helper stops, the
  command's group gets SIGTERM, and SIGKILL up to 10 s later. A process that left the group goes
  on. The cleanup after a run ends nothing and does not count as done while a command runs.
  The runner looks again after the server has taken the exit report, before it starts new work; a
  second look waits for a cleanup that is going on. The server also gives the runner no new run
  while the helper (polled in the last 60 s) still runs the command of a run that is over. A job
  already fetched can still start its CLI beside the command for a short time.
- **"Agents may sudo"** (`sudo` in `PATCH /runners/{name}`, off by default, admins only): a request
  is allowed without asking a person (audit entry `sudo.request` with `"auto": true`), and the runner
  takes one run at a time. If others still run there, a person is asked. It adds no sudoers rule.
- **Audit**: `sudo.request` and `sudo.done` (exit code, signal and note, never the output).

### 8.11 Server access through HyperGate (`src/worker/hypergate.rs`, design in the `hypergate` repository: `docs/superpowers/specs/2026-12-05-server-access-design.md`)

HyperGate is a separate service on its own VM. It holds the SSH keys of the target servers, sends
each request to the owner in its own Telegram bot, and runs what was allowed. HyperHQ only asks,
over version 2 of `docs/approval-gate-interface.md`. The gate must be registered under the
name `hypergate` (§8.4). HyperHQ cannot approve its requests, and the inbox offers no buttons for them.

- **Who may ask**: an agent with `servers: [web01]` in AGENT.md (each a label like `hosts:`,
  checked by `grants_beyond`: an editor can give only servers it has or the agent already has),
  in a run on its own task. Chat, mention, review and triage runs get none of the tools, because a
  later decision could not wake them. Runs on a remote runner get no `server_session`: its ssh files
  are on the server (as for `hosts:`). A target outside `servers` is refused before anything is sent.
  The gate cannot tell which agent asked, so its own rules are per target.
- **Tools**: `server_read(target, name, args?)` (fixed reads, free) and `server_run(target,
  command | script | routine, reason)`. Exactly one of `command`, `script` or `routine` is given,
  and `reason` is required except with `routine`. A routine is free, so no free text goes with it.
  `server_session(target, minutes?, reason)` asks for a temporary user with full sudo (in effect
  root) for 1–120 minutes (default 30), for debugging when the steps are not known in advance.
  The tool list names the agent's servers as the `target` enum.
- **The call** finds this agent's request on the task with the same target and fields (`key`) that
  is still pending or whose answer it does not have yet. Otherwise it inserts a `gate_requests` row
  (`action` `<kind> on <target>`, `detail` the command, `script, <n> bytes` or the read, cut to
  4000 bytes, `body` the submit body). It holds the row from the poll loop (`held_until_ms` = now +
  4 minutes + 30 s), and in a task of its own, so a dropped connection neither loses nor half-parks
  it, submits and then polls the gate every second. After the deadline it asks nothing more.
  - **Sending**: any answer other than 2xx is a refusal (a stopped HyperGate answers 503): the row
    is deleted and the agent gets the gate's `error`, so nothing runs later by itself after the
    owner resumes. Only a timeout or no connection leaves it unknown whether the gate has it: the
    same body (same `request_id`) is sent again, by the call and later by the poll loop, and the
    gate takes it once. Housekeeping never deletes a row that has a `body`; it expires after 7 days.
  - **A final state in time** is recorded like the poll loop does (comment, inbox settled,
    `gate.final`) without a wake, and is the tool result (`state`, `reason`, `exit_code`,
    `output`, `truncated`). Like `request_sudo` the answer stays until `mcp-stdio` confirms that the
    CLI has it (`POST /mcp/ack`). Until then, and for at most 15 minutes after the decision, the
    same call returns it again and sends nothing. After that, `key` (and on the ack `result`) is
    cleared and the same call is a new request.
  - **Parking**: if nobody decides within the wait, the run ends during it, or the hold runs out
    because the worker stopped (housekeeping), the hold is cleared, the task is blocked and a `gate`
    inbox item without a ref is filed. A parked call returns the `request_id`, and the run ends
    (`WaitingHuman`). The final state then wakes the agent (trigger `approval`). `get_approval`
    returns `result`, which is cleared once `mcp-stdio` acknowledges that answer.
  - Both transitions only act on a row that is still `pending`, so the call and the poll loop
    never apply one final state twice.
- **Sessions**: a call that makes a new request also makes an ed25519 key pair (`ssh-keygen`).
  Only the public half (`ssh-ed25519 <key>`, without comment) goes into the body; the private half
  is the vault secret `gate-key:<row id>`. The `key` of the call is computed without the public
  key, so the same call again finds the same request (the new pair is dropped). `gate:` and
  `gate-key:` secrets are worker-only, cannot be set or deleted through the Secrets API, and
  cannot be a gate's `token_secret`. The key goes with the credential (housekeeping at
  `expires_ms`, the session's end), and at once when the request ends without one (denied,
  expired, refused). The stored `expires_ms` of a session credential is at most 130 minutes after
  the approval is seen (`hypergate::SESSION_MAX_MS`), whatever the gate says. On approval the
  call, or `get_approval` after parking, checks the credential's fields strictly (see the
  interface). It writes `config`, `known_hosts` (the pinned host key) and `key-<target>` (0600)
  into `<run private dir>/hg-<row id>/` and answers `session: {ssh, expires_ms, note}`. The ssh
  alias is the requested target (from `body`), never the gate's `name`, and never starts with
  `-`. Strange values write nothing and answer `session: {error}`.
- **Who gets the files**: only the runs `server_session` accepts (on the server, on their own
  task) and only while the target is still in the agent's `servers`. A mention, review or triage
  run, a runner's run, or a run after the server was taken away gets `session: {error}` from
  `get_approval`. The run's private dir is made when the run starts and dropped when it ends; it is
  never made again here, so an ended run does not get a key. The run can write its private dir,
  so the files are made in a sibling no run sees. Whatever the run put at `hg-<row id>` is removed
  first (a link, not its target), and the rename fails rather than write through anything planted
  since. The target ends the session at its deadline by itself; HyperHQ does not revoke.
- **Known limit**: closing or cancelling the task does not remove a session's key or credential;
  they stay in the vault until the stored `expires_ms` (at most 130 minutes). They are worker-only
  and handed out only as above.
- **`request_approval`** never offers or reaches the gate `hypergate`, so `servers:` cannot be
  bypassed, and with one other gate that gate still needs no name.
- **Storage**: `041_gate_hold.sql` adds `held_until_ms`, `result` (JSON), `body` and `key` to
  `gate_requests`. The output is kept out of the `/gate-requests` list and out of the audit log.

## 9. Operations internals

How HyperHQ is distributed and run per OS (native on Linux, WSL2 on Windows, an OCI image later
for macOS) and why only Linux runs sandboxed: `docs/release-plan.md`.

### 9.1 `ops/install.sh`

Idempotent, run as root; never starts services or touches nftables. Creates group `hyperhq-sock`,
user `hyperhq` (home `/var/lib/hyperhq`, locked), installs the binary to `/usr/local/bin/hyperhq`
(`--binary`), swaps the whole web UI directory `/usr/local/share/hyperhq/web` (`--web`), creates
`/var/lib/hyperhq` 0751, `companies/` 0755 root, `/etc/hyperhq` 0750 root:hyperhq-sock, writes the
example config if missing (0640), installs the two units, the tmpfiles rule and `ops/update.sh` as
`/usr/local/sbin/hyperhq-update` (download a release package, or with `--pr <n>` the CI build of a
pull request, verify it, `admin update`, then the web UI; ops/README.md, Updates and Pull request
builds). With `--company`:
user `hq-<slug>`, added to `hyperhq-sock`, `hyperhq` added to group `hq-<slug>`, directory 0700.
The front joins a new worker group only on restart.

### 9.2 systemd units (`ops/systemd/`)

| Unit | Key settings |
|---|---|
| `hyperhq-front.service` | `User=hyperhq`, `SupplementaryGroups=hyperhq-sock`, `UMask=0007`, full hardening (`ProtectSystem=strict`, `ProtectHome`, `RestrictNamespaces`, …), `ReadWritePaths=/var/lib/hyperhq /run/hyperhq`, `InaccessiblePaths=-/var/lib/hyperhq/companies`. |
| `hyperhq-worker@.service` | `User=hq-%i`, `SupplementaryGroups=hyperhq-sock`, `UMask=0077`, optional `EnvironmentFile=-/etc/hyperhq/worker-%i.env`, `KillMode=mixed`, `TimeoutStopSec=180`, `ReadWritePaths=/var/lib/hyperhq/companies/%i /run/hyperhq`, `InaccessiblePaths` for `instance.db` and `front.secret`. `RestrictNamespaces`, `PrivateUsers`, `RestrictSUIDSGID`, `ProtectKernelTunables`, `ProtectControlGroups` are left out on purpose: they break bubblewrap. |
| `hyperhq.tmpfiles.conf` | `d /run/hyperhq 1770 root hyperhq-sock`. |

### 9.3 `admin` subcommands (`src/main.rs:43`)

| Command | What it does | Runs as |
|---|---|---|
| `company-add <slug>` | Insert into `companies`; refused when the instance already runs a company. | `hyperhq` |
| `user-add <username> --email … --name … [--instance-admin]` | Password from stdin's first line (≥ 12 chars); prints the new id. | `hyperhq` |
| `user-rename <old> <new>` | Change a username (directory accounts refused). | `hyperhq` |
| `password-set <username>` | New local password from stdin's first line (≥ 12 chars); ends all sessions, removes the Telegram link, clears the login throttle (directory accounts refused). | `hyperhq` |
| `member-add <company> <user-id> --name … --role member\|admin` | Upsert into the company's `members` (`src/setup.rs`); used by `hyperhq setup`, which runs it as `hq-<slug>` (that user cannot read `instance.db`, so the slug is passed). | `hq-<slug>` |
| `secret-set <company> <name>` | Value from stdin's first line, encrypted with the company's `secret.key`. | `hq-<slug>` |
| `credential-add <company> --kind subscription\|api_key` | Value from stdin's first line, appended to the company's Claude credentials (`credentials::add`); used by `hyperhq setup`. | `hq-<slug>` |
| `agent-add <company>` | AGENT.md from stdin, saved with `agents::save`. | `hq-<slug>` |
| `chat-timings <company> [--days 14] [--each]` | How long people waited for chat answers (`src/worker/chat_timings.rs`): wait, time to the CLI's turn, setup, `ttft_ms` and the rest of the turn, as medians and p90 for all answers, cold and warm starts and per agent with effort and model; `--each` adds one line per answer. Reads the company DB read-only from `chat_messages`, `run_events` and `runs.spawned_ms`/`runs.effort` (migration 045). | `hq-<slug>` |
| `cli-probe` | Probe the active CLI with the token in the environment. | `hyperhq` |
| `cli-latest` | Print the newest published version (`cli_latest`); the wizard's suggestion. | `hyperhq` |
| `cli-install <version>` | Run `cli_installer` (default `npm install -g --prefix {dir} @anthropic-ai/claude-code@{version}`) into `cli/<v>.installing`, rename, probe with `cli_probe_model` (one `-p` run must return a successful `result`), then mark `active` (old one `previous`). Never reinstalls an active/previous version. Workers pick it up within a minute. | `hyperhq` (with a token for the probe) |
| `cli-rollback` | Swap `active` with the newest `previous`. | `hyperhq` |
| `cli-token-set` | Store the probe credential (stdin's first line) in `cli-probe.token`; probes use it when the environment has none. | `hyperhq` |
| `cli-pin [version]` | Pin the company to a probed version, or follow the active one again (`src/cli.rs:47`). | `hyperhq` |
| `skills-import <dir>` | Upload skill folders through the worker with the front key. | `hyperhq` |
| `snapshot [--label]` | Copy every DB (no migration) into `admin-snapshots/<label>/`. | root |
| `update <binary> [--target]` | See below. | root |
| `rollback [--restore <dir>] [--target]` | See below. | root |

**Update** (`src/ops.rs:134`): check the new binary runs `--version` and is not the installed one;
snapshot everything into `admin-snapshots/before-update-<UTC>/`; copy the installed binary to
`hyperhq.previous`; atomically install the new one; `systemctl restart` the front and every worker;
poll `http://<front.listen>/health` for up to 60 s. Unhealthy or failed restart → put the previous
binary back and restart again. On success keep the last 5 `before-update-*` snapshots.

**Rollback** (`src/ops.rs:207`): needs `hyperhq.previous`; with `--restore`, stop all units and
copy that directory's databases back (all written and synced first, then renamed, owners kept);
save the current binary as `.failed`, install the previous one, restart, require health.

### 9.4 Snapshots and retention (`src/db/mod.rs:74-178`)

| Copy | Where | When | Kept |
|---|---|---|---|
| Company DB | `companies/<slug>/snapshots/company-<UTC>.db` | every 6 h (at start only if the newest is older) | 7 days: all of the last day, then the newest per day |
| Instance DB | `snapshots/instance-<UTC>.db` | every 6 h, front | same |
| Before update | `admin-snapshots/before-update-<UTC>/` | each `admin update` | last 5 |
| Labelled | `admin-snapshots/<label>/` | `admin snapshot` | until removed by hand |

Snapshots use `VACUUM INTO` on a separate read-only connection (never blocking the scheduler),
are 0600 and fsynced.

### 9.5 `/health`

Front `GET /health` (`src/front.rs:744`, unauthenticated): asks the worker's `/health` (2 s
timeout) and returns 200 `{"status":"ok"}` only if the worker is reachable, its last successful
tick is younger than `3 × tick_ms + 5 s`, it has learned the front's key (`front_linked`), and it
reports `"sandbox": "bwrap"` (anything else counts as unsandboxed, also with `dev = true`);
otherwise 503 `degraded`. `problems` lists why, in this order: `no_company` (before `company-add`,
with `worker: null`), `worker_unreachable`, `scheduler_stale`, `worker_unlinked`, `sandbox_off`;
it is `[]` when healthy. Besides this check, systemd restarts a worker whose ticks stop for 60 s:
each successful tick sends `WATCHDOG=1` to `$NOTIFY_SOCKET` (`WatchdogSec=60`, `NotifyAccess=main`). The unit is `Type=notify`: the worker sends `READY=1` once `recover_on_start` has finished. At start it exits with 78 (`RestartPreventExitStatus=78`, no restart) on a configuration error: `2 × tick_ms` exceeds `$WATCHDOG_USEC`, `check_sandbox` fails, the slug is invalid, a socket path is too long for `run_dir` or the config file does not load (the last two also for the front, which also exits 78 when `front_socket_group` does not exist or a notify secret file cannot be read; `Config::check_front`). The `worker` object: `reachable`, `tick_age_ms`, `queued`, `running`,
`sandbox`, `snapshot_age_ms`; plus `instance_snapshot_age_ms`. The company name is never shown. The worker's own `/health` (`src/worker/api.rs:374`) is
not reachable through the proxy.

---

## 10. Testing

| Layer | Where | Run |
|---|---|---|
| Rust unit tests (~250) | `#[cfg(test)]` modules next to the code; worker API and MCP tests drive the axum routers in memory (`api.rs` `app()`/`call()`, `mcp.rs` `Fx`) | `cargo test --workspace` |
| fake-claude self-tests | `crates/fake-claude/tests/fake.rs` | same |
| End-to-end | `crates/hyperhq/tests/e2e.rs` with `tests/support/mod.rs` | same |
| Regression suite | `crates/hyperhq/tests/paperclip_regressions.rs` | same |
| Real CLI smoke | `e2e.rs` `smoke_real_claude_success`, `#[ignore]` | `cargo test -p hyperhq --test e2e -- --ignored smoke` |
| Real CLI permission hooks | `e2e.rs` `permission_hooks`, `#[ignore]`: a block files a card, Allow and Deny hold in the woken run | `cargo test -p hyperhq --test e2e -- --ignored permission_hooks` |
| Web | `web/src/logic.test.ts` (Vitest) + `tsc` | `cd web && pnpm test && pnpm typecheck` |

**fake-claude** (`crates/fake-claude/src/main.rs`) is invoked exactly like the real CLI.
`--model fake:<name>` selects `scenarios/<name>.jsonl`; steps are `emit`, `emit_raw`,
`emit_big_line`, `stderr`, `sleep_ms`, `emit_every_ms`, `hang`, `exit`, `crash`,
`spawn_grandchild`, `mcp_call` (starts the MCP server from `--mcp-config` and calls a HyperHQ tool
for real) and `on_sigint`/signal handlers (`exit`, `ignore`, `emit_then_exit`). It reads stdin to
EOF and records argv, environment and briefing size/hash in `.fake-claude/<pid>.json` in its working
directory. With `--input-format stream-json` it acts as a chat that echoes. Scenarios: `success`,
`tool_call_long`, `silence`, `max_runtime`, `exit143_after_success`, `sigint_graceful`,
`ignores_signals`, `rate_limit`, `rate_limit_no_reset`, `rate_limit_past_reset`, `auth_error`,
`login_text_in_tool_output`, `crash`, `garbage_lines`, `spawn_grandchild`, `result_then_linger`,
`delegate`, `ask_then_finish`, `approval_then_finish`. A new scenario must also be added to the
`scenarios!` list.

**E2E harness** (`tests/support/mod.rs`): `Stack::start` writes a config (temp `data_dir` and
`run_dir`, `claude_bin` = fake-claude, `tick_ms = 100`, `limit_minute_ms = 500`, a free port), adds
the company and an admin through the real `admin` commands, starts real `front` and `worker`
processes, logs in, and offers helpers (`agent`, `task`, `api`, `wait_run_outcome`,
`stop_worker`/`start_worker`, `fake_records`). Requires `cargo test --workspace` so fake-claude is
built.

**Smoke test**: swaps `claude_bin` for the `claude` on `PATH`, runs one task with
`claude-haiku-5-5`, and checks the success outcome and that the `init` event lists the HyperHQ
tools (so the CLI accepted their schemas).

**CI** (`.github/workflows/ci.yml`, Ubuntu 24.04): `cargo fmt --check`, `cargo clippy --workspace
--all-targets -D warnings`, the tests with `cargo nextest run --workspace --profile ci` (all test
binaries at once; profile in `.config/nextest.toml`) plus `cargo test --doc`, release build on main
(in pull requests the `package` job builds it in parallel); web: `pnpm install --frozen-lockfile`,
typecheck, test, build. `release-please.yml` manages versions. The `package`
job builds every pull request (the merge with main) like a release, with `HYPERHQ_VERSION` set to
`<crate version>+pr<n>.<head sha>` (`hyperhq::VERSION`: `--version` and the UI's reload hint) and a
`BUILD` file that lists the migrations the pull request adds; the artifact `hyperhq-pr-<n>` is kept
14 days for `hyperhq-update --pr`.

**Local stack**: `scripts/dev-stack.sh` runs front + worker `lab` against fake-claude with the
built UI on `http://localhost:8470` (`dev@example.org` / `development password`, data in
`/tmp/hyperhq-dev`). `pnpm dev` proxies `/api`, `/auth`, `/health` to it.

---

## 11. Extension guide

### A new company API endpoint

1. Add the route in `api::router` (`src/worker/api.rs:256`). The front needs no change: it proxies
   everything under `/api/company/` except `internal`, `health`, `mcp`.
2. Write the handler like the others (e.g. `put_secret`, `src/worker/api.rs:3945`):

   ```rust
   async fn thing(State(st): S, actor: Actor, Path(id): Path<String>, Json(b): Json<Body>) -> ApiResult<Json<Value>> {
       db(&st, move |c| {
           check(c, &actor, Permission::WriteTasks, project.as_deref())?;
           let tx = c.transaction()?;
           // … change data …
           audit::record(&tx, actor.who(), "thing.verb", &id, &json!({ … }))?;
           tx.commit()?;
           Ok(Json(json!({ … })))
       })
       .await
       // enqueue wakes here, after the commit: st.sched.enqueue(agent, task, "trigger").await?
   }
   ```

   Use `#[serde(deny_unknown_fields)]` on request bodies, `bad(…)`/`ApiError::NotFound` for errors.
3. Service keys: add `(method, route, scope)` to `KEY_ROUTES` (`src/worker/api.rs:188`) and a new
   scope to `KEY_SCOPES` (line 3980); otherwise keys get 403.
4. Test in the `api.rs` tests module with `app()`, `call()`/`call_as()`.
5. Instance-level endpoints (users, channels) go into `front::public_router`
   (`src/front.rs:74`); call `csrf_ok` for writes and `require_instance_admin`/`current_user`, and
   write `instance_audit`.

### A new MCP tool

1. Add its schema to `mcp::tools()` (`src/worker/mcp.rs:127`) — the description is what the agent
   reads.
2. Add an arm in `dispatch` (line 226). For writes use `writable_task`/`may_write`; refuse
   `caller.mentioned` where a mentioned run must not act; reuse `api::create_task_as`,
   `update_task_as`, `comment_as` so rights, audit and wakes stay in one place.
3. If the tool makes the agent wait for a person, block the task and file the inbox item in one
   transaction, then `st.sched.stop_run_soon(run_id, StopReason::WaitingHuman)` (see `ask_human`,
   line 748).
4. Add it to `CHAT_TOOLS` only if it is read-only and safe in a chat.
5. Test in `mcp.rs` tests; for a full path through `mcp-stdio`, a fake-claude scenario with an
   `mcp_call` step; add the name to the smoke test's list in `tests/e2e.rs` so the real CLI checks
   the schema.

### A migration

1. Add `src/db/migrations/company/0NN_name.sql` (or `instance/`) — the next number, a comment on
   why. Never edit a file that has shipped.
2. Append its `include_str!` to `COMPANY_MIGRATIONS`/`INSTANCE_MIGRATIONS` (`src/db/mod.rs:11`).
3. Remember: after an update with a migration, the old binary refuses the database; rollback then
   needs `admin rollback --restore`. Prefer additive changes (`ALTER TABLE … ADD COLUMN … DEFAULT`).
4. `company_migrations_apply_and_are_idempotent` covers applying; add a test for the new behaviour.

### A notification channel

1. Add a variant to `notify::Channel` (`src/notify.rs:55`) with its fields, and cases in `kind()`
   and `validate()`; route any URL through `check_webhook_url` and the `PublicOnly` client.
2. Implement sending in `Notifier::send` (`src/notify.rs:299`); return the `Gone` error for a
   target that will never work again. `send` returns `Option<i64>`, the channel's message id
   (only Telegram has one); `deliver` records it for replies.
3. Instance secrets go into a file referenced from `NotifyConfig`, never into the TOML itself.
4. UI: extend `Kind` and the form in `web/src/views/Notifications.tsx`.

### A UI view

1. Create `web/src/views/<Name>.tsx`; load with `usePoll(() => co("GET", "/…"), ms, [])`,
   act with `useAction()`, show errors with `ErrorLine`.
2. Add the route to `Route`, `parse` and `href` in `web/src/router.ts`; render it in `Shell`
   (`web/src/App.tsx`) and add an entry to `navBlocks`.
3. Put pure logic in a `.ts` module and test it in `logic.test.ts`.

### Other common changes

| Change | Where |
|---|---|
| A company setting | `domain::SETTINGS` (`src/worker/domain.rs:327`) and `check_setting`; read with `domain::setting`/`is_on`. |
| An agent permission flag | `agents::PERMISSIONS` (`src/worker/agents.rs:17`) and `permission_rules`. |
| A secret runs must never see | `secrets::WORKER_ONLY_SECRETS` (`src/worker/secrets.rs:142`). |
| A config key | `Config` (`src/config.rs:11`, `deny_unknown_fields`) and `ops/hyperhq.toml.example` (a test parses it). |
| A new wake trigger | `store::enqueue_run` callers; consider `HUMAN_WAKES`, `not_runnable`, `requeue_trigger` and `consecutive_failures`. |
| A new run outcome | `run::outcome` (`decide`, `as_str`, `counts_as_failure`) and the `match` in `Scheduler::finish`. |
