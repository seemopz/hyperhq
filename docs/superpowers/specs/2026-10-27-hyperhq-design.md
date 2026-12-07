# HyperHQ — Design

Status: draft for review · Date: 2026-10-27 · Owner: Simon

HyperHQ is a self-hosted workplace for mixed teams of **people and Claude agents**, organised like a company:
- Anyone can assign work to anyone: a person to an agent, an agent to a person, a team lead to their staff.
- Work is documented in the same place it is done.
- It is tuned for Claude Opus 5.5 and Sonnet 5.5.

It has two purposes:
1. Replace the owner's Paperclip installation (paperclipai/paperclip) with a smaller, sturdier tool.
2. Be a product that could be released one day.

**Product principle:** HyperHQ is built as if it had nothing to do with the owner.
- The core is neutral.
- Everything specific to the owner's setup is an optional integration that can be switched off in settings: Telegram, LLDAP, Vaultwarden, Nextcloud, Torwart.
- The owner's homelab is simply the first customer.
- Target audience for a release: self-hosters and small teams.

This document is the result of a 100-question requirements session. Decisions the owner made are stated plainly. Decisions made by the author on the owner's behalf are marked **(author's call)**. Section 20 lists what is left to the builder.

---

## 1. Why this exists

The owner runs Paperclip on a dedicated VM (`vm-agents`) for two organisations: a homelab company (7 agents, in production) and a team company called Vakium (isolated, not yet in production). Paperclip works, but:

- **Agents hang or stall**, and nobody notices.
- **It is overloaded**: plugins, evals, multi-adapter support and governance layers sit between the owner and the work.
- **Setup and UI break**: auth mode migration, port drift, cookie clashes, import failures.

Concrete Paperclip failures recorded in the owner's ops wiki (`~/repos/0x7f-workbench/wiki/31-Erkenntnisse.md`, `28-Agent-Host.md`) are listed in section 18. Every one of them is a design input.

**What success looks like:** the homelab company runs on HyperHQ, agents never sit stuck without someone being told, the owner understands every concept in the UI, and costs or subscription limits never surprise anyone.

## 2. Goals, non-goals, anti-goals

### Goals
- Company metaphor: companies, an org chart of agents (and humans), mission → goals → tasks.
- Work of any kind: software engineering, research, writing and ops. It is not limited to code.
- Built first for Claude Code CLI with a Claude subscription, then API keys, with a narrow adapter interface for other providers later.
- Multi-user with login from day one; several companies in one instance, cleanly separable.
- **People are first-class workers** next to agents. They receive, do and document tasks, and can own small personal agents (section 4, "People").
- A built-in task board and documents/wiki, mirrored to Nextcloud when wanted. Both can be switched off per company.
- Agents can do "everything" (SSH, git, connectors). Dangerous actions are gated and configurable per agent.

### Non-goals (do not build)
- A plugin system (MCP connectors and skills cover extension).
- Evals or agent performance reviews.
- Full company templates. Only agent templates are in scope (section 11).
- Multiple LLM providers on day one (the interface exists; only the Claude adapter ships).
- A built-in approval gate for privileged server access.
  - HyperHQ defines a generic **approval-gate interface** (section 7).
  - Torwart, the owner's gate, becomes a separate product and is its first native implementation.
- File storage and calendars. Nextcloud does these; HyperHQ links or mirrors.
- Enterprise features for a release: OIDC/SSO, Postgres, Docker image.
- German UI. The UI is English only.

### Anti-goals (failure even if it technically works)
All four were chosen by the owner and must never be traded away:
1. **As complex as Paperclip.** Every concept must earn its place.
2. **Hangs go unnoticed.** A stuck agent always ends up in front of a human.
3. **Costs or limits out of control.** Usage is always visible and capped.
4. **Security incident.** An agent misusing secrets or SSH is the worst outcome.

**Priority when goals conflict:** stability > features > speed.

## 3. Constraints and environment

- **Development:** owner's Mac (macOS arm64).
- **Production:** `vm-agents` (VM 170, Debian 13, 4 vCPU, 6 GB RAM, 80 GB disk, no Docker). Paperclip currently runs there as hardened systemd units with nftables rules per OS user and access via `tailscale serve`. See `~/repos/0x7f-workbench/wiki/28-Agent-Host.md`.
- **Billing:** Claude subscription (OAuth `claude login` per OS user) first. API-key billing must be selectable per company/agent later.
  - Anthropic does not allow third-party products to offer claude.ai login/limits through the Agent SDK without approval. Using the owner's own logged-in CLI is the path Paperclip uses too.
  - Sharing one subscription across a team is not allowed. Team members bring their own seat or the company uses an API key.
- **Existing infra to integrate with:** LLDAP, Vaultwarden (`bw`), Nextcloud (Deck/Files), Telegram, Proxmox Backup Server, Tailscale.
- **Repo and process:**
  - Repo: `~/repos/Workbench`, remote `seemopz/hyperhq` (private; to be created only after the owner OKs it).
  - Branch + PR workflow, Conventional Commits, release-please.
  - Code and docs are in English.

## 4. Core concepts

| Concept | Meaning |
|---|---|
| **Company** | An isolated organisation (e.g. `home`, `vakium`). Own database file, own OS user for runs, own agents, secrets, connectors, budgets and settings (agent language, autonomy defaults, review policy). |
| **Org chart** | Agents and humans with reporting lines. Configurable depth, default 2–3 levels. Humans appear both as a "board" above everything (approve, prioritise, answer) and as assignable members. |
| **Agent** | Role + prompt + model + effort + rights + connectors + skills + secrets. A wake on a task continues the agent's session on that task (see 6.4). |
| **Mission → Goals → Tasks** | One mission per company, goals beneath it, and tasks (with sub-tasks) beneath goals. Agents receive the chain as their "why". |
| **Project** | A workspace: name, description, default connectors, optional repo or folder. Works without git. |
| **Task** | The unit of work. It has a status, a thread, attachments and dependencies. |
| **Routine** | Recurring work. Each firing creates a task. |
| **Chat** | A live conversation with one agent (see 6.8). |
| **Run** | One execution of the `claude` CLI for one agent on one task or chat. |

### People
A person is a member of a company. They are a local user or come from LDAP, e.g. "Legal & Compliance".

**Who assigns work to them:** the owner, their team lead (via the org chart), other people, or agents.
- Tasks for people carry a **due date, priority and reminders** (notification before and at the due date). Agents' tasks may use the same fields.

**Review of agent ↔ person work** (two independent settings per company/project):
1. **Before delivery:** a task an agent creates for a person is held until a human approves it, either the person's team lead or the human who owns the agent. **Default on.** It stops agents from flooding people.
2. **After completion:** when a person finishes a task an agent created, the agent reviews the result right away and comments or reopens it. **Default off.**

**Personal agents:**
- A person can create small agents of their own from **admin-approved templates**.
- Their budget, connectors and rights stay inside limits the admin sets.
- A later setting may allow free-form personal agents within budget. Design the rights model so this needs no rework.

### Documents
- **Built-in task board** (Deck-like): people and agents on the same board.
- **Documents/wiki:** pages with revisions and passage comments. Pages can be attached to tasks and are readable/writable by agents via MCP. This replaces "company knowledge pages" (section 10).
- **Source of truth is always HyperHQ.**
  - The optional Nextcloud integration mirrors board cards (Deck) and documents/files in both directions.
  - Agents never depend on Nextcloud being up.
  - Conflict handling is the builder's call, but it must never lose an edit silently.
- Each of the board, the documents and the Nextcloud mirror can be switched off per company.

### Task statuses (fixed list)
`open → in_progress → in_review → done`, plus `blocked` and `cancelled`. Labels are free-form on top (author's call, needed to show "waiting for Torwart" without new statuses).

### Delegation and dependencies
- A manager agent creates sub-tasks for its reports. The parent is woken automatically when all children are finished.
- Tasks can depend on other tasks ("B starts when A is done") and start automatically. Dependency cycles are rejected.
- When the CEO receives a large goal, its decomposition plan needs human approval by default. This can be switched off per project.

### Autonomy and work intake
- Autonomy is configured per project.
- Work enters either as a goal handed to the CEO, which decomposes it, or as a task a human creates and assigns directly. Both are supported.

## 5. Agent definition

The format is compatible with Claude Code subagent files (`.claude/agents/*.md`, YAML frontmatter + Markdown body) plus HyperHQ fields. Example:

```markdown
---
name: heimdall
description: Server operator for the homelab
model: claude-sonnet-5-5
effort: medium
# HyperHQ fields
title: Server Operator
reports_to: sapi
connectors: [github, nextcloud]
skills: [deploy-guest, check-mediaserver]
secrets: [ssh:svc-ops, github:token]
permissions:
  may_push: true
  may_merge: false
  may_edit_agents: false
limits: { silence_timeout_min: 10, max_run_min: 60 }
retry: { mode: backoff }   # or { mode: fixed, attempts: 2 }
ask_human: block           # block | assume
budget: { monthly_tokens: 20000000 }
---
You are Heimdall, the server operator… (job description = prompt)
```

**Storage:**
- The database is the source of truth **(owner: "file or database", author's call: database)**, because HyperHQ is a web server.
- Every change creates a revision, so any revision can be restored.
- Agents can be imported and exported as `AGENT.md`, and the UI is the editor.

**Defaults:**
- Model is chosen per agent.
- Effort defaults by role: managers and reviewers `high`, workers `medium`.

**Self-editing:**
- Whether an agent may edit agents (itself or others) is a per-agent right. Example: the CEO may edit its reports.
- Without the right, an agent can only propose a change, and a human approves it.

## 6. Execution

### 6.1 Runtime adapter
- One adapter interface, so other providers (Codex, Gemini, …) can be added later. Only Claude ships.
- **Phase 1: Claude Code CLI adapter.**
  - Runs `claude -p` with `--output-format stream-json --verbose`.
  - Uses `--input-format stream-json` where messages must be sent into a running process (chat, interrupts).
  - Works with the subscription (OAuth login of the company's OS user) or with `ANTHROPIC_API_KEY`.
- **Phase 2: "SDK-level" control.**
  - The Agent SDK only exists for TypeScript and Python, and HyperHQ is Rust.
  - Phase 2 therefore means speaking the same control protocol the SDK uses (permission callbacks, interrupts) directly from Rust, for API-key companies.
  - If that proves fragile, an optional small TypeScript sidecar running the official SDK is the fallback. Decide when phase 2 starts.

### 6.2 Run lifecycle (must be robust)

**Wake triggers:**
- Task assignment.
- A new comment on the agent's own task.
- Schedule.
- An @mention.

**Queue:**
- One run per agent at a time.
- Global task-run limit, default 4.
- A separate pool for chats, default 2.
- All three limits are configurable.

**Context ("briefing"):**
- Passed via file or stdin, **never via environment variables**. Paperclip's E2BIG: env vars are capped at 128 KB on Linux.
- Contents: the goal chain, the task description, a short summary and the last few comments.
- More can be fetched on demand through HyperHQ MCP tools.

**Stopping a run:**
- Send **SIGINT** (or the protocol interrupt) first, and SIGTERM/SIGKILL only after a grace period.
- Reason: SIGTERM makes the CLI exit 143 with no result. Paperclip counted such runs as `adapter_failed`.

**Run outcome:**
- Taken from the stream's final `result` event plus the exit code.
- Never from text matching on tool output. Paperclip raised a false `claude_auth_required` because a tool printed "please log in".

**Thread output:**
- The agent posts a short report into the task thread.
- The full protocol (messages, tool calls, cost) is stored and expandable.
- The owner asked to start this way and keep it easy to change.

### 6.3 Failure handling
- **Retry policy per agent:**
  - Either unlimited retries with growing backoff,
  - or a fixed number of attempts, after which the task becomes `blocked` and a human is notified.
  - In backoff mode, a human is still notified after N consecutive failures (default 3), and retries continue. **(author's call: unlimited retries must not become a silent loop; see anti-goals 2 and 3.)**
- **Subscription limit reached:**
  - Detect it from the stream (`system/api_retry` with `error: rate_limit` and/or the result).
  - Pause all runs of that account until the reset time, then resume automatically.
  - Optional per company: switch to an API key instead.
- **Hang detection per run:**
  - Two timeouts, both configurable per agent and `0` = off: a silence timeout (no stream events for N min, default 10) and a maximum run time (default 60 min).
  - On timeout, the run is stopped cleanly and the retry policy applies.

### 6.4 Sessions
*Changed 2026-12-06 (task "Tasks wie Sessions, Schritt 1"). Until then: every wake was a fresh run with
a briefing, resume an optional per-agent mode, chosen because Paperclip's resume was broken.*

A task behaves like one ongoing conversation (as in Claude Desktop), not like a series of unrelated runs.

- **One run per agent and task.** A wake that arrives while the agent works on the task (a comment,
  an answer, a decision) starts no second run. It waits, and every wake until the running run ends
  is folded into exactly one follow-up run, which sees all new comments.
- **Steer** (step 2, task "Tasks wie Sessions, Schritt 2"): a comment or @mention posted while the
  agent works on the task goes straight into the running run, as in a live chat. Task runs read
  stream-json user messages on stdin, and the CLI confirms each message by echoing it back. Only a
  confirmed comment skips the follow-up run; one the run did not confirm (it ended first, it was
  stopping) still wakes it, queued as of the comment. Review, triage and answer-only runs take no
  comments, so a wake never gets more rights than it would have. **Interrupt** is the other choice
  while a run works: the run is stopped (no `blocked`, unlike the stop button) and the comment
  starts the follow-up run. Modelled on Paperclip's steer/interrupt. Two runs on one task used
  to share the task's clone at the same time and could disturb each other's git work.
- **Resume is the default for task runs.** The follow-up run continues the agent's last successful
  session on that task and is given only what is new (the comments since that session's last run),
  not the full briefing again. `session: fresh` in AGENT.md opts out.
- **Fresh run when resuming cannot work:** no session yet, the agent's AGENT.md changed since the
  session began (as Paperclip does on a changed config), the session already failed to resume once,
  or the run goes to a remote runner. Any resume error falls back at once to a fresh run with the
  full briefing for the same wake, which does not count as a failure.
- **Why the change:** with fresh runs an agent forgot everything between wakes: it read code and
  files again and saw only the last 10 comments, so earlier decisions on long tasks got lost, and
  the owner wanted tasks to work like sessions. The Paperclip problem was its resume in CLI mode,
  not resuming as such: Paperclip itself keeps one session per agent and task and resumes by
  default. Our fallback covers a broken resume. A resumed run reads its earlier history again;
  soon after the last run that is cheap thanks to the prompt cache, and the CLI compacts a context
  that gets too long.
- Chats are unchanged: a live chat keeps one CLI process open.

### 6.5 Workspaces
- Every task gets its own folder.
- If the project has a repo, that folder holds its own working copy (git worktree or clone).
- A shared project folder holds results.
- Task folders are deleted N days after `done` (default 14). Results are copied to the project folder first.

### 6.6 Routines
- **Triggers:** schedule (cron) and manual, plus an optional webhook per routine (off by default).
- **Overlap policy per routine:** skip and note, queue, or run in parallel.

### 6.7 Subagents inside a run
Claude Code subagents (the Agent tool) are allowed. Their cost counts toward the agent's budget.

### 6.8 Live chat
- A chat keeps one `claude` process open (`--input-format stream-json`) and uses a slot from the chat pool.
- It auto-closes after 10 min of silence (configurable per agent), with a clean interrupt.
- The next message starts a fresh run with the chat history as its briefing.
- A chat can be turned into a task.

### 6.9 Waiting on humans (author's call)
Waiting for a person must never hold a run slot or trip the silence timeout.

**Permission prompts and `ask_human: block`:**
- The run ends cleanly with its state recorded in the task.
- The task goes to `blocked`.
- The human's answer wakes a fresh run.

**Long tool calls (e.g. a Torwart request waiting for a Telegram tap):**
- While a tool call is in flight, the silence timer is paused.
- The maximum run time still applies.

**Retries:**
- They must be idempotent with respect to external requests.
- A retry first checks the task thread for an already-submitted request (e.g. a pending Torwart request) instead of submitting a new one.

### 6.10 CLI version pinning
- The `claude` CLI version is pinned per company.
- A new version is only activated after a test run passes.
- Rolling back is possible.

## 7. Permissions and safety

**Baseline per run:**
- Claude Code permission mode `auto`: a classifier reviews actions.
- Plus per-agent allow/deny rules, e.g. `may_push` and `may_merge`.
- Anything left unresolved goes to a human through HyperHQ (UI or notification). Implementation: a permission-prompt tool served by HyperHQ's MCP server.
- Agents set to `ask_human: assume` record the assumption and continue.

**How auto mode behaves in `-p` runs** (verified against the Claude Code docs, 2026-10-27):
- Auto mode is available on all plans, but `-p` runs only use it when `--permission-mode auto` is passed explicitly.
- An action the classifier blocks is **denied, not escalated**, and the run continues.
- Only after repeated blocks does Claude Code fall back to prompting, which in `-p` goes to `--permission-prompt-tool`.

So "ask a human" must come from explicit `ask` rules for the dangerous patterns, not from the classifier.

**Dangerous actions:**
- They need confirmation by default: deleting data, pushing to protected branches, sending mail, restarting servers.
- Each one can be freed per agent.

**Approval-gate interface (Torwart as first implementation):**
- HyperHQ defines a small, versioned interface for external approval gates. Operations: submit a request, report its state, receive the decision, and optionally hand over a short-lived credential.
- Gate requests show up in the HyperHQ inbox. Where the gate allows it, they can be approved there as well as through the gate's own channel (Torwart: Telegram tap).
- Torwart is the owner's gate: Wächter review → Telegram tap → short-lived SSH certificate. It will be published as its own repo and integrates natively through this interface.
- HyperHQ works fully without any gate.

**Isolation between companies — one process per company (owner's decision):**
- The binary runs in two roles:
  - a **company worker** per company (e.g. `hyperhq worker --company home`) under that company's OS user (`wb-home`, `wb-vakium`). It owns that company's database file, runs its agents, and serves its MCP endpoint.
  - one **front server** under its own user, `hyperhq`. It hosts the UI, auth and the API, and talks to the workers.
- No component needs root or `CAP_SETUID`. Existing nftables rules per user keep working.
- Moving a company to its own server means moving its worker and its folder.
- The protocol between front and workers is the builder's call. It must survive a worker restart without losing queued work.

**Isolation between agents of one company — sandbox per run (author's call; the owner left it open):**
- Every run executes inside a Linux sandbox (e.g. bubblewrap) that sees only:
  - its task folder;
  - its agent's memory directory;
  - its own secrets;
  - the paths its tools need (e.g. a read-only toolchain).
- Secrets are stored encrypted in HyperHQ. A run receives only the secrets listed in its agent definition, mounted as temporary files, and they are deleted when the run ends.
- **Reason:** agents that read untrusted input (mail, web, issues) can be manipulated. Without a sandbox, such an agent could read the keys of every other agent of the company.
- The Claude login token must stay readable inside the sandbox, because `claude` needs it. Accepted residual risk.
- The builder verifies that unprivileged user namespaces work on `vm-agents` (Debian 13).

**Hard locks for top risks (owner's decision):**
- Rules and auto mode match patterns, so a script can get around them. For the highest risks, the restriction therefore lives in the credentials:
  - Agents without `may_merge` get a GitHub token that cannot merge.
  - The mail connector only creates drafts unless the send was approved.
  - Elevated server access only goes through the Torwart gate.
- Everything else is enforced by rules + auto mode.

**Self-modification:** see section 5. Agents can never grant themselves rights.

**Connectors:**
- Both local (stdio, runs code on the server) and remote (HTTP) MCP servers are allowed.
- Only admins can add connectors.

## 8. Agent ↔ HyperHQ interface

**Agent tools:**
- Every run automatically gets HyperHQ's own MCP server, with tools such as `get_task`, `get_comments(range)`, `comment`, `set_status`, `create_subtask`, `ask_human`, `propose_agent_change` and `read_knowledge` / `write_knowledge`.
- Each run gets a short-lived run token. The server checks every call against the agent's rights and the run's task.
- The tool list is the builder's call, beyond the capabilities listed in this document.

**Service keys (non-AI scripts):**
- Long-lived service keys with explicit scopes, revocable and audited. Example: the Deck-Sync timer.
- This fixes Paperclip's 30-day board-key workaround.

## 9. Connectors, skills, secrets

- **Connector library per company:**
  - Each agent picks the connectors it needs.
  - Initial connectors: **GitHub, Nextcloud (Deck/Files), E-Mail, Vaultwarden**.
  - Web research was not selected. Agents still have Claude Code's built-in web tools.
- **Skill library per company:** skills are assigned per agent. Existing `~/.claude/skills` are imported once.
- **Secrets:** stored encrypted in HyperHQ. Vaultwarden is available as a connector.

## 10. Memory and knowledge

- **Agent memory:** Claude Code auto-memory with a separate directory per agent, set per run via `--settings` → `autoMemoryDirectory`. It is readable and editable in the UI.
- **Company knowledge:** the documents/wiki (section 4, "Documents"), which agents read and write via MCP tools.
- **Later:** the owner wants **Mem0** kept in mind as an optional memory backend, e.g. as a per-agent connector. Not in scope now.

## 11. Templates

- Agent templates only.
- They load from one or more git repos (a catalogue such as `devops`, `secops`, `reviewer`, `textwriter`), so anyone can extend the set.
- Templates are pinned to a commit. Updating them is an explicit click that shows a diff. Paperclip's import broke on unpinned sources.

## 12. Review, inbox, notifications, approvals

- **Review gate:** configurable per company/project. For example, "needs review by agent X and/or a human" before `done`.
- **Inbox ("waiting for me"):** approvals, agent questions, reviews and plan approvals.
- **Agent questions to humans:** configurable per agent.
  - `block`: the task goes to `blocked`, the human is notified, and their answer wakes the agent.
  - `assume`: the agent records its assumption and continues.
- **Notification channels:** Telegram, Web Push, E-Mail and outgoing webhooks. All four are selectable per human.
- **Artifacts:**
  - Files produced by a task are visible in the UI with previews (Markdown, images, PDF) and are downloadable.
  - Humans can comment on specific passages, and documents keep a revision history.

## 13. Budgets and usage

**Billing accounts (author's call):**
- An *account* is an instance-level entity: a subscription login or an API key. One or more companies reference it.
- The wiki records that Vakium currently shares the homelab's Claude account.
- A rate-limit pause applies to every run of that account, across companies.
- Per-person team seats are out of scope until team rollout.

- Count tokens per run, read from the stream.
- Show them as tokens and as the "API-equivalent" cost estimate.
- Aggregate per agent, project, company and model.
- Limits per agent/project/company and month: warn at 80 %, stop at 100 %.

## 14. Humans, auth, audit

- **Auth:**
  - Local user management (passwords) by default.
  - Switchable to **LDAP (LLDAP)**, where groups control company membership and roles.
- **Authorisation:** roles per company (at least admin, member, viewer) **plus per-project rights**. The owner chose the finer model.
- **Audit log:** append-only. It records every change by humans, agents and service keys (config, rights, secrets access, approvals, status changes).

## 15. UI

- Web UI in **English only**, usable on mobile (accessed via `tailscale serve`).
- React frontend.
- Live view of running agents: text and tool calls as they stream.
- **Main views:**
  - Inbox "waiting for me".
  - Kanban board.
  - Cost dashboard.
- The org chart was not selected as a main view. The org structure still has to be editable somewhere, e.g. on the agents page (author's call).

## 16. Technology and operations

- **Server:** Rust. **Frontend:** React (TypeScript). The owner prefers Rust for stability and low RAM.
- **Storage:**
  - One SQLite database file per company.
  - A small instance-level database for users, companies and settings (author's call).
- **Agent tool server:** an MCP server built into the Rust binary.
- **Deployment:** a single binary, run as hardened systemd services, like today's Paperclip units: one front unit plus one worker unit per company. There is no Docker on `vm-agents`.
- **Updates:** a CLI command that takes a backup first, plus a rollback command.
- **Backups:**
  - A built-in snapshot per company every 6 h, kept 7 days.
  - Proxmox Backup Server stays as the disaster layer.
- **Health:** a `/health` endpoint for an external monitor. The owner chose this over a built-in self-alarm.
  - Per-run hang detection (6.3) still notifies humans.
  - A stalled scheduler inside a live process would only be visible if `/health` reports queue progress. The builder should include last-scheduler-tick in the `/health` response.
- **Agent output language:** configurable per company. Code, commits and repo docs are always English.

## 17. Testing

- **Fake CLI:** most tests run against a fake `claude` binary. It replays stream-json and can simulate:
  - hangs and silence;
  - SIGTERM/exit 143;
  - an oversized briefing;
  - rate-limit events;
  - auth errors;
  - crashes.
- **Smoke tests:** a few real smoke tests against the real CLI.
- **Must be tested:** every Paperclip failure mode in section 18.

## 18. Paperclip failure modes to design against

| Paperclip problem (owner's wiki) | HyperHQ answer |
|---|---|
| `spawn E2BIG`: comment history in one env var, endless retry | Briefing via file/stdin; fetch-on-demand; retry policy with backoff or a cap |
| Session resume broken in CLI mode | Resume per agent and task with a fresh-run fallback on any resume error; `session: fresh` opts out (§6.4) |
| Clean run gets SIGTERM, exit 143, counted as `adapter_failed` | SIGINT/interrupt first; outcome taken from the `result` event |
| False `claude_auth_required` from tool output text | No text matching; structured events only |
| Service stop hits timeout, Postgres `postmaster.pid` left behind | SQLite, no separate DB server |
| Tasks without a project get an empty home | Every task gets a folder; projects work without a repo |
| Auth-mode migration left an empty inbox and duplicate owners | One auth model from the start; local users can be migrated to LDAP |
| Silent port drift | Fail on a busy port; never auto-pick |
| Cookie collision between two instances | One instance for all companies |
| Company import 422 on unpinned skills | Templates pinned to a commit |
| Setup-token reaper logs 5,760 errors a day | Builder's call: no periodic job may log the same failure endlessly (rate-limit repeated logs) |
| Only the routine owner may PATCH triggers | Rights by role, not by ownership |
| Agent key can't write from a timer, so a 30-day board key is used | Scoped service keys |
| Agents can change their own adapter config | Self-editing is a right; proposals otherwise |
| Only the last assistant message is posted | Report plus full protocol |
| No uptime monitor | `/health` endpoint |
| Restarting the server kills the run that requested it | Builder's call: restarts drain or hand off runs gracefully |

## 19. Migration and rollout

- Nothing is imported from Paperclip. Agents are rebuilt by hand.
- The **homelab company moves first**. It moves **as soon as HyperHQ runs**.
- **The whole spec is built before the homelab moves** (owner's decision, after being told this means months rather than weeks).
  - The plan may still build in internal milestones. Each milestone ends in something runnable and tested against the fake CLI.
  - The cutover happens once all of it is done.
  - Risk the owner accepted: there is no real-world feedback until then. Mitigation (author's call): run a test company on HyperHQ in parallel as soon as the core runs.
- **Parallel operation (author's call):**
  - HyperHQ runs next to Paperclip on `vm-agents` under new OS users (`wb-home`, later `wb-vakium`). It copies the nftables rules of `pc-home` / `pc-vakium` and gets its own `claude login`.
  - Both systems share the same subscription limit, and the owner accepted a shared account in 2026-10.
  - While both run, HyperHQ's global task limit defaults to 2, and Paperclip's memory slice stays as it is.
  - At cutover, Paperclip's homelab unit is stopped but stays installed until the owner removes it.
- HyperHQ agents may later work on HyperHQ's own repo. Whether review is required and whether deploy is allowed are configurable.

## 20. Left to the builder

- Exact MCP tool list, database schema, crate choices (e.g. the official Rust MCP SDK) and the HTTP framework.
- How to isolate the host's `~/.claude` config per run while keeping subscription login. `--bare` skips OAuth, so it cannot be used with the subscription; verify the alternatives against the current CLI docs.
- Exact defaults not stated above.
- The UI layout beyond the main views.

## 21. Open questions for the owner

None open. The builder check (2026-10-27) raised eight points. The owner answered scope, process model and hard locks. The rest are marked as author's calls in sections 6.3, 6.9, 7, 13 and 19.

## Appendix A — Decision log (abbreviated)

Q1 purpose: code and general work, equally · Q2 users: whole team · Q3 several projects/companies · Q4 pain points: hangs, complexity, UI/setup · Q5 drop: plugins, evals · Q6 keep: tasks, routines, budgets, goals · Q7 company metaphor · Q8 autonomy per project · Q9 hierarchy configurable, default 2–3 levels · Q10 hiring by proposal + approval · Q11 role + fresh run · Q12 humans as board and as members · Q13 CLI now, SDK-level later · Q14 subscription and API selectable · Q15 model per agent · Q16 Claude-first with adapter interface · Q17 start single-user (later superseded by Q21) · Q18 Mac for dev, `vm-agents` for prod · Q19 git worktree per task, no container · Q20 `vm-agents` is an existing dedicated VM · Q21 login from day one · Q22 agents defined per agent file, capable of everything · Q23 intake via CEO goal and direct tasks · Q24 file or DB (DB chosen) · Q25 Claude Code subagent format + extra fields · Q26 connector library + per-agent selection · Q27 dangerous actions ask; push/merge etc. configurable · Q28 LLDAP · Q29 one instance, safely separated, easy to split · Q30 secrets per run · Q31 Torwart stays external, status shown · Q32 own DB per company · Q33 fixed short status list · Q34 review configurable · Q35 report + protocol, easy to change · Q36 four wake triggers · Q37 1 per agent / 4 global, configurable · Q38 briefing + fetch · Q39 fresh default, resume optional and removable (changed 2026-12-06: resume default, see 6.4) · Q40 retry configurable (backoff or fixed) · Q41/44 hang detection configurable · Q42 several notification channels · Q43 ask-human per agent, default block · Q45 mission → goals → tasks · Q46 project = workspace, repo optional · Q47 folder per task · Q48 sub-tasks + auto-wake parent · Q49 dependencies with auto-start · Q50 plan approval on by default · Q51 cleanup after N days · Q52 schedule + manual + optional webhook · Q53 overlap policy per routine · Q54 tokens + API-equivalent budgets · Q55 pause until reset, optional API fallback · Q56 auto-memory + company knowledge, Mem0 later · Q57 skill library per agent · Q58 self-editing as a per-agent right · Q59 artifacts with passage comments · Q60 live chat with auto-close · Q61 no Paperclip import · Q62 homelab first · Q63 auto-close 10 min · Q64 separate chat pool · Q65 auto mode + rules + ask via HyperHQ · Q66 mobile-friendly web UI · Q67 Rust + React · Q68 React · Q69 live streaming view · Q70 inbox, kanban, cost dashboard · Q71 systemd · Q72 update command with backup + rollback · Q73 snapshots 6 h/7 d + PBS · Q74 CLI version pinned + test run · Q75 secrets in HyperHQ + Vaultwarden connector · Q76 built-in MCP server · Q77 scoped service keys · Q78 GitHub, Nextcloud, E-Mail · Q79 local + remote connectors, admin-only · Q80 append-only audit log · Q81 `/health` only · Q82 roles + project rights · Q83 local users, switchable to LDAP groups · Q84 private for now · Q85 `~/repos/Workbench` + `seemopz/hyperhq` · Q86 milestone "homelab-ready" · Q87 move as soon as it runs · Q88 fake CLI + smoke tests · Q89 self-development configurable · Q90 effort per agent with role defaults · Q91 keep Claude Code default prompt, append · Q92 subagents allowed, count to budget · Q93/94 agent templates from pinned git repos · Q95 agent language per company · Q96 UI English only · Q97 Telegram, Web Push, E-Mail, webhook · Q98 all four anti-goals · Q99 stability > features > speed · Q100 spec as Markdown in the repo.

**Builder check follow-ups:** A build the whole spec before the homelab moves · B one process per company · C sandbox per run (author's call) · D hard locks in credentials for top risks.

**Second round (people and product):**
- N1: task board + documents/wiki.
- N2: HyperHQ is the source of truth, Nextcloud a mirror.
- N3: both review modes, configurable.
- N4: personal agents from templates within admin limits, extensible to free-form.
- N5: generic approval-gate interface, Torwart first.
- N6: due date, priority, reminders.
- N7: audience is self-hosters and small teams.
- N8: name HyperHQ.
